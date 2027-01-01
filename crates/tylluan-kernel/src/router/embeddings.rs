//! # Embedding Engine
//!
//! Provides text-to-vector embeddings for semantic search using FastEmbed (ONNX).
//!
//! ## Supported Models
//!
//! | Config value                              | Model                            | Dim  |
//! |-------------------------------------------|----------------------------------|------|
//! | `mxbai-embed-large` (built-in default)    | mxbai-embed-large-v1             | 1024 |
//! | `mxbai-q` / `mxbai-quantized`             | mxbai-embed-large-v1, quantized  | 1024 |
//! | `bge-m3`                                  | BAAI/bge-m3                      | 1024 |
//! | `bge-small` (profile `clinic`)            | Xenova/bge-small-en-v1.5         | 384  |
//! | `minilm`                                  | all-MiniLM-L6-v2                 | 384  |
//! | `nomic-embed-text`                        | nomic-embed-text-v1.5            | 768  |
//! | `snowflake-arctic-embed-l` (`arctic`)     | Snowflake Arctic Embed L         | 1024 |
//! | `multilingual-e5-large` (`e5`)            | Multilingual-E5-Large            | 1024 |
//! | `multilingual-e5-small-int8`              | multilingual-e5-small int8 local | 384  |
//! | `paraphrase-multilingual-minilm-int8`     | paraphrase-multilingual-MiniLM   | 384  |
//! | `none`                                    | no embeddings (BM25-only)        | 0    |
//!
//! The authoritative mapping is [`resolve_model`] and [`resolve_dimension`] below;
//! this table only mirrors them. Download sizes are deliberately not listed: they
//! were never measured here.

use crate::memory::inference_budget::{InferenceBudget, InferenceBudgetError};
use anyhow::{Result, Context, anyhow};
use fastembed::{TextEmbedding, TextInitOptions, EmbeddingModel, TextRerank, RerankInitOptions, RerankerModel, ExecutionProviderDispatch, SparseTextEmbedding, SparseInitOptions, SparseModel};
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::collections::BTreeMap;
use std::time::UNIX_EPOCH;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use crate::config::InferenceDevice;
use crate::router::matcher::{idle_expired, now_secs};

/// One queued embedding request: the text to embed and the channel the
/// collector resolves with the result.
struct BatchItem {
    texts: Vec<String>,
    resp: std::sync::mpsc::Sender<Result<Vec<Vec<f32>>, String>>,
}

/// Capacity of the coalescing batcher's request queue — ~16 full coalescing
/// batches at the default max_batch=16. The queue is a bounded `sync_channel`:
/// if the collector stalls (e.g. inference queued on the model mutex or the
/// budget), senders block (backpressure) instead of growing the queue without
/// bound. Explicit overflow REJECTION deliberately lives one layer down in
/// `InferenceBudget::acquire_sync` (`Err(Saturated)`), not here — see the
/// `EmbedBatcher` docs.
const EMBED_QUEUE_CAPACITY: usize = 256;

/// Coalescing batcher (embed-batching contract, T582): a collector thread
/// merges concurrent single-text requests arriving within a short window
/// into ONE `embed_batch` call — N concurrent callers pay one ONNX inference
/// (one mutex acquisition) instead of N serialized ones.
///
/// Queue discipline (corrected 2026-10-01, P0-4): the request channel is a
/// BOUNDED `sync_channel` (`EMBED_QUEUE_CAPACITY`). When it is full the
/// sender BLOCKS until the collector drains one batch — backpressure, never
/// unbounded queue growth. This layer does NOT reject: explicit overflow
/// rejection is `InferenceBudget::acquire_sync`'s job (see `embed_batch`),
/// which returns the `Err(Saturated)` the HTTP layer renders as
/// 503 + Retry-After once an operator opts into `[inference.budget]`.
/// (The old comment claimed "bounded queue with explicit rejection" here,
/// but the channel was `mpsc::channel` — unbounded — and only the budget
/// ever rejected. Both halves of that claim are now true: bounded here,
/// rejection at the budget.)
pub struct EmbedBatcher {
    tx: std::sync::mpsc::SyncSender<BatchItem>,
}

impl EmbedBatcher {
    pub fn spawn(
        engine: Arc<EmbeddingEngine>,
        max_batch: usize,
        window_ms: u64,
    ) -> Result<(Self, std::thread::JoinHandle<()>)> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<BatchItem>(EMBED_QUEUE_CAPACITY);
        let handle = std::thread::Builder::new()
            .name("embed-batcher".to_string())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let mut pending = vec![first];
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(window_ms);
                    while pending.len() < max_batch && std::time::Instant::now() < deadline {
                        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
                            Ok(item) => pending.push(item),
                            Err(_) => break,
                        }
                    }
                    let texts: Vec<String> = pending.iter().flat_map(|it| it.texts.clone()).collect();
                    let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
                    let sizes: Vec<usize> = pending.iter().map(|it| it.texts.len()).collect();
                    let result: Result<Vec<Vec<f32>>, String> = engine.embed_batch_raw(&refs, true).map_err(|e| e.to_string());
                    // Split failures (model returned the wrong number of
                    // vectors) take the SAME path as inference failures:
                    // every pending request gets the error and the batcher
                    // thread keeps serving — never a panic, because this
                    // thread runs under `panic = "abort"` in release, where
                    // a panic here kills the whole kernel process.
                    let split: Result<Vec<Vec<Vec<f32>>>, String> = result
                        .and_then(|all| split_batch_results(&sizes, all).map_err(|e| e.to_string()));
                    match split {
                        Ok(split) => {
                            // Each pending request must receive ITS OWN slice:
                            // the merged batch returns embeddings in the same
                            // order as the merged texts. (Before this split,
                            // every caller got the FULL merged batch and
                            // `embed_one` popped the last vector — the wrong
                            // embedding for every caller except the final one
                            // whenever the window merged >1 request.)
                            for (item, slice) in pending.into_iter().zip(split) {
                                let _ = item.resp.send(Ok(slice));
                            }
                        }
                        Err(e) => {
                            for item in pending {
                                let _ = item.resp.send(Err(e.clone()));
                            }
                        }
                    }
                }
            })?;
        Ok((Self { tx }, handle))
    }

    /// Waits for its batch however long it takes: stored text is never dropped.
    pub fn embed_one(&self, text: String) -> Result<Vec<f32>> {
        self.embed_one_within(text, None)
    }

    /// `limit` is for queries, which somebody is waiting on.
    pub fn embed_one_within(&self, text: String, limit: Option<std::time::Duration>) -> Result<Vec<f32>> {
        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        self.tx
            .send(BatchItem { texts: vec![text], resp: resp_tx })
            .map_err(|e| anyhow!("embed batcher channel closed: {e}"))?;
        let answer = match limit {
            Some(limit) => match resp_rx.recv_timeout(limit) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(InferenceBudgetError::Saturated.into());
                }
                other => other.map_err(|e| anyhow!("embed batcher response channel closed: {e}")),
            },
            None => resp_rx.recv().map_err(|e| anyhow!("embed batcher response channel closed: {e}")),
        };
        let mut out = answer?
            .map_err(|e| anyhow!("embed batcher inference failed: {e}"))?;
        out.pop().context("No embedding returned from batcher")
    }

    /// Send a multi-text request through the same coalescing window: the
    /// collector merges it with concurrent single-text requests into ONE
    /// ONNX batch and returns exactly this request's own embeddings, in
    /// order. Used by the reindexer so its chunks share inference with
    /// recall instead of serializing against it on the model Mutex.
    pub fn embed_many(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        self.tx
            .send(BatchItem { texts, resp: resp_tx })
            .map_err(|e| anyhow!("embed batcher channel closed: {e}"))?;
        resp_rx
            .recv()
            .map_err(|e| anyhow!("embed batcher response channel closed: {e}"))?
            .map_err(|e| anyhow!("embed batcher inference failed: {e}"))
    }
}

/// Split a merged batch result back into per-request slices, in the same
/// order the requests were merged. Pure helper so the offset arithmetic is
/// unit-testable without an ONNX model (the wrong-slice bug lived here).
///
/// Returns `Err` when the model produced a different number of embeddings
/// than the batch requested — the unchecked slice index below used to panic,
/// and the collector runs in the `embed-batcher` thread under
/// `panic = "abort"` (Cargo.toml:37), where a panic kills the entire kernel
/// process, not just the affected requests (ROADMAP_O3:60; verified
/// 2026-10-05: the 1:1 input/output invariant is enforced nowhere in
/// fastembed 5.8.0 — the output length comes from the ONNX tensor rows,
/// `text_embedding/output.rs`, not from the input count).
fn split_batch_results(sizes: &[usize], merged: Vec<Vec<f32>>) -> Result<Vec<Vec<Vec<f32>>>> {
    let expected: usize = sizes.iter().sum();
    if merged.len() != expected {
        return Err(anyhow!(
            "batch split: model returned {} embeddings for {} requested ({} pending request(s))",
            merged.len(),
            expected,
            sizes.len()
        ));
    }
    // Length invariant holds: every intermediate `offset + n` <= expected.
    let mut offset = 0usize;
    Ok(sizes
        .iter()
        .map(|&n| {
            let slice = merged[offset..offset + n].to_vec();
            offset += n;
            slice
        })
        .collect())
}

/// Motor denso: fastembed (modelos históricos) o sesión ort directa sobre
/// fichero para los fijados int8. La vía directa evita copiar los 118 MB del
/// ONNX a un Vec (fastembed user-defined exige bytes) y deja que ort mapee
/// el fichero: RSS medido menor, misma inferencia (mean pooling + L2).
enum DenseModel {
    FastEmbed(Box<TextEmbedding>),
    Pinned(Box<PinnedEmbedder>),
    #[cfg(test)]
    Fake,
}

impl DenseModel {
    fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        match self {
            DenseModel::FastEmbed(m) => m
                .embed(texts, None)
                .map_err(|e| anyhow!("Batch inference failed: {e:?}")),
            DenseModel::Pinned(m) => m.embed(texts),
            #[cfg(test)]
            DenseModel::Fake => Ok(vec![vec![1.0; 4]; texts.len()]),
        }
    }
}

/// Embedder de un modelo fijado: ort sobre fichero + tokenizer local.
struct PinnedEmbedder {
    session: ort::session::Session,
    tokenizer: tokenizers::Tokenizer,
    need_token_type_ids: bool,
}

impl PinnedEmbedder {
    fn load(model: &PinnedLocalModel) -> Result<Self> {
        // Probe antes de tocar ort (contrato T1116, ver load_with_device).
        if !onnx_runtime_ort_compatible() {
            return Err(anyhow!(
                "ONNX Runtime dylib missing or incompatible with the pinned ort —                  continuing without this engine"
            ));
        }
        let dir = verify_pinned_files(model)?;
        let mut tokenizer = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| anyhow!("tokenizer de {} ilegible: {e}", model.id))?;
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: 512,
                ..Default::default()
            }))
            .map_err(|e| anyhow!("truncado de {}: {e}", model.id))?;
        let session = ort::session::Session::builder()
            .and_then(|mut b| {
                b = b.with_intra_threads(2)?;
                b = b.with_optimization_level(
                    ort::session::builder::GraphOptimizationLevel::Level1,
                )?;
                b.commit_from_file(dir.join("model_int8.onnx"))
            })
            .map_err(|e| anyhow!("sesión ONNX de {}: {e}", model.id))?;
        let need_token_type_ids = session
            .inputs
            .iter()
            .any(|input| input.name == "token_type_ids");
        Ok(Self { session, tokenizer, need_token_type_ids })
    }

    fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let encodings = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(|e| anyhow!("tokenización: {e}"))?;
        let max_len = encodings.iter().map(|e| e.get_ids().len()).max().unwrap_or(0);
        let n = texts.len();
        let mut ids = vec![0i64; n * max_len];
        let mut mask = vec![0i64; n * max_len];
        let mut types = vec![0i64; n * max_len];
        for (i, enc) in encodings.iter().enumerate() {
            for (j, id) in enc.get_ids().iter().enumerate() {
                ids[i * max_len + j] = *id as i64;
                mask[i * max_len + j] = 1;
                types[i * max_len + j] = enc.get_type_ids()[j] as i64;
            }
        }
        let ids_t = ort::value::Tensor::from_array(([n, max_len], ids))?;
        let mask_t = ort::value::Tensor::from_array(([n, max_len], mask.clone()))?;
        let outputs = if self.need_token_type_ids {
            let types_t = ort::value::Tensor::from_array(([n, max_len], types))?;
            self.session.run(ort::inputs![
                "input_ids" => ids_t, "attention_mask" => mask_t, "token_type_ids" => types_t
            ])?
        } else {
            self.session.run(ort::inputs![
                "input_ids" => ids_t, "attention_mask" => mask_t
            ])?
        };
        let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
        // last_hidden_state [n, seq, dim] -> mean pooling con máscara.
        if shape.len() != 3 || shape[0] as usize != n {
            return Err(anyhow!("salida ONNX inesperada: {shape:?} para {n} textos"));
        }
        let (seq, dim) = (shape[1] as usize, shape[2] as usize);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut vec = vec![0f32; dim];
            let mut count = 0f32;
            for j in 0..seq {
                if mask[i * max_len + j] == 0 {
                    continue;
                }
                count += 1.0;
                let base = (i * seq + j) * dim;
                for d in 0..dim {
                    vec[d] += data[base + d];
                }
            }
            if count > 0.0 {
                for v in &mut vec {
                    *v /= count;
                }
            }
            out.push(vec);
        }
        Ok(out)
    }
}

/// Embedding engine for semantic search.
pub struct EmbeddingEngine {
    model: Mutex<DenseModel>,
    model_type: String,
    dimension: u32,
    cache: Mutex<LruCache<String, Vec<f32>>>,
    /// Coalescing batcher (lazy-spawned when `embed_batching_enabled` is on).
    batcher: Mutex<Option<Arc<EmbedBatcher>>>,
    /// ADR-017 F1: batcher de la clase ROUTING (fallback semántico de do,
    /// anchors, DCR) — ventana y lote propios, separado del batcher global
    /// de recall para eliminar el head-of-line blocking cruzado medido en la
    /// RUN2 del harness (do p50 ×10 con el batcher único). Lazy, solo si
    /// `[silva] embed_batching_routing_enabled` está on.
    routing_batcher: Mutex<Option<Arc<EmbedBatcher>>>,
    /// SHA-256 fingerprint (modelo+revisión+dims+normalización+ficheros) del
    /// engine exacto que produjo un vector — computado UNA vez en el load.
    /// `None` = identidad de pesos no verificable en disco (desconocido
    /// honesto: el engine funciona; las filas quedan marcadas
    /// `unknown-pre-hash` por la migración de boot, nunca falsa procedencia).
    fingerprint: Option<String>,
    /// The process-wide inference budget (tests use their own).
    budget: Arc<InferenceBudget>,
}

#[cfg(test)]
impl EmbeddingEngine {
    pub(crate) fn fake(budget: Arc<InferenceBudget>) -> Self {
        Self {
            model: Mutex::new(DenseModel::Fake),
            model_type: "fake".into(),
            dimension: 4,
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(64).unwrap())),
            batcher: Mutex::new(None),
            routing_batcher: Mutex::new(None),
            fingerprint: None,
            budget,
        }
    }
}


// ── Oleada 2 bloque 2: modelos pequeños fijados por hash, solo locales ──────
//
// Decisión del operador, no jaula: `[memory] embedding_model` elige modelo y
// `[silva] reranker_model` elige reranker (ver docs del operador). Estos tres
// artefactos int8 se provisionan UNA vez con el instalador
// (`scripts/provision_pinned_models.sh`, descarga solo ahí, revisión y
// SHA-256 fijados abajo) y el kernel NUNCA los descarga en runtime: si faltan
// o el hash no coincide, el motor no arranca y el recall sigue por BM25/RRF
// con el motivo en lenguaje llano. Licencias verificadas en HF 2026-12-17:
// e5-small MIT, paraphrase-multilingual-MiniLM-L12-v2 Apache-2.0,
// mmarco-mMiniLMv2 Apache-2.0.
pub struct PinnedLocalModel {
    /// Nombre en config / carpeta bajo `<models>/pinned/`.
    pub id: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub license: &'static str,
    /// Fichero ONNX dentro del repo (el instalador lo baja tal cual).
    pub onnx_repo_path: &'static str,
    pub onnx_sha256: &'static str,
    pub tokenizer_sha256: &'static str,
    pub dim: u32,
}

pub const PINNED_E5_SMALL_INT8: PinnedLocalModel = PinnedLocalModel {
    id: "multilingual-e5-small-int8",
    repo: "intfloat/multilingual-e5-small",
    revision: "614241f622f53c4eeff9890bdc4f31cfecc418b3",
    license: "MIT",
    onnx_repo_path: "onnx/model_qint8_avx512_vnni.onnx",
    onnx_sha256: "dd476dd0c2514e9b9be83aeb3853fac0763e0bdf4a71645407587d77c48a2d88",
    tokenizer_sha256: "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
    dim: 384,
};

pub const PINNED_PARAPHRASE_MINILM_INT8: PinnedLocalModel = PinnedLocalModel {
    id: "paraphrase-multilingual-minilm-int8",
    repo: "sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2",
    revision: "e8f8c211226b894fcb81acc59f3b34ba3efd5f42",
    license: "Apache-2.0",
    onnx_repo_path: "onnx/model_quint8_avx2.onnx",
    onnx_sha256: "98a01d88b7de996cdea58c32ca71208c09968d143798814b2ea09d3439dc334f",
    tokenizer_sha256: "2c3387be76557bd40970cec13153b3bbf80407865484b209e655e5e4729076b8",
    dim: 384,
};

pub const PINNED_MMARCO_RERANKER_INT8: PinnedLocalModel = PinnedLocalModel {
    id: "mmarco-mminilmv2-int8",
    repo: "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1",
    revision: "1427fd652930e4ba29e8149678df786c240d8825",
    license: "Apache-2.0",
    onnx_repo_path: "onnx/model_quint8_avx2.onnx",
    onnx_sha256: "6c2513767fb63d008a4377bef7a7a3555433d9436342bb53e35a3a72ffc52d4b",
    tokenizer_sha256: "62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626",
    dim: 0,
};

/// Modelo fijado que corresponde a un nombre de config, si lo hay. Los
/// alias cortos existen para que el operador no teclee el nombre largo.
pub fn pinned_model_for(embedding_model: &str) -> Option<&'static PinnedLocalModel> {
    let lower = embedding_model.to_lowercase();
    if lower.contains("e5-small") {
        Some(&PINNED_E5_SMALL_INT8)
    } else if lower.contains("paraphrase") {
        Some(&PINNED_PARAPHRASE_MINILM_INT8)
    } else {
        None
    }
}

/// Carpeta local de un modelo fijado: `<models>/pinned/<id>/`.
pub fn pinned_model_dir(model: &PinnedLocalModel) -> std::path::PathBuf {
    crate::config::models_dir_absolute().join("pinned").join(model.id)
}

/// Verifica (SHA-256 en streaming, sin cargar el peso en RAM) los ficheros
/// de un modelo fijado y devuelve su carpeta. Sin red, sin excepciones:
/// hash distinto = no se carga, con el arreglo en el mensaje.
pub fn verify_pinned_files(model: &PinnedLocalModel) -> Result<std::path::PathBuf> {
    let dir = pinned_model_dir(model);
    let onnx_name = if model.id.starts_with("protectai") { "model.onnx" } else { "model_int8.onnx" };
    for (name, expected) in [
        (onnx_name, Some(model.onnx_sha256)),
        ("tokenizer.json", Some(model.tokenizer_sha256)),
        ("config.json", None),
        ("special_tokens_map.json", None),
        ("tokenizer_config.json", None),
    ] {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(anyhow!(
                "modelo local {} no provisionado: falta {} . Arreglo: ejecuta \
                 scripts/provision_pinned_models.sh (descarga solo en el instalador, \
                 revisión {} fijada) o cambia [memory] embedding_model / \
                 [silva] reranker_model en tylluan.toml. Sin él se sigue por BM25/RRF.",
                model.id,
                path.display(),
                model.revision
            ));
        }
        if let Some(expected) = expected {
            let got = sha256_file(&path).unwrap_or_default();
            if got != expected {
                return Err(anyhow!(
                    "modelo local {}: SHA-256 de {name} no coincide con el fijado \
                     (esperado {expected}, en disco {got}). No se carga un peso no \
                     verificado; reprovisiona con scripts/provision_pinned_models.sh.",
                    model.id
                ));
            }
        }
    }
    Ok(dir)
}

/// Rol del texto al embeber. La familia e5 se entrenó con prefijos
/// `query:` / `passage:` y sin ellos el recall cruzado ES↔EN se desploma
/// (medido oleada 2: R@1 cruzado 0,85 con prefijos asimétricos frente a
/// 0,69–0,71 sin ellos o simétricos). El resto de modelos: identidad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingRole {
    Query,
    Passage,
}

/// Prefijo e5 según rol; identidad para cualquier otro modelo. Idempotente:
/// un texto que ya lleva prefijo no se prefija dos veces.
pub fn apply_embedding_prefix(model_type: &str, role: EmbeddingRole, text: &str) -> String {
    if !model_type.contains("e5") {
        return text.to_string();
    }
    let trimmed = text.trim_start();
    if trimmed.starts_with("query:") || trimmed.starts_with("passage:") {
        return text.to_string();
    }
    match role {
        EmbeddingRole::Query => format!("query: {text}"),
        EmbeddingRole::Passage => format!("passage: {text}"),
    }
}

/// Resolve fastembed model enum from config string.
///
/// Unknown names are an `Err`, NOT a silent fallback to the BGE-M3 baseline:
/// a typo in `embedding_model` used to download and load ~1.2GB of a
/// different model without any warning (ROADMAP_O3:61, verified 2026-10-05 —
/// the old `else` branch defaulted to `BGEM3` with an explicit comment).
/// Matching stays substring-based over the same known families as before
/// (including the `models/<name>` path form the loader passes), so every
/// legitimate config value keeps resolving exactly as it did; only names
/// that used to fall through to the baseline are rejected.
pub fn resolve_model(embedding_model: &str) -> Result<EmbeddingModel> {
    let lower = embedding_model.to_lowercase();
    if lower.contains("e5-small") {
        // Oleada 2: artefacto int8 local fijado; el enum solo se usa para
        // metadatos (repo/dim), la carga real va por PinnedEmbedder.
        Ok(EmbeddingModel::MultilingualE5Small)
    } else if lower.contains("paraphrase") {
        Ok(EmbeddingModel::ParaphraseMLMiniLML12V2Q)
    } else if lower.contains("mxbai-q") || lower.contains("mxbai-quantized") {
        Ok(EmbeddingModel::MxbaiEmbedLargeV1Q)
    } else if lower.contains("mxbai") {
        Ok(EmbeddingModel::MxbaiEmbedLargeV1)
    } else if lower.contains("nomic") {
        Ok(EmbeddingModel::NomicEmbedTextV15)
    } else if lower.contains("minilm") {
        Ok(EmbeddingModel::AllMiniLML6V2)
    } else if lower.contains("bge-small") {
        Ok(EmbeddingModel::BGESmallENV15)
    } else if lower.contains("arctic") {
        Ok(EmbeddingModel::SnowflakeArcticEmbedL)
    } else if lower.contains("e5") {
        Ok(EmbeddingModel::MultilingualE5Large)
    } else if lower.contains("bge") {
        // "bge" / "bge-m3" and friends: the project's baseline family.
        Ok(EmbeddingModel::BGEM3)
    } else {
        Err(anyhow!(
            "embedding_model '{embedding_model}' is not a recognized model — refusing to silently substitute BGE-M3. \
             Valid values: mxbai-embed-large, mxbai-q/quantized, nomic-embed-text, minilm, bge-m3, bge-small, \
             snowflake-arctic-embed-l (arctic), multilingual-e5-large (e5), \
             multilingual-e5-small-int8, paraphrase-multilingual-minilm-int8 \
             (or 'none' to disable embeddings and run BM25-only)"
        ))
    }
}

/// Resolve output vector dimension from config string.
pub fn resolve_dimension(embedding_model: &str) -> u32 {
    if embedding_model.is_empty() || embedding_model == "none" {
        return 0;
    }
    let lower = embedding_model.to_lowercase();
    if lower.contains("bge-m3") || lower == "bge" || lower.contains("mxbai") {
        1024
    } else if lower.contains("nomic") {
        768
    } else if lower.contains("minilm") || lower.contains("bge-small") || lower.contains("e5-small") {
        384
    } else {
        // arctic-embed-l, e5-large and any future 1024-dim model.
        1024
    }
}

/// Human-readable model name for logs.
fn model_display_name(embedding_model: &str) -> &'static str {
    let lower = embedding_model.to_lowercase();
    if lower.contains("e5-small") {
        "Multilingual-E5-Small-Int8"
    } else if lower.contains("paraphrase") {
        "Paraphrase-Multilingual-MiniLM-Int8"
    } else if lower.contains("mxbai-q") || lower.contains("mxbai-quantized") {
        "Mxbai-Embed-Large-v1-Quantized"
    } else if lower.contains("mxbai") {
        "Mxbai-Embed-Large-v1"
    } else if lower.contains("bge-m3") {
        "BGE-M3"
    } else if lower.contains("bge-small") {
        "BGE-Small"
    } else if lower.contains("bge") {
        "BGE"
    } else if lower.contains("minilm") {
        "MiniLM-L6-v2"
    } else if lower.contains("nomic") {
        "Nomic-Embed-v1.5"
    } else if lower.contains("arctic") {
        "Snowflake-Arctic-Embed-L"
    } else if lower.contains("e5") {
        "Multilingual-E5-Large"
    } else {
        "BGE-M3"
    }
}

/// Model type string for engine_id().
fn resolve_model_type(embedding_model: &str) -> String {
    let lower = embedding_model.to_lowercase();
    if lower.contains("e5-small") {
        "multilingual-e5-small-int8"
    } else if lower.contains("paraphrase") {
        "paraphrase-multilingual-minilm-int8"
    } else if lower.contains("mxbai-q") || lower.contains("mxbai-quantized") {
        "mxbai-embed-large-q"
    } else if lower.contains("mxbai") {
        "mxbai-embed-large"
    } else if lower.contains("bge-m3") {
        "bge-m3"
    } else if lower.contains("bge-small") {
        "bge-small"
    } else if lower.contains("bge") {
        "bge"
    } else if lower.contains("minilm") {
        "minilm"
    } else if lower.contains("nomic") {
        "nomic"
    } else if lower.contains("arctic") {
        "snowflake-arctic-embed-l"
    } else if lower.contains("e5") {
        "multilingual-e5-large"
    } else {
        "bge-m3"
    }.to_string()
}

// fastembed 5.8's REAL HF-hub cache resolution (verified in its common.rs):
// default cache dir is ".fastembed_cache" RELATIVE TO THE PROCESS CWD, overridable
// via FASTEMBED_CACHE_DIR; pull_from_hf redirects to HF_HOME when that env var is
// set. The home-dir and XDG variants cover older fastembed layouts and Linux
// packaging. Order matters for find_fastembed_snapshot: cwd-relative first, then
// explicit env overrides, then the historical per-user locations.
fn fastembed_cache_dirs() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    // HF-CACHE-ACOPLADA (2026-11-08, directriz de Jose): PRIMER candidato la copia acoplada en la
    // carpeta compartida de modelos. Asi el kernel no depende de `~/.cache` ni de `HF_HOME`, y con
    // `HF_HOME` apuntando a una carpeta vacia sigue encontrando los ONNX.
    // Orden: `TYLLUAN_MODELS_DIR`/`models` -> cwd -> env de fastembed -> historicos.
    let models_dir = std::env::var("TYLLUAN_MODELS_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("models"));
    let acoplado = models_dir.join("fastembed");
    if acoplado.is_dir() {
        out.push(acoplado);
    }
    // fastembed default: cwd-relative ".fastembed_cache" (e.g. cargo test runs
    // with cwd = crate dir -> crates/<crate>/.fastembed_cache).
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join(".fastembed_cache"));
    }
    if let Ok(env_dir) = std::env::var("FASTEMBED_CACHE_DIR")
        && !env_dir.is_empty()
    {
        out.push(std::path::PathBuf::from(env_dir));
    }
    if let Ok(hf_home) = std::env::var("HF_HOME")
        && !hf_home.is_empty()
    {
        out.push(std::path::PathBuf::from(hf_home));
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".fastembed_cache"));
    }
    if let Some(cache) = dirs::cache_dir() {
        out.push(cache.join("fastembed"));
    }
    out
}

/// HF repo of each model type `resolve_model_type` can produce, taken from the
/// same fastembed `ModelInfo` the loader uses, so the two cannot drift.
/// Unknown types never guess a repo.
fn hf_repo_for(model_type: &str) -> Option<String> {
    let name = match model_type {
        // "mxbai-embed-large-q" does not contain the "mxbai-q" spelling.
        "mxbai-embed-large-q" => "mxbai-q",
        "bge-m3" | "bge-small" | "mxbai-embed-large" | "nomic" | "minilm"
        | "snowflake-arctic-embed-l" | "multilingual-e5-large"
        | "multilingual-e5-small-int8" | "paraphrase-multilingual-minilm-int8" => model_type,
        _ => return None,
    };
    let model = resolve_model(name).ok()?;
    TextEmbedding::get_model_info(&model).ok().map(|info| info.model_code.clone())
}

/// Is every file the dense loader reads for this model already on disk? Same
/// repository, file list and cache folder as `load_with_device`. A name that is
/// not recognised is never "cached".
pub fn dense_model_cached(embedding_model: &str) -> bool {
    dense_model_cached_in(&fastembed_hf_cache_dir(), embedding_model)
}

fn dense_model_cached_in(cache: &std::path::Path, embedding_model: &str) -> bool {
    if let Some(pinned) = pinned_model_for(embedding_model) {
        let dir = pinned_model_dir(pinned);
        return ["model_int8.onnx", "tokenizer.json", "config.json",
                "special_tokens_map.json", "tokenizer_config.json"]
            .iter()
            .all(|f| dir.join(f).is_file());
    }
    let Ok(model) = resolve_model(embedding_model) else {
        return false;
    };
    let Ok(info) = TextEmbedding::get_model_info(&model) else {
        return false;
    };
    let required = fastembed_required_files(&info.model_file, &info.additional_files);
    local_complete_snapshot(cache, &info.model_code, &required).is_some()
}

/// Latest (lexicographically max — deterministic across boots) HF revision
/// snapshot fastembed has for this model.
fn find_fastembed_snapshot(model_type: &str) -> Option<std::path::PathBuf> {
    let repo = hf_repo_for(model_type)?;
    let hub_dir = format!("models--{}", repo.replace('/', "--"));
    for cache in fastembed_cache_dirs() {
        let snapshots = cache.join(&hub_dir).join("snapshots");
        let Ok(entries) = std::fs::read_dir(&snapshots) else { continue };
        let mut revs: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        if revs.is_empty() {
            continue;
        }
        revs.sort();
        return revs.pop();
    }
    None
}

// ─────────────────────────────────────────────────────────────────────────────
// D-166 (TL T3813, P1): el motor de embeddings NO baja modelos de HuggingFace.
//
// `[nexus] allow_hf_download = false` (default, D-159) ya se respetaba en
// `maintenance.rs` (`ModelDownloader::download_missing`), en los guilds Python y
// en su puerta de test (`tests/python/test_no_hf_download_and_models_dir.py`).
// El hueco que quedaba era ESTE módulo: los tres motores llamaban a
// `TextEmbedding::try_new` / `SparseTextEmbedding::try_new` /
// `TextRerank::try_new` sin mirar la bandera, y fastembed baja el modelo DENTRO
// de esa llamada — `retrieve_model` -> `pull_from_hf` (text_embedding/impl.rs:50
// y common.rs:163) más los `.get()` de impl.rs:59-67 (los mismos tres patrones en
// sparse_text_embedding/impl.rs:57-65 y reranking/impl.rs:74-80).
//
// Medido (no estimado) el 2026-11-09 con el binario de release `2d4d5385` y dos
// instancias propias arrancadas desde cwd vacíos, con la bandera en `false`:
// ~1,42 GB escritos en `<cwd>/.fastembed_cache` (`models--mixedbread-ai--mxbai-
// embed-large-v1` 1.275,6 MB + `models--jinaai--jina-reranker-v1-turbo-en`
// 146,23 MB). Y en ESTE mismo worktree, sin que nadie lo pidiera, ya había dos
// cachés por-cwd: `E:\tylluan-wt-dsh\.fastembed_cache` (1.421,83 MB: mxbai +
// jina, del 01-11) y `crates/tylluan-kernel/.fastembed_cache` (2.178,87 MB:
// bge-m3, del 19-10) — 3,6 GB duplicados solo por el directorio de trabajo.
// NO verificado: si una captura de red confirmaría que el origen es siempre la
// descarga; la evidencia es el contenido y las fechas de esas carpetas.
// ─────────────────────────────────────────────────────────────────────────────

/// D-166 (b): la cache HF que **se le pasa** a fastembed, en ruta absoluta y
/// compartida (la copia acoplada `<models>/fastembed`, el mismo sitio que
/// [`fastembed_cache_dirs`] ya mira primero).
///
/// Sin `with_cache_dir`, fastembed usa `get_cache_dir()` = `FASTEMBED_CACHE_DIR`
/// o, si no está, `".fastembed_cache"` **relativo al cwd de cada arranque** — de
/// ahí las copias duplicadas de arriba.
///
/// ⚠ Precedencia real: `pull_from_hf` (common.rs:170-172 de fastembed 5.8.0)
/// pone `HF_HOME` **por delante** del `cache_dir` que le pasamos. Por eso el gate
/// comprueba esta misma carpeta, no una distinta: lo que se comprueba es exactamente
/// lo que fastembed va a leer.
fn fastembed_hf_cache_dir() -> std::path::PathBuf {
    if let Some(hf_home) = std::env::var_os("HF_HOME")
        && !hf_home.to_string_lossy().trim().is_empty()
    {
        return std::path::PathBuf::from(hf_home);
    }
    crate::config::models_dir_absolute().join("fastembed")
}

/// Ficheros que fastembed lee **siempre** al montar un motor: el ONNX del modelo,
/// los `additional_files` que declara su `ModelInfo` y los cuatro del tokenizer
/// que pide `load_tokenizer_hf_hub` (common.rs:163-). Cada uno es un `.get()`; si
/// falta uno, fastembed lo baja de HF dentro de `try_new`.
fn fastembed_required_files(model_file: &str, additional_files: &[String]) -> Vec<String> {
    let mut files = vec![model_file.to_string()];
    files.extend(additional_files.iter().cloned());
    files.extend(
        ["tokenizer.json", "config.json", "special_tokens_map.json", "tokenizer_config.json"]
            .map(String::from),
    );
    files
}

/// ¿Hay una revisión del modelo en `cache` con **todos** los ficheros que
/// fastembed va a leer? Revisión más reciente primero (criterio de
/// [`find_fastembed_snapshot`]); si la más nueva está incompleta se mira la
/// siguiente. `None` = haría falta descargar.
fn local_complete_snapshot(
    cache: &std::path::Path,
    hub_model: &str,
    required: &[String],
) -> Option<std::path::PathBuf> {
    if required.is_empty() {
        return None;
    }
    let hub_dir = format!("models--{}", hub_model.replace('/', "--"));
    let hub_path = cache.join(&hub_dir);
    let snapshots = hub_path.join("snapshots");
    let Ok(entries) = std::fs::read_dir(&snapshots) else {
        return None;
    };
    let mut revs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    revs.sort();
    while let Some(rev) = revs.pop() {
        if required.iter().all(|f| rev.join(f).is_file()) {
            // T3875: hf-hub's cache.get() reads refs/main to resolve the
            // commit hash, then looks up snapshots/{hash}/. If refs/main is
            // missing or points to an incomplete snapshot, cache.get()
            // returns None and try_new calls download() — a network request
            // even when allow_hf_download=false. Verify here that refs/main
            // exists and points to a complete snapshot before trusting the
            // gate.
            let refs_main = hub_path.join("refs").join("main");
            if let Ok(commit_hash) = std::fs::read_to_string(&refs_main) {
                let commit_hash = commit_hash.trim();
                if !commit_hash.is_empty() {
                    let ref_snapshot = snapshots.join(commit_hash);
                    if ref_snapshot.is_dir()
                        && required.iter().all(|f| ref_snapshot.join(f).is_file())
                    {
                        return Some(ref_snapshot);
                    }
                    // refs/main points to an incomplete or missing snapshot:
                    // cache.get() would return None → download() → network.
                    return None;
                }
            }
            // No refs/main: hf-hub cannot resolve without network.
            return None;
        }
    }
    None
}

/// `[nexus] allow_hf_download` (default `false`), leído con el mismo idioma que
/// `maintenance.rs:234-236`. Sin config cargada se asume `false` (fail closed).
fn nexus_allow_hf_download() -> bool {
    crate::config::TylluanConfig::load_cached()
        .map(|c| c.try_read().map(|g| g.nexus.allow_hf_download).unwrap_or(false))
        .unwrap_or(false)
}

/// D-166 (a): decide **antes** de tocar fastembed si se puede llamar a `try_new`.
///
/// Con `allow_hf_download = false` el modelo tiene que estar **completo en disco**
/// en `cache` (ver [`fastembed_hf_cache_dir`]): ONNX + `additional_files` + los
/// cuatro del tokenizer. Si falta uno solo se niega la carga; el call site
/// propaga el `Err` y `main.rs` sigue por el camino de degradación que ya tenía
/// (BM25-only, sparse deshabilitado, reranker fuera → RRF puro).
///
/// Nota honesta de alcance: un modelo ya provisionado puede seguir haciendo una
/// petición de **metadatos** a HF (`hf_hub` llama a `info()` antes de `get()`).
/// Esta puerta corta la descarga del peso; no afirma que no quede ningún request
/// de red en el camino provisionado.
fn hf_download_gate(
    cache: &std::path::Path,
    hub_model: &str,
    model_file: &str,
    additional_files: &[String],
    allow_hf_download: bool,
) -> std::result::Result<(), String> {
    let required = fastembed_required_files(model_file, additional_files);
    let local = local_complete_snapshot(cache, hub_model, &required);
    if allow_hf_download {
        if local.is_none() {
            warn!(
                "D-166: allow_hf_download=true y {} no está completo en {} — fastembed lo DESCARGARÁ ahí ({}. Se recomienda dejar los ficheros en models/ y dejar la bandera en false).",
                hub_model,
                cache.display(),
                required.join(", ")
            );
        }
        return Ok(());
    }
    match local {
        Some(snapshot) => {
            info!(
                "🔒 D-166: {} ya está en disco ({}) — sin descarga de HuggingFace (allow_hf_download=false).",
                hub_model,
                snapshot.display()
            );
            Ok(())
        }
        None => Err(format!(
            "allow_hf_download=false y {} no está completo en {}: hacen falta {} dentro de models--{}/snapshots/<rev>/. \
             Ninguna capa del motor descarga pesos con esta bandera — se sigue por BM25-only / RRF puro. \
             Para resolverlo: deja los ficheros en {} o activa [nexus] allow_hf_download = true a propósito.",
            hub_model,
            cache.display(),
            required.join(", "),
            hub_model.replace('/', "--"),
            cache.display()
        )),
    }
}

/// Streaming SHA-256 of a file (64 KiB chunks — tokenizer 17 MB, ONNX graph
/// 725 KB; worst case a single-file model ~550 MB, ~1 s once per boot).
fn sha256_file(path: &std::path::Path) -> Option<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

// ─── T-DSH-54: caché persistente de huellas (evita re-hashear 1,34 GB por boot) ──
//
// `compute_engine_fingerprint` hashea el `model.onnx` del snapshot (hoy 1,34 GB
// para mxbai, con los pesos inline) + `tokenizer.json` (17 MB). En el arranque
// del 22-23 oct eso costaba 12-15 s antes de abrir el puerto (medido en
// IMPL_T-DSH-53). La huella solo cambia si cambia el CONTENIDO del fichero, y
// el contenido de un snapshot de HF es inmutable por revisión; con la clave
// (ruta, tamaño, mtime) podemos reutilizar el sha256 mientras el fichero no se
// toque. El JSON vive bajo el DATA_DIR (`TYLLUAN_DATA_DIR` o `data/`) y se
// escribe de forma atómica (tmp + rename). Un fallo de lectura/escritura de la
// caché NUNCA rompe la huella: se recalcula y se sigue.

/// Nombre del fichero de caché dentro del DATA_DIR.
const FINGERPRINT_CACHE_FILE: &str = "fingerprint_cache.json";
const FINGERPRINT_CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FingerprintCacheEntry {
    size: u64,
    mtime_ns: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FingerprintCache {
    #[serde(default = "fingerprint_cache_version")]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, FingerprintCacheEntry>,
}

fn fingerprint_cache_version() -> u32 {
    FINGERPRINT_CACHE_VERSION
}

impl Default for FingerprintCache {
    fn default() -> Self {
        Self { version: FINGERPRINT_CACHE_VERSION, entries: BTreeMap::new() }
    }
}

/// Ruta del JSON de caché: `<DATA_DIR>/fingerprint_cache.json`, con
/// `TYLLUAN_DATA_DIR` como override (el kernel usa `data/` por defecto).
fn fingerprint_cache_path() -> std::path::PathBuf {
    let data_dir = std::env::var_os("TYLLUAN_DATA_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from("data"));
    data_dir.join(FINGERPRINT_CACHE_FILE)
}

/// Clave de caché: (ruta, tamaño, mtime en ns). `None` si el fichero no es
/// legible o no es regular (entonces no hay nada que cachear).
fn fingerprint_cache_key(path: &std::path::Path) -> Option<(String, u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)?;
    Some((path.to_string_lossy().to_string(), meta.len(), mtime_ns))
}

fn read_fingerprint_cache(path: &std::path::Path) -> FingerprintCache {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return FingerprintCache::default();
    };
    match serde_json::from_str::<FingerprintCache>(&raw) {
        // JSON corrupto o de otra versión -> caché vacía, se recalcula.
        Ok(cache) if cache.version == FINGERPRINT_CACHE_VERSION => cache,
        _ => FingerprintCache::default(),
    }
}

/// Escritura atómica: JSON a un temporal en el mismo directorio y rename. En
/// Windows el rename falla si el destino existe, así que se reintenta tras
/// borrarlo. Cualquier fallo se ignora (la caché es una optimización).
fn write_fingerprint_cache(path: &std::path::Path, cache: &FingerprintCache) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(json) = serde_json::to_vec_pretty(cache) else {
        return;
    };
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, &json).is_err() {
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::rename(&tmp, path);
    }
}

/// D-44: solo el grafo grande (mxbai ~1,34 GB) merece el aviso de "esto tarda";
/// el `tokenizer.json` (17 MB) no. Por debajo de este tamaño el hash es tan
/// rápido que un `info!` por arranque sería ruido.
const FINGERPRINT_SLOW_LOG_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;

fn needs_slow_fingerprint_log(size_bytes: u64) -> bool {
    size_bytes >= FINGERPRINT_SLOW_LOG_THRESHOLD_BYTES
}

/// `sha256_file` con caché opcional. `cache_path=None` = comportamiento
/// anterior (hash directo, sin leer/escribir nada). La huella devuelta es
/// SIEMPRE el sha256 real del contenido: la caché solo evita recalcularlo.
fn sha256_file_cached(
    path: &std::path::Path,
    cache_path: Option<&std::path::Path>,
) -> Option<String> {
    sha256_file_cached_status(path, cache_path).map(|(hash, _)| hash)
}

/// Igual que [`sha256_file_cached`] pero devuelve también si salió de la caché.
/// D-44 usa el `false` (miss) para avisar del primer arranque: en un DATA_DIR
/// nuevo el sha256 de 1,34 GB tarda 15-27 s y sin log parece un cuelgue.
fn sha256_file_cached_status(
    path: &std::path::Path,
    cache_path: Option<&std::path::Path>,
) -> Option<(String, bool)> {
    let key = fingerprint_cache_key(path)?;
    let mut cache = cache_path.map(read_fingerprint_cache).unwrap_or_default();
    if let Some(entry) = cache.entries.get(&key.0)
        && entry.size == key.1
        && entry.mtime_ns == key.2
        && !entry.sha256.is_empty()
    {
        return Some((entry.sha256.clone(), true));
    }
    let slow = needs_slow_fingerprint_log(key.1);
    if slow {
        info!(
            "Calculating model fingerprint: hashing {} ({:.2} GB). This is normal on the first boot for this DATA_DIR and can take 15-27 s; next boots reuse the cache.",
            path.display(),
            key.1 as f64 / (1024.0 * 1024.0 * 1024.0)
        );
    }
    let started = std::time::Instant::now();
    let hash = sha256_file(path)?;
    if slow {
        info!(
            "Model fingerprint calculated in {:.1}s: {}",
            started.elapsed().as_secs_f64(),
            path.display()
        );
    }
    if let Some(cache_path) = cache_path {
        cache.version = FINGERPRINT_CACHE_VERSION;
        cache.entries.insert(
            key.0,
            FingerprintCacheEntry { size: key.1, mtime_ns: key.2, sha256: hash.clone() },
        );
        write_fingerprint_cache(cache_path, &cache);
    }
    Some((hash, false))
}

/// Canonical fingerprint v1 (format `sha256:<64 hex>`): deterministic parts,
/// NO volatile inputs (no mtimes, no absolute paths) — an identical
/// re-download keeps the SAME fingerprint and does NOT trigger a re-embed
/// storm. It changes only when model, HF revision, dims, normalization or
/// file content change — exactly when re-embedding is semantically correct
/// (get_stale_embeddings consumes it via engine_hash).
pub(crate) fn fingerprint_from_parts(parts: &[(&str, String)]) -> String {
    use sha2::Digest;
    let mut canonical = String::new();
    for (key, value) in parts {
        canonical.push_str(key);
        canonical.push('=');
        canonical.push_str(value);
        canonical.push('\n');
    }
    format!("sha256:{:x}", sha2::Sha256::digest(canonical.as_bytes()))
}

/// ONNX graph inside an HF snapshot. fastembed models use TWO layouts:
/// `onnx/model.onnx` (bge-m3, arctic-embed-l, mxbai...) and `model.onnx` at
/// the snapshot root (Qdrant/multilingual-e5-large-onnx). Returns the first
/// that exists — `None` if the snapshot has neither (honest unknown).
fn locate_onnx_graph(snapshot: &std::path::Path) -> Option<std::path::PathBuf> {
    for rel in ["onnx/model.onnx", "model.onnx"] {
        let candidate = snapshot.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Fingerprint of the engine fastembed just loaded (TL-approved design
/// 2026-10-05): model type + HF revision + output dims + normalization +
/// content hashes of the ONNX graph and the tokenizer + byte size of the
/// external weights blob. Never reads the multi-GB weights blob itself;
/// revision sha + graph/tokenizer hashes + size pin the identity.
/// `None` = cache not found (honest unknown, never guessed).
///
/// T-DSH-54: el sha256 del grafo (1,34 GB en mxbai, con los pesos inline) se
/// cachea en `<DATA_DIR>/fingerprint_cache.json` con clave (ruta, tamaño,
/// mtime). El FORMATO de la huella no cambia: solo se evita re-leer el fichero
/// cuando sus metadatos no han cambiado. `compute_engine_fingerprint_from_snapshot`
/// permite testear sin el caché real de fastembed.
pub(crate) fn compute_engine_fingerprint(model_type: &str, dimension: u32) -> Option<String> {
    let snapshot = find_fastembed_snapshot(model_type)?;
    let cache_path = fingerprint_cache_path();
    compute_engine_fingerprint_from_snapshot(&snapshot, model_type, dimension, Some(&cache_path))
}

/// Núcleo de `compute_engine_fingerprint`, con caché opcional (tests: `None`
/// = hash directo, sin tocar disco salvo los ficheros del snapshot).
fn compute_engine_fingerprint_from_snapshot(
    snapshot: &std::path::Path,
    model_type: &str,
    dimension: u32,
    cache_path: Option<&std::path::Path>,
) -> Option<String> {
    let graph = locate_onnx_graph(snapshot)?;
    let graph_hash = sha256_file_cached(&graph, cache_path)?;
    let tokenizer_hash = sha256_file_cached(&snapshot.join("tokenizer.json"), cache_path)
        .unwrap_or_else(|| "absent".to_string());
    let data_size = graph
        .parent()
        .map(|dir| dir.join("model.onnx_data"))
        .as_deref()
        .map(std::fs::metadata)
        .map(|m| m.map(|meta| meta.len().to_string()).unwrap_or_else(|_| "none".to_string()))
        .unwrap_or_else(|| "none".to_string());
    let revision = snapshot.file_name()?.to_str()?.to_string();
    let parts: Vec<(&str, String)> = vec![
        ("scheme", "v1".to_string()),
        ("model_type", model_type.to_string()),
        ("revision", revision),
        ("dims", dimension.to_string()),
        ("norm", "l2".to_string()),
        ("graph_sha256", graph_hash),
        ("tokenizer_sha256", tokenizer_hash),
        ("weights_data_size", data_size),
    ];
    Some(fingerprint_from_parts(&parts))
}

/// Checks whether the ONNX Runtime shared library is actually loadable,
/// WITHOUT ever calling into `ort` -- see the long comment at this
/// function's call site in main.rs (catch_unwind cannot save us under
/// `panic = "abort"`, confirmed live 2026-08-23 via G2's CI job).
///
/// LOADABILITY only: a library that loads can still be far too old for the
/// pinned `ort` (ONNX Runtime 1.5.2 reproduced this 2026-10-12 -- loadable,
/// then `ort::api()` aborts the process on the version check). Every gate
/// that precedes an actual `ort` call must use
/// [`onnx_runtime_ort_compatible`] below, not this function.
///
/// Mirrors `ort`'s own load-dynamic resolution order: `ORT_DYLIB_PATH` env
/// var first if set (same variable `ort` and this project's docs already
/// reference for CUDA/custom builds), otherwise the platform-default shared
/// library name resolved through the OS's normal dynamic-linker search path
/// (LD_LIBRARY_PATH on Linux, PATH on Windows, DYLD_LIBRARY_PATH on macOS --
/// all handled by `libloading`/`dlopen`/`LoadLibrary` themselves, nothing
/// this function needs to reimplement).
pub fn onnx_runtime_available() -> bool {
    let candidate = onnx_dylib_candidate();
    // Safety: we only probe loadability and immediately drop the handle --
    // no symbols are looked up, no code from the library is executed beyond
    // whatever the dynamic linker itself runs on load (identical to what
    // `ort` would trigger anyway if this check passes and it loads for
    // real). `libloading::Library::new` is unsafe because arbitrary
    // dynamic-library load/init code is inherently unsafe in general, not
    // because of anything specific to this call.
    match unsafe { libloading::Library::new(&candidate) } {
        Ok(lib) => {
            drop(lib);
            true
        }
        Err(e) => {
            info!("🔍 ONNX Runtime probe: '{}' not loadable ({}) -- will skip ort entirely", candidate, e);
            false
        }
    }
}

/// The dylib name both probes below check: `ORT_DYLIB_PATH` if set, else the
/// platform default — the exact resolution order `ort`'s `dylib_path()`
/// (ort-2.0.0-rc.10/src/lib.rs:80) uses. Shared so the loadability probe and
/// the compatibility probe can never disagree about WHICH library they mean.
fn onnx_dylib_candidate() -> String {
    std::env::var("ORT_DYLIB_PATH").unwrap_or_else(|_| {
        if cfg!(target_os = "windows") {
            "onnxruntime.dll".to_string()
        } else if cfg!(target_os = "macos") {
            "libonnxruntime.dylib".to_string()
        } else {
            "libonnxruntime.so".to_string()
        }
    })
}

/// Pure version gate mirroring `ort-2.0.0-rc.10/src/lib.rs:166-179`: `ort`
/// reads the MINOR component of `GetVersionString()` ("1.{minor}.{patch}")
/// and **panics** when it is `< ort::MINOR_VERSION` — a panic that under this
/// workspace's release profile (`panic = "abort"`) is a hard process abort,
/// not an unwind anyone can catch. Unparseable/absent minor counts as 0 →
/// incompatible (fail closed), matching ort's `.unwrap_or(0)`. A NEWER minor
/// than `ort::MINOR_VERSION` is only a warning inside ort, so it stays
/// compatible here too.
pub fn ort_version_compatible(version: &str) -> bool {
    let minor = version.split('.').nth(1).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    minor >= ort::MINOR_VERSION
}

/// Checks whether the loadable ONNX Runtime dylib is actually COMPATIBLE with
/// the pinned `ort` — i.e. it will survive every check `ort::api()` performs
/// (ort-2.0.0-rc.10/src/lib.rs:155-181), which all panic instead of
/// returning `Err`. Under `panic = "abort"` those panics are hard aborts
/// (`catch_unwind` is a documented no-op: unwinding itself is compiled out —
/// confirmed live 2026-08-23 via G2's CI job, and the failure mode was
/// reproduced again 2026-10-12 with a Windows runner whose PATH had ONNX
/// Runtime 1.5.2: loadable, so the old gate let `ort` run, and `ort` aborted
/// the boot smoke at the version check).
///
/// Check-for-check mirror of `ort::api()` — EVERY failure returns `false`,
/// never a panic (no unwrap/expect anywhere below: this runs on the boot path
/// of a `panic = "abort"` binary, where an unwrap is an unrecoverable crash):
///   1. dylib loads (same resolution as [`onnx_runtime_available`])
///   2. `OrtGetApiBase` symbol present   (ort: `.expect(...)`)
///   3. base pointer non-null            (ort: `assert!`)
///   4. `GetVersionString` non-null and minor ≥ `ort::MINOR_VERSION` (ort panics on `Ordering::Less`)
///   5. `GetApi(ORT_API_VERSION)` non-null (ort: `NonNull::new().expect`)
///
/// ⚠️ Accepted risk, documented on purpose (TL ruling T1105, 2026-10-12):
/// steps 2-5 execute code from whatever library `ORT_DYLIB_PATH` points at.
/// A broken/malicious dylib can crash the process in ways no version check
/// can prevent. That risk is inherent to `ort`'s load-dynamic model and
/// strictly no worse than letting `ort` load the same library itself — which
/// is exactly what this gate decides.
pub fn onnx_runtime_ort_compatible() -> bool {
    let candidate = onnx_dylib_candidate();
    let lib = match unsafe { libloading::Library::new(&candidate) } {
        Ok(lib) => lib,
        Err(e) => {
            info!("🔍 ONNX Runtime compat probe: '{}' not loadable ({}) -- skipping ort entirely", candidate, e);
            return false;
        }
    };
    let base_getter: libloading::Symbol<unsafe extern "system" fn() -> *const ort_sys::OrtApiBase> =
        match unsafe { lib.get(b"OrtGetApiBase") } {
            Ok(sym) => sym,
            Err(e) => {
                info!(
                    "🔍 ONNX Runtime compat probe: '{}' lacks the OrtGetApiBase symbol ({}) -- incompatible",
                    candidate, e
                );
                return false;
            }
        };
    let base = unsafe { base_getter() };
    if base.is_null() {
        warn!("🔍 ONNX Runtime compat probe: '{}' OrtGetApiBase() returned null -- incompatible", candidate);
        return false;
    }
    let version_ptr = unsafe { ((*base).GetVersionString)() };
    if version_ptr.is_null() {
        warn!("🔍 ONNX Runtime compat probe: '{}' GetVersionString() returned null -- incompatible", candidate);
        return false;
    }
    let version = unsafe { std::ffi::CStr::from_ptr(version_ptr) }.to_string_lossy();
    if !ort_version_compatible(&version) {
        warn!(
            "🔍 ONNX Runtime compat probe: '{}' reports version '{}' -- the pinned ort needs 1.{}.x, incompatible (fallbacks engage)",
            candidate, version, ort::MINOR_VERSION
        );
        return false;
    }
    let api = unsafe { ((*base).GetApi)(ort_sys::ORT_API_VERSION) };
    if api.is_null() {
        warn!(
            "🔍 ONNX Runtime compat probe: '{}' GetApi({}) returned null -- incompatible",
            candidate, ort_sys::ORT_API_VERSION
        );
        return false;
    }
    info!(
        "🔍 ONNX Runtime compat probe: '{}' version '{}' OK (pinned ort requires 1.{}.x)",
        candidate, version, ort::MINOR_VERSION
    );
    true
}

/// D2: version de ONNX Runtime que este binario necesita, en lenguaje llano.
/// El pin es `ort =2.0.0-rc.10` / `ort-sys =2.0.0-rc.10` (ORT_API_VERSION
/// 22), asi que la dylib tiene que ser 1.22.x o mas nueva;
/// `scripts/install_onnxruntime.sh` instala exactamente 1.22.0 (alineado).
pub fn ort_requerido() -> String {
    format!("1.{}.x o mas nueva", ort::MINOR_VERSION)
}

/// D2: version de la dylib ONNX que se encuentra en esta maquina, si se
/// puede leer sin llamar a `ort` (mismos pasos seguros de la sonda de
/// compatibilidad). `None` = no hay dylib cargable o no declara version.
/// Solo para diagnostico: la puerta de arranque sigue siendo
/// [`onnx_runtime_ort_compatible`].
pub fn onnx_version_encontrada() -> Option<String> {
    let candidate = onnx_dylib_candidate();
    let lib = unsafe { libloading::Library::new(&candidate) }.ok()?;
    let base_getter: libloading::Symbol<unsafe extern "system" fn() -> *const ort_sys::OrtApiBase> =
        unsafe { lib.get(b"OrtGetApiBase") }.ok()?;
    let base = unsafe { base_getter() };
    if base.is_null() {
        return None;
    }
    let version_ptr = unsafe { ((*base).GetVersionString)() };
    if version_ptr.is_null() {
        return None;
    }
    Some(
        unsafe { std::ffi::CStr::from_ptr(version_ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// D2: por que el reranker no esta rerankeando. Conjunto cerrado: /health y
/// el log dicen la causa y el arreglo en lenguaje llano en vez del generico
/// «fallback a RRF puro» que salia igual para config, dylib y pesos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankerCausa {
    DesactivadoPorConfig,
    OnnxAusenteOIncompatible,
    ModeloAusente,
    CargaFallida,
}

impl RerankerCausa {
    pub fn codigo(self) -> &'static str {
        match self {
            RerankerCausa::DesactivadoPorConfig => "desactivado_por_config",
            RerankerCausa::OnnxAusenteOIncompatible => "onnx_ausente_o_incompatible",
            RerankerCausa::ModeloAusente => "modelo_ausente",
            RerankerCausa::CargaFallida => "carga_fallida",
        }
    }

    /// Diagnostico accionable. Solo la causa ONNX lleva versiones (la
    /// encontrada se pasa aparte para no sondear la dylib al formatear).
    pub fn diagnostico(self, version_encontrada: Option<&str>) -> String {
        match self {
            RerankerCausa::DesactivadoPorConfig => {
                "Reranker desactivado a proposito ([silva] reranker_enabled=false): el recall ordena solo con RRF. No es un fallo.".to_string()
            }
            RerankerCausa::OnnxAusenteOIncompatible => format!(
                "El reranker no puede arrancar: falta ONNX Runtime o es incompatible (encontrada: {}; necesaria: {}). El recall sigue funcionando, ordenando solo con RRF (peor orden, misma memoria). Arreglo: bash scripts/install_onnxruntime.sh, o apunta ORT_DYLIB_PATH a una libonnxruntime compatible, y reinicia.",
                version_encontrada.unwrap_or("ninguna cargable"),
                ort_requerido()
            ),
            RerankerCausa::ModeloAusente => {
                "El reranker no puede arrancar: faltan los pesos del modelo en disco y las descargas estan apagadas (allow_hf_download=false). El recall ordena solo con RRF. Arreglo: deja los pesos en la carpeta de modelos o activa [nexus] allow_hf_download=true a proposito.".to_string()
            }
            RerankerCausa::CargaFallida => {
                "El reranker no pudo cargar (ver el detalle en el log de arranque). El recall ordena solo con RRF hasta que cargue; se reintenta en la siguiente recarga.".to_string()
            }
        }
    }
}

/// D2: clasifica el error de carga del reranker en causa cerrada.
pub fn clasificar_fallo_reranker(error: &str) -> RerankerCausa {
    let e = error.to_ascii_lowercase();
    if e.contains("onnx runtime dylib") || e.contains("incompatible with the pinned ort") {
        RerankerCausa::OnnxAusenteOIncompatible
    } else if e.contains("allow_hf_download") || e.contains("no está completo") || e.contains("no esta completo") {
        RerankerCausa::ModeloAusente
    } else {
        RerankerCausa::CargaFallida
    }
}

/// D2: estado visible del reranker para /health y el log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerankerEstado {
    /// Cargado y rerankeando.
    Activo,
    /// Apagado por config: no degrada.
    Desactivado,
    /// Deberia estar y no esta: recall en RRF puro, degrada readiness.
    FallbackRrf { causa: RerankerCausa, detalle: String },
    /// Liberado por TTL de inactividad: se recarga al usarlo, no degrada.
    Liberado,
    /// Aun nadie lo ha intentado cargar en este proceso.
    SinInicializar,
}

impl RerankerEstado {
    pub fn codigo(&self) -> &'static str {
        match self {
            RerankerEstado::Activo => "activo",
            RerankerEstado::Desactivado => "desactivado",
            RerankerEstado::FallbackRrf { .. } => "degradado_rrf",
            RerankerEstado::Liberado => "liberado_por_inactividad",
            RerankerEstado::SinInicializar => "sin_inicializar",
        }
    }

    pub fn degradado(&self) -> bool {
        matches!(self, RerankerEstado::FallbackRrf { .. })
    }

    /// JSON para /health?verbose: estado, causa y arreglo en lenguaje llano,
    /// con las versiones ONNX cuando la causa es la dylib.
    pub fn health_json(&self) -> serde_json::Value {
        match self {
            RerankerEstado::Activo => serde_json::json!({
                "ok": true, "estado": self.codigo(),
            }),
            RerankerEstado::Desactivado => serde_json::json!({
                "ok": false, "estado": self.codigo(),
                "causa": RerankerCausa::DesactivadoPorConfig.codigo(),
                "diagnostico": RerankerCausa::DesactivadoPorConfig.diagnostico(None),
            }),
            RerankerEstado::FallbackRrf { causa, detalle } => {
                let encontrada = if *causa == RerankerCausa::OnnxAusenteOIncompatible {
                    onnx_version_encontrada()
                } else {
                    None
                };
                serde_json::json!({
                    "ok": false, "estado": self.codigo(),
                    "causa": causa.codigo(),
                    "diagnostico": causa.diagnostico(encontrada.as_deref()),
                    "detalle": detalle,
                    "ort_requerido": ort_requerido(),
                    "ort_encontrado": encontrada,
                })
            }
            RerankerEstado::Liberado => serde_json::json!({
                "ok": false, "estado": self.codigo(),
                "diagnostico": "Reranker liberado por inactividad (TTL); se recarga solo en la proxima consulta.",
            }),
            RerankerEstado::SinInicializar => serde_json::json!({
                "ok": false, "estado": self.codigo(),
                "diagnostico": "El reranker aun no se ha intentado cargar en este proceso.",
            }),
        }
    }
}

/// Resolves the effective ONNX thread cap considering:
/// 1. `TYLLUAN_ORT_THREADS` environment variable (highest priority override).
/// 2. `ORT_NUM_THREADS` environment variable.
/// 3. `configured`: programmatic/config value (e.g. `[inference] max_threads` in `tylluan.toml` or `--threads` CLI).
///
/// Any parsed or configured thread count is clamped to a minimum of 1.
/// Returns `None` if no thread cap is specified (allowing the engine/runtime to use its default parallelism).
pub fn resolve_onnx_thread_cap(configured: Option<usize>) -> Option<usize> {
    if let Ok(val) = std::env::var("TYLLUAN_ORT_THREADS") {
        if let Ok(n) = val.trim().parse::<usize>() {
            return Some(n.max(1));
        } else {
            warn!("⚠️ Invalid TYLLUAN_ORT_THREADS value '{}', ignoring", val);
        }
    }

    if let Ok(val) = std::env::var("ORT_NUM_THREADS") {
        if let Ok(n) = val.trim().parse::<usize>() {
            return Some(n.max(1));
        } else {
            warn!("⚠️ Invalid ORT_NUM_THREADS value '{}', ignoring", val);
        }
    }

    configured.map(|n| n.max(1))
}

/// Cap used when nothing is configured (CAMINO 3.9): embedding in the
/// background must leave cores for searches and for the rest of the machine.
/// A quarter of the logical CPUs, between 1 and 4.
pub fn default_onnx_thread_cap(logical_cpus: usize) -> usize {
    (logical_cpus / 4).clamp(1, 4)
}

/// The cap the kernel applies: env, then configuration, then the default.
fn effective_onnx_thread_cap(configured: Option<usize>) -> usize {
    resolve_onnx_thread_cap(configured).unwrap_or_else(|| {
        default_onnx_thread_cap(std::thread::available_parallelism().map_or(1, |n| n.get()))
    })
}

/// Applies the resolved thread cap to the process environment variables and,
/// if the ONNX Runtime dynamic library is available, initializes the global
/// ONNX Runtime thread pool with the specified intra-op threads and 1 inter-op thread.
///
/// T-DSH-55: ¿ya se aplicó el cap/`ort::init` en el hilo principal? Evita que
/// las cargas paralelas vuelvan a tocar el entorno a la vez.
static ONNX_CAP_ALREADY_APPLIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Calling this multiple times is safe:
/// - Environment variables (`ORT_NUM_THREADS`, `OMP_NUM_THREADS`, `RAYON_NUM_THREADS`) are set/updated.
/// - The global ONNX Runtime thread pool is committed once via `ort::init().commit()`.
///   Subsequent calls will detect that the environment is already committed.
///
/// Safety guard: If `onnx_runtime_ort_compatible()` is false, `ort::init()` is NEVER called,
/// preventing uncatchable aborts under `panic = "abort"` (loadable alone is
/// NOT enough — a too-old dylib passes the loadability probe and then aborts
/// inside `ort::api()`'s version check; 2026-10-12).
pub fn apply_onnx_thread_cap(cap: Option<usize>) -> Option<usize> {
    let resolved = Some(effective_onnx_thread_cap(cap));
    // T-DSH-55: el arranque llama a esto UNA vez en el hilo principal ANTES de
    // lanzar las 3 cargas ONNX en paralelo. Las llamadas internas de cada
    // `load_*` (cap=None) deben ser no-op: `std::env::set_var` concurrente con
    // lecturas de entorno de fastembed/ort no es seguro. Los tests que pasan
    // un cap explícito (Some) siguen aplicándolo siempre.
    if cap.is_none() && ONNX_CAP_ALREADY_APPLIED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return resolved;
    }
    // Only an explicit cap is exported: child processes (guilds with their own
    // inference) must not inherit the default meant for the kernel's embedder.
    if let Some(threads) = resolve_onnx_thread_cap(cap) {
        let threads_str = threads.to_string();
        // Propagate to standard multi-threading env vars for child libraries / OpenMP / Rayon.
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("ORT_NUM_THREADS", &threads_str);
            std::env::set_var("OMP_NUM_THREADS", &threads_str);
            std::env::set_var("RAYON_NUM_THREADS", &threads_str);
        }
    }

    if let Some(threads) = resolved {
        if onnx_runtime_ort_compatible() {
            match ort::environment::GlobalThreadPoolOptions::default()
                .with_intra_threads(threads)
                .and_then(|opts| opts.with_inter_threads(1))
            {
                Ok(pool_opts) => {
                    match ort::init().with_global_thread_pool(pool_opts).commit() {
                        Ok(true) => {
                            info!(
                                "🧵 ONNX Runtime: configured global thread pool with {} intra-threads (inter=1)",
                                threads
                            );
                        }
                        Ok(false) => {
                            tracing::debug!(
                                "ONNX Runtime environment already committed; retaining existing thread pool (requested {})",
                                threads
                            );
                        }
                        Err(e) => {
                            warn!(
                                "Failed to commit global ONNX thread pool (threads={}): {}",
                                threads, e
                            );
                        }
                    }
                }
                Err(e) => {
                    warn!("Failed to build GlobalThreadPoolOptions (threads={}): {}", threads, e);
                }
            }
        } else {
            tracing::debug!("ONNX Runtime dynamic library not available, skipping ort::init global thread pool");
        }
    }
    resolved
}

/// Resultado de una carga de motor lanzada con `spawn_blocking` (T-DSH-55).
///
/// El arranque lanza las tres sesiones ONNX (sparse, dense, reranker) en
/// paralelo y las espera con [`await_engine_load`]. Un fallo de UNA sesión
/// no aborta el arranque: se convierte en `Failed(mensaje)` y el `main`
/// mantiene EXACTAMENTE los caminos de degradación que ya tenía (sparse
/// deshabilitado, BM25-only, fallback RRF). `JoinError` (panic de la tarea)
/// también cae en `Failed`: antes el reranker lo cubría con `catch_unwind`
/// (no-op bajo `panic="abort"`), y las otras dos abortaban igual que ahora.
#[doc(hidden)]
#[derive(Debug)]
pub enum EngineLoadOutcome<T> {
    Loaded(T),
    Failed(String),
}

/// Espera una carga de motor de `spawn_blocking` y normaliza éxito/fallo.
#[doc(hidden)]
pub async fn await_engine_load<T: Send + 'static>(
    handle: tokio::task::JoinHandle<Result<T, anyhow::Error>>,
) -> EngineLoadOutcome<T> {
    match handle.await {
        Ok(Ok(engine)) => EngineLoadOutcome::Loaded(engine),
        Ok(Err(e)) => EngineLoadOutcome::Failed(format!("{e:#}")),
        Err(join_err) => EngineLoadOutcome::Failed(format!("tarea de carga de motor abortada: {join_err}")),
    }
}

impl EmbeddingEngine {
    /// D-160: cierra los hilos coalescentes del batcher.
    ///
    /// Sin esto el motor **no se puede liberar**: el hilo del batcher guarda un
    /// `Arc<EmbeddingEngine>` durante toda su vida y el motor guarda el `tx` del
    /// batcher, así que hay un ciclo y el `strong_count` nunca llega a cero.
    /// Tirar el `tx` cierra el canal, el hilo termina y su `Arc` cae. Idempotente.
    pub fn shutdown_batchers(&self) {
        let batcher = self
            .batcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let routing = self
            .routing_batcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(batcher);
        drop(routing);
    }

    /// Initialize the embedding engine using fastembed.
    pub fn load(model_name: &str) -> Result<Self> {
        Self::load_with_device(model_name, &InferenceDevice::Cpu)
    }

    /// Initialize with an explicit execution device (cpu / directml / cuda).
    pub fn load_with_device(model_name: &str, device: &InferenceDevice) -> Result<Self> {
        // Fail closed BEFORE fastembed/ort touch the dylib: TextEmbedding::try_new
        // goes through ort::api(), which PANICS on a missing or too-old ONNX
        // Runtime — a hard abort under release panic="abort" (reproduced with
        // 1.5.2 on PATH, 2026-10-12; a plain loadability check waves it through).
        // Returning Err degrades cleanly: main.rs logs it and continues
        // BM25-only (engine pre-load AND background hot-swap paths).
        if !onnx_runtime_ort_compatible() {
            return Err(anyhow!(
                "ONNX Runtime dylib missing or incompatible with the pinned ort (needs GetVersionString 1.{}.x) — \
                 install a current onnxruntime or point ORT_DYLIB_PATH at one; continuing without this engine",
                ort::MINOR_VERSION
            ));
        }
        // Fallback: apply thread cap from env vars if not already configured at startup
        apply_onnx_thread_cap(None);

        // Unknown model names fail HERE, before TextInitOptions/try_new —
        // fastembed auto-downloads on try_new, así que este es el último punto
        // donde un nombre mal escrito se rechaza sin bajar antes 1,2 GB del
        // modelo equivocado.
        let model = resolve_model(model_name)?;
        let dimension = resolve_dimension(model_name);
        let model_label = model_display_name(model_name);

        // D-166 (a): puerta de descarga ANTES de cualquier llamada a fastembed
        // (y del `with_cache_dir` de abajo, que es la carpeta que se comprueba).
        // Va detrás del probe de ONNX a propósito: en una máquina sin dylib
        // —el perfil portable y el job «Boot smoke — no ONNX» de CI— el log
        // sigue diciendo lo que falta de verdad (la dylib), y aquí se añade el
        // motivo de pesos sin bajar nada. Ambos caminos son `Err` antes de
        // tocar `ort`, así que la guarda anti-panic no se relaja.
        let eps = build_execution_providers(device);
        // Oleada 2: modelo fijado int8 = solo ficheros locales verificados
        // por hash; jamás descarga en runtime, diga lo que diga
        // allow_hf_download (la descarga es del instalador).
        if let Some(pinned) = pinned_model_for(model_name) {
            info!(
                "🧠 Loading {} engine (int8 local fijado, {}, dim:{}) device:{:?}",
                model_label, pinned.license, dimension, device
            );
            let embedder = PinnedEmbedder::load(pinned)?;
            let model_type = resolve_model_type(model_name);
            info!("🧠 {} engine ready (ONNX int8 local)", model_type.to_uppercase());
            return Ok(Self {
                model: Mutex::new(DenseModel::Pinned(Box::new(embedder))),
                model_type,
                dimension,
                cache: Mutex::new(LruCache::new(NonZeroUsize::new(512).unwrap())),
                batcher: Mutex::new(None),
                routing_batcher: Mutex::new(None),
                budget: InferenceBudget::global(),
                // La identidad de pesos ES el hash fijado y verificado.
                fingerprint: Some(format!("pinned:{}:{}", pinned.id, pinned.onnx_sha256)),
            });
        }

        let hf_cache = fastembed_hf_cache_dir();
        let minfo = TextEmbedding::get_model_info(&model)?;
        hf_download_gate(
            &hf_cache,
            &minfo.model_code,
            &minfo.model_file,
            &minfo.additional_files,
            nexus_allow_hf_download(),
        )
        .map_err(anyhow::Error::msg)?;

        info!("🧠 Loading {} engine (FastEmbed v5) dim:{} device:{:?}", model_label, dimension, device);

        // D-166 (b): cache absoluta compartida; sin esto es `.fastembed_cache`
        // relativo al cwd y cada arranque paga su propia copia.
        let options = TextInitOptions::new(model)
            .with_cache_dir(hf_cache)
            .with_show_download_progress(true)
            .with_execution_providers(eps);

        let text_model = TextEmbedding::try_new(options)
            .map_err(|e| anyhow!("FastEmbed init failed: {e:?}"))?;

        let model_type = resolve_model_type(model_name);
        info!("🧠 {} engine ready (ONNX)", model_type.to_uppercase());

        // Fingerprint UNA vez (TL 2026-10-05): modelo+revisión+dims+norm+ficheros
        // de identidad. Best-effort: si el cache de fastembed no se localiza,
        // fingerprint=None (desconocido honesto) y el engine sigue funcionando.
        let fingerprint = compute_engine_fingerprint(&model_type, dimension);
        match &fingerprint {
            Some(fp) => info!("🧠 {} fingerprint {}", model_type.to_uppercase(), fp),
            None => warn!(
                "🧠 {} fingerprint unavailable (fastembed cache not found) — embeddings saved without hash, marked unknown-pre-hash at next boot",
                model_type.to_uppercase()
            ),
        }

        Ok(Self {
            model: Mutex::new(DenseModel::FastEmbed(Box::new(text_model))),
            model_type,
            dimension,
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(512).unwrap())),
            batcher: Mutex::new(None),
            routing_batcher: Mutex::new(None),
            fingerprint,
            budget: InferenceBudget::global(),
        })
    }

    /// No-op **histórico**, sin ningún llamante en el repo (verificado 2026-11-09:
    /// cero ocurrencias fuera de su propia definición). Existía porque fastembed
    /// auto-descargaba el modelo; esa afirmación ya no describe lo que hace el
    /// motor: con `[nexus] allow_hf_download = false` (default) la decisión se toma
    /// en [`hf_download_gate`], que rechaza el motor si los pesos no están en
    /// disco. Se mantiene solo por compatibilidad de API; no lo uses como
    /// comprobación de que un modelo esté listo — no comprueba nada.
    pub fn ensure_provisioned(_model_dir: &str) -> Result<()> {
        Ok(())
    }

    /// Resolve model path from config string.
    /// Returns None if `embedding_model` is "none" or empty (BM25-only mode).
    pub fn model_path_from_config(embedding_model: &str) -> Option<String> {
        if embedding_model.is_empty() || embedding_model == "none" {
            return None;
        }
        Some(format!("models/{embedding_model}"))
    }

    /// Get the output vector dimension for this engine.
    pub fn dimension(&self) -> u32 {
        self.dimension
    }

    /// Embed a text string into a vector.
    /// Uses an LRU cache (512 slots) to avoid repeated ONNX inference on identical inputs.
    /// Cache hit: <5ms. Cache miss: 2-8s (CPU) / 200-500ms (GPU).
    /// Contenido guardado (pasaje). Para consultas usa `embed_query`: en la
    /// familia e5 el prefijo cambia el vector y mezclarlos hunde el recall
    /// cruzado (medido, ver `apply_embedding_prefix`).
    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_role(EmbeddingRole::Passage, text)
    }

    /// Consulta de búsqueda (rol query de e5; identidad en otros modelos).
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_role(EmbeddingRole::Query, text)
    }

    /// Passages are stored, so they wait their turn; queries are bounded.
    fn embed_role(&self, role: EmbeddingRole, text: &str) -> Result<Vec<f32>> {
        self.embed_role_waiting(role, text, matches!(role, EmbeddingRole::Passage))
    }

    /// Passage prefix with the bounded wait, for a caller that is waiting and
    /// does not store the vector.
    pub fn embed_bounded(&self, text: &str) -> Result<Vec<f32>> {
        // [c-carga EXTRA] bounded: waits at most max_queue_wait then rejects,
        // never blocks forever. The HTTP handler (api_v1) relies on this so an
        // embed cannot hang a request; `stored_text_is_never_rejected` expects
        // rejection under saturation. `true` made it wait forever (hang).
        self.embed_role_waiting(EmbeddingRole::Passage, text, false)
    }

    /// A query from a background job: nobody is waiting, so it is not rejected.
    pub fn embed_query_patient(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_role_waiting(EmbeddingRole::Query, text, true)
    }

    fn embed_role_waiting(&self, role: EmbeddingRole, text: &str, patient: bool) -> Result<Vec<f32>> {
        let text = &apply_embedding_prefix(&self.model_type, role, text);
        let cache_key = text.trim().to_lowercase();
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cache.get(&cache_key) {
                return Ok(cached.clone());
            }
        }
        let mut batch = self.embed_batch_raw(&[text], patient)?;
        let embedding = batch.pop().context("No embedding returned")?;
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, embedding.clone());
        }
        Ok(embedding)
    }

    /// Engine-level coalescing entry point (embed-batching contract, T582):
    /// ALL dense-embed call sites use this instead of `embed()` so concurrent
    /// callers share ONNX batches. Flag-gated (`[silva] embed_batching_enabled`,
    /// default off): when disabled this is a thin wrapper over `embed()`.
    /// Queue: bounded (`sync_channel`, see `EmbedBatcher`) — a full queue
    /// blocks the sender (backpressure) until the collector drains; explicit
    /// overflow rejection stays in `InferenceBudget` (`Err(Saturated)` when
    /// `[inference.budget] max_queue_wait_secs > 0`).
    pub fn embed_batch_coalesced(self: &Arc<Self>, text: &str) -> Result<Vec<f32>> {
        self.embed_coalesced_role(EmbeddingRole::Passage, text)
    }

    /// Coalescido para consultas (recall): prefijo query de e5.
    pub fn embed_query_coalesced(self: &Arc<Self>, text: &str) -> Result<Vec<f32>> {
        self.embed_coalesced_role(EmbeddingRole::Query, text)
    }

    fn query_limit(&self, role: EmbeddingRole) -> Option<std::time::Duration> {
        match role {
            EmbeddingRole::Query => self.budget.max_wait(),
            EmbeddingRole::Passage => None,
        }
    }

    fn embed_coalesced_role(self: &Arc<Self>, role: EmbeddingRole, text: &str) -> Result<Vec<f32>> {
        if !Self::batching_enabled() {
            return self.embed_role(role, text);
        }
        // El prefijo viaja con el texto: el batcher mezcla roles sin
        // contaminarlos porque embed_batch_raw no vuelve a prefijar.
        let prefixed = apply_embedding_prefix(&self.model_type, role, text);
        self.shared_batcher()?.embed_one_within(prefixed, self.query_limit(role))
    }

    /// Async-safe coalesced batch entry (reindexer contract, 2026-09-27):
    /// when `embed_batching_enabled` is on, routes ALL texts through the
    /// shared EmbedBatcher window so background re-indexing coalesces with
    /// concurrent recall traffic (one ONNX batch instead of serialized
    /// mutex contention — the contamination measured in the A/B baseline).
    /// When the flag is off it delegates to `embed_batch_async` (blocking
    /// pool), preserving exact current behavior. Never runs ONNX on an
    /// async worker.
    pub async fn embed_batch_coalesced_async(
        self: &Arc<Self>,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>> {
        if !Self::batching_enabled() {
            return self.embed_batch_async(texts).await;
        }
        let batcher = self.shared_batcher()?;
        let model_type = self.model_type.clone();
        let texts: Vec<String> = texts
            .iter()
            .map(|t| apply_embedding_prefix(&model_type, EmbeddingRole::Passage, t))
            .collect();
        tokio::task::block_in_place(move || batcher.embed_many(texts))
    }

    /// Is the coalescing flag on? Reads the cached runtime config; defaults
    /// to off on any load failure (fail-safe: no behavioral change).
    fn batching_enabled() -> bool {
        crate::config::TylluanConfig::load_cached()
            .ok()
            .map(|cfg| cfg.try_read().ok().map(|g| g.silva.embed_batching_enabled).unwrap_or(false))
            .unwrap_or(false)
    }

    /// ADR-017 F1: entry point de la clase ROUTING. Gated por
    /// `[silva] embed_batching_routing_enabled` (independiente del master de
    /// recall): cuando está off degrada a `embed()` — comportamiento exacto
    /// de producción actual. Cuando está on, coalesce los embeds cortos de
    /// routing en su PROPIA ventana (75ms, lote 32; valor inicial a calibrar
    /// empíricamente según ADR-017 §3/F1). Invariante del ADR: ningún rechazo
    /// deja datos a medias — si la cola falla, cae a embed directo con warn,
    /// nunca devuelve error hacia arriba.
    ///
    /// LRU primero (gate de F1, 2026-10-04): el warm-start puebla esta cache
    /// y el batcher no la consulta — saltarla convertía cada intent repetido
    /// en un miss ONNX de ~5s (do C=1 121ms→1117ms en el primer gate). Un hit
    /// devuelve sin tocar el batcher; un resultado del batcher se guarda en
    /// la LRU para el siguiente intent idéntico.
    pub fn embed_batch_coalesced_routing(self: &Arc<Self>, text: &str) -> Result<Vec<f32>> {
        self.embed_routing_role(EmbeddingRole::Passage, text)
    }

    /// Routing para la intención/consulta del operador (prefijo query e5).
    pub fn embed_query_coalesced_routing(self: &Arc<Self>, text: &str) -> Result<Vec<f32>> {
        self.embed_routing_role(EmbeddingRole::Query, text)
    }

    fn embed_routing_role(self: &Arc<Self>, role: EmbeddingRole, text: &str) -> Result<Vec<f32>> {
        if !Self::routing_batching_enabled() {
            return self.embed_role(role, text);
        }
        let prefixed = apply_embedding_prefix(&self.model_type, role, text);
        let text = prefixed.as_str();
        let cache_key = text.trim().to_lowercase();
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cache.get(&cache_key) {
                return Ok(cached.clone());
            }
        }
        match self.routing_shared_batcher().and_then(|b| b.embed_one_within(text.to_string(), self.query_limit(role))) {
            Ok(v) => {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.put(cache_key, v.clone());
                Ok(v)
            }
            Err(e) => {
                warn!("routing batcher fallback: {e} (embed directo, sin pérdida)");
                self.embed_role(role, text)
            }
        }
    }

    /// Flag de la clase ROUTING (ADR-017 F1). Fail-safe off.
    fn routing_batching_enabled() -> bool {
        crate::config::TylluanConfig::load_cached()
            .ok()
            .map(|cfg| cfg.try_read().ok().map(|g| g.silva.embed_batching_routing_enabled).unwrap_or(false))
            .unwrap_or(false)
    }

    /// Get-or-spawn del batcher ROUTING (ventana 75ms, lote 32 — punto de
    /// calibración de F1; el segundo valor se medirá en el gate).
    fn routing_shared_batcher(self: &Arc<Self>) -> Result<Arc<EmbedBatcher>> {
        {
            let guard = self.routing_batcher.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(b) = guard.as_ref() {
                return Ok(Arc::clone(b));
            }
        }
        let engine = Arc::clone(self);
        let (batcher, handle) = EmbedBatcher::spawn(engine, 32, 75)?;
        let _ = handle;
        let arc = Arc::new(batcher);
        if let Ok(mut guard) = self.routing_batcher.lock()
            && guard.is_none()
        {
            *guard = Some(Arc::clone(&arc));
        }
        Ok(arc)
    }

    /// Get-or-spawn the shared coalescing batcher (lazy; only called when
    /// the flag is on). Losing the spawn race just means the caller uses its
    /// own local batcher for this one call; the winner is stored for the
    /// next callers.
    fn shared_batcher(self: &Arc<Self>) -> Result<Arc<EmbedBatcher>> {
        {
            let guard = self.batcher.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(b) = guard.as_ref() {
                return Ok(Arc::clone(b));
            }
        }
        let engine = Arc::clone(self);
        let (batcher, handle) = EmbedBatcher::spawn(engine, 16, 5)?;
        let _ = handle;
        let arc = Arc::new(batcher);
        if let Ok(mut guard) = self.batcher.lock()
            && guard.is_none()
        {
            *guard = Some(Arc::clone(&arc));
        }
        Ok(arc)
    }

    /// Embed multiple texts in one ONNX batch call.
    /// FastEmbed natively batches — this avoids N sequential inference calls.
    /// Each returned vector is L2-normalized for cosine similarity.
    ///
    /// Tarea Raíz 1 (2026-09-28): this is THE chokepoint every dense path
    /// converges on (`embed()` L1-miss, `embed_batch_async`, the coalescing
    /// batcher thread), so the interactive inference budget is acquired here,
    /// AFTER the L1 cache (a cache hit must not consume budget) and BEFORE
    /// the raw model mutex. With the default config this is an unbounded wait
    /// (legacy behavior preserved, zero rejections); with
    /// `[inference.budget] max_queue_wait_secs > 0` saturation returns an
    /// explicit fast error instead of an unobservable mutex pile-up.
    /// Lote de contenido guardado (rol pasaje).
    pub fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let prefixed: Vec<String> = texts
            .iter()
            .map(|t| apply_embedding_prefix(&self.model_type, EmbeddingRole::Passage, t))
            .collect();
        let refs: Vec<&str> = prefixed.iter().map(|s| s.as_str()).collect();
        self.embed_batch_raw(&refs, true)
    }

    /// Lote de consultas (rol query).
    pub fn embed_batch_query(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let prefixed: Vec<String> = texts
            .iter()
            .map(|t| apply_embedding_prefix(&self.model_type, EmbeddingRole::Query, t))
            .collect();
        let refs: Vec<&str> = prefixed.iter().map(|s| s.as_str()).collect();
        self.embed_batch_raw(&refs, false)
    }

    /// Chokepoint sin prefijo: el texto ya lleva el rol aplicado (o el
    /// modelo no usa prefijos). Solo lo llaman las entradas por rol y el
    /// batcher, que transporta textos ya prefijados.
    fn embed_batch_raw(&self, texts: &[&str], patient: bool) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let _budget = if patient { self.budget.acquire_patient() } else { self.budget.acquire_sync()? };
        self.embed_admitted(texts)
    }

    /// The inference itself; the caller already holds the budget permit.
    fn embed_admitted(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let mut embeddings = model.embed(texts)?;
        // Enforce the 1:1 input/output invariant fastembed does not check
        // (its output length comes from the ONNX tensor rows): a short or
        // long batch returned Ok would silently misalign every caller that
        // pairs texts with vectors — including the batcher's split below.
        if embeddings.len() != texts.len() {
            return Err(anyhow!(
                "Batch inference returned {} embeddings for {} texts — refusing to misalign callers",
                embeddings.len(),
                texts.len()
            ));
        }

        for vector in &mut embeddings {
            let norm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
            if norm > 1e-6 {
                for val in vector.iter_mut() {
                    *val /= norm;
                }
            }
        }

        Ok(embeddings)
    }

    /// Async-safe wrapper: runs the synchronous ONNX inference on the tokio
    /// blocking pool instead of the async worker.
    ///
    /// WHY THIS EXISTS (2026-09-01, live incident): `embed_batch` is a
    /// synchronous, CPU-bound ONNX call (2-8s per batch) that also holds the
    /// engine's std Mutex for the whole inference. Called directly from an
    /// async task, it blocks that tokio worker AND makes every other embed
    /// caller (recall, routing, cascade) queue on the mutex inside async
    /// context, burning one worker each — the Agnostic Reindexer could starve
    /// the runtime until new HTTP requests (even DB-free /health) never got a
    /// worker: TCP established, no response. The blocking pool has its own
    /// threads, so neither the ONNX latency nor the mutex wait consumes async
    /// workers. Every background/inference call site must use this (or
    /// spawn_blocking) — never call `embed_batch` directly from async.
    pub async fn embed_batch_async(
        self: &Arc<Self>,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let this = Arc::clone(self);
        // Admission happens here, before a blocking thread is taken. Stored
        // text: it waits its turn and is never rejected.
        Arc::clone(&self.budget)
            .run_patient(move || {
                let prefixed: Vec<String> = texts
                    .iter()
                    .map(|t| apply_embedding_prefix(&this.model_type, EmbeddingRole::Passage, t))
                    .collect();
                let refs: Vec<&str> = prefixed.iter().map(|s| s.as_str()).collect();
                this.embed_admitted(&refs)
            })
            .await?
    }

    /// Single-text async wrapper — same rationale as `embed_batch_async`.
    pub async fn embed_async(self: &Arc<Self>, text: String) -> Result<Vec<f32>> {
        let mut out = self.embed_batch_async(vec![text]).await?;
        out.pop().context("No embedding returned")
    }

    /// Get a unique ID for the current embedding engine
    pub fn engine_id(&self) -> String {
        format!("{}-v2-onnx", self.model_type)
    }

    /// SHA-256 fingerprint del engine exacto que produjo un vector: modelo +
    /// revisión HF + dims + política de normalización + hashes del grafo ONNX
    /// y del tokenizer + tamaño de los pesos externos (esquema v1, TL
    /// 2026-10-05). `None` = identidad no verificable en disco — esas filas
    /// se marcan `unknown-pre-hash` en el boot, nunca se inventa procedencia.
    pub fn engine_hash(&self) -> Option<String> {
        self.fingerprint.clone()
    }
}

/// Learned-sparse vector: vocabulary dimension indices + learned lexical weights
/// (BGE-M3 sparse head). Stored and compared as-is; scoring is a dot product over
/// shared indices.
#[derive(Debug, Clone, PartialEq)]
pub struct SparseVec {
    pub indices: Vec<u32>,
    pub values: Vec<f32>,
}

impl SparseVec {
    /// Serialize as [u32 LE indices][f32 LE values] — BLOB-friendly pair.
    pub fn to_bytes(&self) -> (Vec<u8>, Vec<u8>) {
        let idx: Vec<u8> = self.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        let val: Vec<u8> = self.values.iter().flat_map(|v| v.to_le_bytes()).collect();
        (idx, val)
    }

    pub fn from_bytes(indices_blob: &[u8], values_blob: &[u8]) -> Result<Self> {
        if !indices_blob.len().is_multiple_of(4) || !values_blob.len().is_multiple_of(4) {
            return Err(anyhow!("sparse blob length not multiple of 4"));
        }
        let indices: Vec<u32> = indices_blob
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")))
            .collect();
        let values: Vec<f32> = values_blob
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().expect("4 bytes")))
            .collect();
        if indices.len() != values.len() {
            return Err(anyhow!(
                "sparse indices/values length mismatch: {} vs {}",
                indices.len(),
                values.len()
            ));
        }
        Ok(Self { indices, values })
    }

    /// Dot product over shared dimension indices (SPLADE-style lexical matching).
    pub fn dot(&self, other: &SparseVec) -> f32 {
        sparse_dot(&self.indices, &self.values, &other.indices, &other.values)
    }
}

/// Pure dot product over parallel index/value vectors. O(n·m); nnz per vector is
/// small (hundreds), fine for linear candidate scans at Tylluan's scale.
pub fn sparse_dot(a_idx: &[u32], a_val: &[f32], b_idx: &[u32], b_val: &[f32]) -> f32 {
    if a_idx.len() > b_idx.len() {
        return sparse_dot(b_idx, b_val, a_idx, a_val);
    }
    use std::collections::HashMap;
    let b_map: HashMap<u32, f32> = b_idx.iter().copied().zip(b_val.iter().copied()).collect();
    a_idx.iter()
        .zip(a_val.iter())
        .filter_map(|(i, av)| b_map.get(i).map(|bv| av * bv))
        .sum()
}

/// Engine for fastembed `SparseTextEmbedding::BGEM3` (BGE-M3 sparse/lexical head).
///
/// Separate ONNX model from the dense engine (~1GB RAM when loaded). Validated by
/// the T289 spike (tests/sparse_signature_spike.rs, commit dbbf910): overlap
/// near-dup=0.58 vs unrelated=0.16 → GO as a retrieval fusion signal.
pub struct SparseEngine {
    model: Mutex<SparseModelKind>,
    cache: Mutex<LruCache<String, SparseVec>>,
    budget: Arc<InferenceBudget>,
}

enum SparseModelKind {
    FastEmbed(Box<SparseTextEmbedding>),
    #[cfg(test)]
    Fake,
}

impl SparseModelKind {
    fn embed(&mut self, texts: Vec<&str>) -> Result<Vec<SparseVec>> {
        match self {
            SparseModelKind::FastEmbed(m) => Ok(m
                .embed(texts, None)
                .map_err(|e| anyhow!("Sparse inference failed: {e:?}"))?
                .into_iter()
                .map(|emb| SparseVec {
                    // usize → u32: vocabulary dims fit comfortably; clamp defensively.
                    indices: emb.indices.into_iter().map(|i| u32::try_from(i).unwrap_or(u32::MAX)).collect(),
                    values: emb.values,
                })
                .collect()),
            #[cfg(test)]
            SparseModelKind::Fake => Ok(texts.iter().map(|_| SparseVec { indices: vec![1], values: vec![1.0] }).collect()),
        }
    }
}

#[cfg(test)]
impl SparseEngine {
    pub(crate) fn fake(budget: Arc<InferenceBudget>) -> Self {
        Self {
            model: Mutex::new(SparseModelKind::Fake),
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(64).unwrap())),
            budget,
        }
    }
}

impl SparseEngine {
    pub const MODEL_ID: &'static str = "bge-m3-sparse";

    pub fn try_new(device: &InferenceDevice) -> Result<Self> {
        // T1116/T1122: probe BEFORE fastembed. fastembed resolves the model
        // through hf_hub first (boot smoke phase B logged `hf_hub: Using
        // token file` and THEN panicked inside ort::api()'s version check
        // against the System32 1.17.1 dylib), so this entry runs BEFORE the
        // reranker gate and every load_with_device guard — with
        // panic="abort" that panic is a hard boot abort. Err is non-fatal at
        // the main.rs call site ("sparse source disabled").
        if !onnx_runtime_ort_compatible() {
            return Err(anyhow!(
                "SparseEngine disabled: ONNX Runtime dylib missing or incompatible with the pinned ort (probe before fastembed) -- dense+BM25+RRF keep working"
            ));
        }
        apply_onnx_thread_cap(None);
        // D-166 (a)+(b): misma puerta y misma cache absoluta que la ruta densa.
        // El sparse es BAAI/bge-m3: si no está en el disco compartido, se
        // deshabilita la fuente sparse; dense + BM25 + RRF siguen igual que hoy.
        let hf_cache = fastembed_hf_cache_dir();
        let minfo = SparseTextEmbedding::get_model_info(&SparseModel::BGEM3);
        hf_download_gate(
            &hf_cache,
            &minfo.model_code,
            &minfo.model_file,
            &minfo.additional_files,
            nexus_allow_hf_download(),
        )
        .map_err(|e| anyhow!("SparseEngine deshabilitado (D-166): {e} -- dense+BM25+RRF keep working"))?;
        let eps = build_execution_providers(device);
        let options = SparseInitOptions::new(SparseModel::BGEM3)
            .with_cache_dir(hf_cache)
            .with_execution_providers(eps);
        let model = SparseTextEmbedding::try_new(options)
            .map_err(|e| anyhow!("SparseEngine init failed: {e:?}"))?;
        info!("🧠 BGE-M3 sparse engine ready (ONNX)");
        Ok(Self {
            model: Mutex::new(SparseModelKind::FastEmbed(Box::new(model))),
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(512).unwrap())),
            budget: InferenceBudget::global(),
        })
    }

    /// Embed text into a learned-sparse vector (LRU-cached like the dense path).
    ///
    /// T925: on a cache MISS this acquires the same shared interactive
    /// inference budget as the dense/rerank paths, BEFORE the raw model
    /// mutex (budget → model order everywhere, no deadlock). A cache HIT
    /// returns before the acquire — it must not consume budget (same rule
    /// as `EmbeddingEngine::embed_batch`, Tarea Raíz 1).
    /// This is the query entry: the wait is bounded. Stored text goes through
    /// [`SparseEngine::embed_passage`].
    pub fn embed(&self, text: &str) -> Result<SparseVec> {
        self.embed_one(text, false)
    }

    /// Text being stored: waits its turn, never rejected.
    pub fn embed_passage(&self, text: &str) -> Result<SparseVec> {
        self.embed_one(text, true)
    }

    fn embed_one(&self, text: &str, patient: bool) -> Result<SparseVec> {
        let key = text.trim().to_lowercase();
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache.get(&key) {
                return Ok(hit.clone());
            }
        }
        let _budget = if patient { self.budget.acquire_patient() } else { self.budget.acquire_sync()? };
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let sv = model.embed(vec![text])?.pop().context("No sparse embedding returned")?;
        drop(model);
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.put(key, sv.clone());
        }
        Ok(sv)
    }

    /// Embed multiple texts in one sparse ONNX batch call.
    ///
    /// T925: acquires the same shared interactive inference budget as
    /// `EmbeddingEngine::embed_batch` and `RerankEngine::rerank` — after the
    /// empty-input short-circuit (nothing to infer) and before the raw model
    /// mutex. Bounded/rejection behavior identical to the dense path
    /// (stored text: it waits and is never rejected).
    pub fn embed_batch(&self, texts: &[&str]) -> Result<Vec<SparseVec>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        // Batches are backfill of stored text: patient.
        let _budget = self.budget.acquire_patient();
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        model.embed(texts.to_vec())
    }
}

/// Build execution provider list for fastembed based on configured device.
/// Falls back to CPU automatically if the requested EP is unavailable at runtime.
fn build_execution_providers(device: &InferenceDevice) -> Vec<ExecutionProviderDispatch> {
    match device {
        InferenceDevice::Cpu => {
            info!("🧠 Inference device: CPU (default)");
            vec![]
        }
        InferenceDevice::Directml => {
            #[cfg(target_os = "windows")]
            {
                use ort::execution_providers::DirectMLExecutionProvider;
                info!("🚀 Inference device: DirectML (GPU accelerated)");
                vec![DirectMLExecutionProvider::default().build()]
            }
            #[cfg(not(target_os = "windows"))]
            {
                warn!("⚠️  DirectML requested but not on Windows — falling back to CPU");
                vec![]
            }
        }
        InferenceDevice::Cuda => {
            #[cfg(feature = "cuda")]
            {
                use ort::execution_providers::CUDAExecutionProvider;
                info!("🚀 Inference device: CUDA (GPU accelerated)");
                vec![CUDAExecutionProvider::default().build()]
            }
            #[cfg(not(feature = "cuda"))]
            {
                warn!("⚠️  CUDA requested but feature not enabled — falling back to CPU");
                vec![]
            }
        }
        InferenceDevice::Coreml => {
            #[cfg(target_os = "macos")]
            {
                use ort::execution_providers::CoreMLExecutionProvider;
                info!("🍎 Inference device: CoreML (Apple GPU/Neural Engine)");
                vec![CoreMLExecutionProvider::default().build()]
            }
            #[cfg(not(target_os = "macos"))]
            {
                warn!("⚠️  CoreML requested but not on macOS — falling back to CPU");
                vec![]
            }
        }
    }
}

/// D-160 fase 2: hueco swappable del reranker.
///
/// Mismo patrón que el motor denso de `GuildMatcher`: marca de uso, liberación
/// por TTL y recarga con **single-flight** (`load_gate`). A diferencia del
/// `EmbeddingEngine` (que tiene hilos coalescentes y puede formar ciclo),
/// `RerankEngine` es sólo `Mutex<TextRerank>`: soltarlo libera la sesión ONNX
/// sin más.
///
/// Con `[silva] reranker_enabled = false` el loader no se instala, así que
/// `ensure_loaded` devuelve false y `release_if_idle` no hace nada: el
/// comportamiento es exactamente el de antes.
pub type RerankLoader = Arc<dyn Fn() -> anyhow::Result<RerankEngine> + Send + Sync>;

pub struct RerankerSlot {
    engine: std::sync::RwLock<Option<Arc<RerankEngine>>>,
    loader: std::sync::Mutex<Option<RerankLoader>>,
    load_gate: std::sync::Mutex<()>,
    last_use: std::sync::atomic::AtomicU64,
    /// D2: estado visible (activo/desactivado/fallback RRF con causa).
    estado: std::sync::Mutex<RerankerEstado>,
}

impl Default for RerankerSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl RerankerSlot {
    pub fn new() -> Self {
        Self {
            engine: std::sync::RwLock::new(None),
            loader: std::sync::Mutex::new(None),
            load_gate: std::sync::Mutex::new(()),
            last_use: std::sync::atomic::AtomicU64::new(0),
            estado: std::sync::Mutex::new(RerankerEstado::SinInicializar),
        }
    }

    /// D2: estado visible para /health y el log.
    pub fn estado(&self) -> RerankerEstado {
        // Si hay motor cargado manda eso, diga lo que diga el registro.
        if self.is_loaded() {
            return RerankerEstado::Activo;
        }
        self.estado
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn marcar_desactivado(&self) {
        *self.estado.lock().unwrap_or_else(|p| p.into_inner()) = RerankerEstado::Desactivado;
    }

    /// D2: registra el fallback a RRF con su causa y lo grita en lenguaje
    /// llano (antes: un warn generico identico para config, dylib y pesos).
    pub fn marcar_fallback(&self, causa: RerankerCausa, detalle: String) {
        let encontrada = if causa == RerankerCausa::OnnxAusenteOIncompatible {
            onnx_version_encontrada()
        } else {
            None
        };
        tracing::warn!(
            "⚠️ [D2] {} Detalle: {detalle}",
            causa.diagnostico(encontrada.as_deref())
        );
        *self.estado.lock().unwrap_or_else(|p| p.into_inner()) =
            RerankerEstado::FallbackRrf { causa, detalle };
    }

    /// ¿Hay reranker cargado ahora mismo? (observación, no marca uso)
    pub fn is_loaded(&self) -> bool {
        self.engine
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Devuelve el reranker marcando uso. `None` = no hay (o el TTL lo soltó).
    pub fn get(&self) -> Option<Arc<RerankEngine>> {
        let guard = self.engine.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            self.last_use.store(now_secs(), std::sync::atomic::Ordering::Relaxed);
        }
        guard.clone()
    }

    pub fn install(&self, engine: Arc<RerankEngine>) {
        *self.engine.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(engine);
        self.last_use.store(now_secs(), std::sync::atomic::Ordering::Relaxed);
        *self.estado.lock().unwrap_or_else(|p| p.into_inner()) = RerankerEstado::Activo;
    }

    pub fn set_loader(&self, loader: RerankLoader) {
        *self.loader.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(loader);
    }

    /// Suelta el reranker si lleva `ttl_secs` sin usarse. `0` = nunca.
    pub fn release_if_idle(&self, ttl_secs: u64) -> bool {
        if ttl_secs == 0 {
            return false;
        }
        let last = self.last_use.load(std::sync::atomic::Ordering::Relaxed);
        if !idle_expired(last, now_secs(), ttl_secs) {
            return false;
        }
        let mut guard = self.engine.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            return false;
        }
        *guard = None;
        drop(guard);
        *self.estado.lock().unwrap_or_else(|p| p.into_inner()) = RerankerEstado::Liberado;
        tracing::info!(
            idle_secs = now_secs().saturating_sub(last),
            ttl_secs,
            "D-160 f2: reranker liberado por inactividad (se recargará en la próxima consulta)"
        );
        true
    }

    /// Carga con single-flight: si otro hilo ya cargó mientras esperábamos, no
    /// se carga un segundo.
    pub fn ensure_loaded(&self) -> bool {
        if self.is_loaded() {
            return true;
        }
        let _gate = self.load_gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.is_loaded() {
            return true;
        }
        let loader = self
            .loader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(loader) = loader else {
            return false;
        };
        tracing::info!("D-160 f2: recargando reranker (arranque en frío)");
        let started = std::time::Instant::now();
        match loader() {
            Ok(engine) => {
                self.install(Arc::new(engine));
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "D-160 f2: reranker recargado"
                );
                true
            }
            Err(err) => {
                // D2: la recarga fallida tambien deja causa visible en health.
                let detalle = format!("{err:#}");
                self.marcar_fallback(clasificar_fallo_reranker(&detalle), detalle);
                false
            }
        }
    }
}

/// Qué reranker quiere el operador (`[silva] reranker_model`). En llano:
/// `auto` (default) usa mmarco int8 local si está provisionado y si no el
/// Jina ya cacheado; `mmarco` exige el local fijado; `jina` el histórico;
/// `none` apaga el reranker aunque `reranker_enabled` esté en true.
/// Ningún valor descarga nada con `allow_hf_download=false`, y mmarco no
/// descarga nunca en runtime (solo instalador, hash fijado).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankerChoice {
    Auto,
    Mmarco,
    Jina,
    None,
}

pub fn parse_reranker_choice(value: &str) -> RerankerChoice {
    match value.trim().to_lowercase().as_str() {
        "mmarco" | "mmarco-mminilmv2-int8" => RerankerChoice::Mmarco,
        "jina" | "jina-turbo" => RerankerChoice::Jina,
        "none" | "off" | "ninguno" => RerankerChoice::None,
        // "auto" y cualquier valor desconocido: auto (nunca encerrar al
        // operador por una errata; el log dice qué se cargó).
        _ => RerankerChoice::Auto,
    }
}

fn reranker_choice_from_config() -> RerankerChoice {
    crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|cfg| cfg.try_read().ok().map(|g| parse_reranker_choice(&g.silva.reranker_model)))
        .unwrap_or(RerankerChoice::Auto)
}

/// Cross-encoder reranker. Takes (query, document) pairs and scores relevance directly.
/// More accurate than bi-encoder similarity — use on top-N RRF candidates
/// (ventana top-50 por defecto, `RERANK_WINDOW`; bajo demanda: se carga al
/// primer recall y se libera por TTL si el operador lo configura).
enum RerankModel {
    FastEmbed(Box<TextRerank>),
    /// mmarco por ort directo sobre fichero: fastembed copiaba pesos y
    /// tokenizer a RAM (RSS medido 558 MB); la vía directa mapea el fichero.
    Pinned(Box<PinnedReranker>),
}

struct PinnedReranker {
    session: ort::session::Session,
    tokenizer: tokenizers::Tokenizer,
    need_token_type_ids: bool,
}

impl PinnedReranker {
    fn load(model: &PinnedLocalModel) -> Result<Self> {
        if !onnx_runtime_ort_compatible() {
            return Err(anyhow!("ONNX Runtime ausente o incompatible: reranker fuera, RRF puro"));
        }
        let dir = verify_pinned_files(model)?;
        let mut tokenizer = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| anyhow!("tokenizer de {} ilegible: {e}", model.id))?;
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: 512,
                ..Default::default()
            }))
            .map_err(|e| anyhow!("truncado de {}: {e}", model.id))?;
        let session = ort::session::Session::builder()
            .and_then(|mut b| {
                b = b.with_intra_threads(2)?;
                b = b.with_optimization_level(
                    ort::session::builder::GraphOptimizationLevel::Level1,
                )?;
                b.commit_from_file(dir.join("model_int8.onnx"))
            })
            .map_err(|e| anyhow!("sesión ONNX de {}: {e}", model.id))?;
        let need_token_type_ids = session
            .inputs
            .iter()
            .any(|input| input.name == "token_type_ids");
        Ok(Self { session, tokenizer, need_token_type_ids })
    }

    fn scores(&mut self, query: &str, documents: &[&str]) -> Result<Vec<f32>> {
        let pairs: Vec<(&str, &str)> = documents.iter().map(|d| (query, *d)).collect();
        let encodings = self
            .tokenizer
            .encode_batch(pairs, true)
            .map_err(|e| anyhow!("tokenización reranker: {e}"))?;
        let max_len = encodings.iter().map(|e| e.get_ids().len()).max().unwrap_or(0);
        let n = documents.len();
        let mut ids = vec![0i64; n * max_len];
        let mut mask = vec![0i64; n * max_len];
        let mut types = vec![0i64; n * max_len];
        for (i, enc) in encodings.iter().enumerate() {
            for (j, id) in enc.get_ids().iter().enumerate() {
                ids[i * max_len + j] = *id as i64;
                mask[i * max_len + j] = 1;
                types[i * max_len + j] = enc.get_type_ids()[j] as i64;
            }
        }
        let ids_t = ort::value::Tensor::from_array(([n, max_len], ids))?;
        let mask_t = ort::value::Tensor::from_array(([n, max_len], mask))?;
        let outputs = if self.need_token_type_ids {
            let types_t = ort::value::Tensor::from_array(([n, max_len], types))?;
            self.session.run(ort::inputs![
                "input_ids" => ids_t, "attention_mask" => mask_t, "token_type_ids" => types_t
            ])?
        } else {
            self.session.run(ort::inputs![
                "input_ids" => ids_t, "attention_mask" => mask_t
            ])?
        };
        let (_shape, data) = outputs[0].try_extract_tensor::<f32>()?;
        if data.len() != n {
            return Err(anyhow!("reranker: salida inesperada ({} para {n} pares)", data.len()));
        }
        Ok(data.to_vec())
    }
}

pub struct RerankEngine {
    model: Mutex<RerankModel>,
    /// Qué modelo es en realidad (para log/health y para que el operador
    /// vea el efecto de su interruptor).
    pub model_id: &'static str,
}

impl RerankEngine {
    pub fn load() -> Result<Self> {
        Self::load_with_device(&InferenceDevice::Cpu)
    }

    /// M25-A: the cross-encoder is the real latency bottleneck of recall
    /// (40-50 pairs/query) — it needs the GPU even more than the bi-encoder.
    pub fn load_with_device(device: &InferenceDevice) -> Result<Self> {
        // Defense in depth behind main.rs's boot gate (which already checks
        // onnx_runtime_ort_compatible before reaching here): under release
        // panic="abort" the catch_unwind wrapper around this call is a no-op,
        // so this Err is the only fallback that holds on ANY profile.
        if !onnx_runtime_ort_compatible() {
            return Err(anyhow!(
                "ONNX Runtime dylib missing or incompatible with the pinned ort (needs GetVersionString 1.{}.x) — \
                 reranker unavailable, falling back to pure RRF",
                ort::MINOR_VERSION
            ));
        }
        apply_onnx_thread_cap(None);
        let eps = build_execution_providers(device);
        let choice = reranker_choice_from_config();
        // Oleada 2: mmarco int8 local fijado (Apache-2.0, multilingüe con
        // español) frente al Jina histórico (solo inglés, licencia no
        // comercial según ECOSISTEMA-OSS). `auto` prefiere mmarco si el
        // operador lo provisionó; si no, no rompe a quien ya tiene Jina.
        let mmarco_provisioned = pinned_model_dir(&PINNED_MMARCO_RERANKER_INT8)
            .join("model_int8.onnx")
            .is_file();
        if choice == RerankerChoice::None {
            return Err(anyhow!(
                "RerankEngine apagado por el operador ([silva] reranker_model = \"none\") -- fallback a RRF puro"
            ));
        }
        if choice == RerankerChoice::Mmarco || (choice == RerankerChoice::Auto && mmarco_provisioned) {
            info!("🔀 Loading mmarco-mMiniLMv2 reranker (ONNX int8 local, Apache-2.0) — device: {:?}", device);
            let reranker = PinnedReranker::load(&PINNED_MMARCO_RERANKER_INT8)?;
            info!("🔀 mmarco reranker ready");
            return Ok(Self {
                model: Mutex::new(RerankModel::Pinned(Box::new(reranker))),
                model_id: PINNED_MMARCO_RERANKER_INT8.id,
            });
        }
        // R22-1: Jina Turbo replaces BGERerankerBase (~278M→~37M params)
        // D-166 (a)+(b): el reranker era la otra mitad del hueco — en la
        // reproduccion del 2026-11-09 se descargó SOLO (146,23 MB
        // `models--jinaai--jina-reranker-v1-turbo-en`) con allow_hf_download
        // en false. Sin pesos locales: reranker fuera, RRF puro.
        let hf_cache = fastembed_hf_cache_dir();
        let minfo = TextRerank::get_model_info(&RerankerModel::JINARerankerV1TurboEn);
        hf_download_gate(
            &hf_cache,
            &minfo.model_code,
            &minfo.model_file,
            &minfo.additional_files,
            nexus_allow_hf_download(),
        )
        .map_err(|e| anyhow!("RerankEngine deshabilitado (D-166): {e} -- fallback a RRF puro"))?;
        info!("🔀 Loading Jina Turbo reranker (ONNX) — device: {:?}", device);
        let options = RerankInitOptions::new(RerankerModel::JINARerankerV1TurboEn)
            .with_cache_dir(hf_cache)
            .with_execution_providers(eps);
        let model = TextRerank::try_new(options)
            .map_err(|e| anyhow!("Reranker init failed: {e:?}"))?;
        info!("🔀 Jina Turbo reranker ready");
        Ok(Self { model: Mutex::new(RerankModel::FastEmbed(Box::new(model))), model_id: "jina-reranker-v1-turbo-en" })
    }

    /// Rerank documents against query. Returns indices sorted by relevance descending.
    ///
    /// Tarea Raíz 1 (2026-09-28): acquires the same shared interactive
    /// inference budget as the dense path before the raw model mutex (one
    /// local machine serves one interactive inference at a time; each caller
    /// acquires once, sequentially — no deadlock). Bounded/rejection behavior
    /// identical to `embed_batch`.
    pub fn rerank(&self, query: &str, documents: &[&str]) -> Result<Vec<(usize, f32)>> {
        self.rerank_waiting(query, documents, false)
    }

    /// For background jobs: waits its turn instead of being rejected.
    pub fn rerank_patient(&self, query: &str, documents: &[&str]) -> Result<Vec<(usize, f32)>> {
        self.rerank_waiting(query, documents, true)
    }

    fn rerank_waiting(&self, query: &str, documents: &[&str], patient: bool) -> Result<Vec<(usize, f32)>> {
        if documents.is_empty() { return Ok(vec![]); }
        let budget = InferenceBudget::global();
        let _budget = if patient { budget.acquire_patient() } else { budget.acquire_sync()? };
        let mut model = self.model.lock().map_err(|_| anyhow!("reranker mutex poisoned"))?;
        let mut indexed: Vec<(usize, f32)> = match &mut *model {
            RerankModel::FastEmbed(m) => m
                .rerank(query, documents, false, None)
                .map_err(|e| anyhow!("Rerank failed: {e:?}"))?
                .iter()
                .map(|r| (r.index, r.score))
                .collect(),
            RerankModel::Pinned(m) => m
                .scores(query, documents)?
                .into_iter()
                .enumerate()
                .collect(),
        };
        indexed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        Ok(indexed)
    }
}

#[cfg(test)]
mod tests {

    /// Writes a complete snapshot of `repo` the way hf-hub lays it out.
    fn k01_put_model(cache: &std::path::Path, repo: &str, files: &[String]) {
        let hub = cache.join(format!("models--{}", repo.replace('/', "--")));
        let snapshot = hub.join("snapshots").join("abc123");
        for file in files {
            let path = snapshot.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir_all(hub.join("refs")).unwrap();
        std::fs::write(hub.join("refs").join("main"), "abc123").unwrap();
    }

    // Repositories written out by hand on purpose: this is the independent
    // statement of what each configured name must find on disk.
    const K01_MODELS: [(&str, &str); 6] = [
        ("mxbai-embed-large", "mixedbread-ai/mxbai-embed-large-v1"),
        ("bge-small", "Xenova/bge-small-en-v1.5"),
        ("bge-m3", "BAAI/bge-m3"),
        ("nomic-embed-text", "nomic-ai/nomic-embed-text-v1.5"),
        ("snowflake-arctic-embed-l", "snowflake/snowflake-arctic-embed-l"),
        ("multilingual-e5-large", "Qdrant/multilingual-e5-large-onnx"),
    ];

    #[test]
    fn k01_each_model_is_cached_with_only_its_own_repository() {
        for (name, repo) in K01_MODELS {
            let cache = tempfile::tempdir().unwrap();
            assert!(!super::dense_model_cached_in(cache.path(), name), "{name}: empty cache");
            let model = super::resolve_model(name).unwrap();
            let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
            assert_eq!(info.model_code, repo, "{name}");
            let files = super::fastembed_required_files(&info.model_file, &info.additional_files);
            k01_put_model(cache.path(), repo, &files);
            assert!(super::dense_model_cached_in(cache.path(), name), "{name}: only {repo}");
        }
    }

    #[test]
    fn k01_another_models_files_do_not_count() {
        let cache = tempfile::tempdir().unwrap();
        let model = super::resolve_model("bge-m3").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        let files = super::fastembed_required_files(&info.model_file, &info.additional_files);
        k01_put_model(cache.path(), &info.model_code, &files);
        for name in ["mxbai-embed-large", "bge-small", "minilm", "not-a-model"] {
            assert!(!super::dense_model_cached_in(cache.path(), name), "{name} must not use BGE-M3");
        }
    }

    #[test]
    fn k01_half_downloaded_model_is_not_cached() {
        let cache = tempfile::tempdir().unwrap();
        let model = super::resolve_model("bge-m3").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        std::fs::create_dir_all(cache.path().join("models--BAAI--bge-m3")).unwrap();
        assert!(!super::dense_model_cached_in(cache.path(), "bge-m3"), "empty directory");
        k01_put_model(cache.path(), &info.model_code, std::slice::from_ref(&info.model_file));
        assert!(!super::dense_model_cached_in(cache.path(), "bge-m3"), "graph without tokenizer");
    }

    #[test]
    fn k02_fingerprint_repo_matches_the_loader() {
        for name in ["mxbai-embed-large", "mxbai-q", "bge-small", "bge-m3", "minilm",
                     "nomic-embed-text", "snowflake-arctic-embed-l", "multilingual-e5-large"] {
            let model = super::resolve_model(name).unwrap();
            let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
            let repo = super::hf_repo_for(&super::resolve_model_type(name));
            assert_eq!(repo.as_deref(), Some(info.model_code.as_str()), "{name}");
        }
    }

    // K02, verificación independiente del perfil `clinic`: la config escribe
    // `embedding_model = "bge-small"` (384d) y `main.rs` comprueba la caché
    // con ese nombre y carga con la ruta `models/bge-small`. Lo que se
    // comprueba tiene que ser el mismo repositorio que se carga
    // (Xenova/bge-small-en-v1.5), no BAAI/bge-m3: con una carpeta que solo
    // contiene Xenova y `allow_hf_download=false` la puerta previa a
    // `try_new` (el paso anterior a «engine ready») debe dejar pasar, y con
    // solo BAAI debe negarse. El «engine ready» real exige los pesos ONNX
    // de verdad y una dylib de ONNX Runtime, que este test no finge.
    #[test]
    fn k02_clinic_bge_small_gate_accepts_only_xenova() {
        // La misma derivación que `load_with_device("models/bge-small")`.
        let model = super::resolve_model("models/bge-small").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        assert_eq!(info.model_code, "Xenova/bge-small-en-v1.5");
        assert_eq!(super::resolve_dimension("bge-small"), 384);
        assert_eq!(super::resolve_model_type("bge-small"), "bge-small");
        let files = super::fastembed_required_files(&info.model_file, &info.additional_files);

        // Solo Xenova en disco, sin red (allow_hf_download=false): pasa.
        let cache = tempfile::tempdir().unwrap();
        assert!(!super::dense_model_cached_in(cache.path(), "bge-small"), "empty cache");
        k01_put_model(cache.path(), "Xenova/bge-small-en-v1.5", &files);
        assert!(
            super::dense_model_cached_in(cache.path(), "bge-small"),
            "clinic must find its Xenova snapshot"
        );
        super::hf_download_gate(
            cache.path(),
            &info.model_code,
            &info.model_file,
            &info.additional_files,
            false,
        )
        .expect("gate must accept a complete Xenova-only cache offline");

        // Control legítimo: solo BAAI/bge-m3 NO sirve para clinic, y el
        // error nombra el repositorio que falta (Xenova), no el presente.
        let cache = tempfile::tempdir().unwrap();
        let m3 = super::resolve_model("bge-m3").unwrap();
        let m3_info = fastembed::TextEmbedding::get_model_info(&m3).unwrap();
        assert_eq!(m3_info.model_code, "BAAI/bge-m3");
        let m3_files =
            super::fastembed_required_files(&m3_info.model_file, &m3_info.additional_files);
        k01_put_model(cache.path(), "BAAI/bge-m3", &m3_files);
        assert!(
            !super::dense_model_cached_in(cache.path(), "bge-small"),
            "BAAI files must not count as clinic's model"
        );
        let err = super::hf_download_gate(
            cache.path(),
            &info.model_code,
            &info.model_file,
            &info.additional_files,
            false,
        )
        .expect_err("gate must refuse clinic when only BAAI is on disk");
        assert!(err.contains("Xenova/bge-small-en-v1.5"), "error: {err}");
        // Esa misma carpeta sí es válida para su propio modelo (bge-m3).
        assert!(super::dense_model_cached_in(cache.path(), "bge-m3"));
        super::hf_download_gate(
            cache.path(),
            &m3_info.model_code,
            &m3_info.model_file,
            &m3_info.additional_files,
            false,
        )
        .expect("gate must accept BAAI for bge-m3 itself");
    }
    use super::*;

    #[test]
    fn oleada2_modelos_pequenos_resuelven_sin_caer_en_el_grande() {
        // e5-small NO debe caer en e5-large (substring "e5") ni paraphrase
        // en all-MiniLM-L6 (substring "minilm"): era el riesgo real.
        assert_eq!(resolve_dimension("multilingual-e5-small-int8"), 384);
        assert_eq!(resolve_model_type("multilingual-e5-small-int8"), "multilingual-e5-small-int8");
        assert_eq!(
            pinned_model_for("multilingual-e5-small-int8").map(|m| m.license),
            Some("MIT")
        );
        assert_eq!(resolve_dimension("paraphrase-multilingual-minilm-int8"), 384);
        assert_eq!(
            resolve_model_type("paraphrase-multilingual-minilm-int8"),
            "paraphrase-multilingual-minilm-int8"
        );
        assert_eq!(
            pinned_model_for("paraphrase-multilingual-minilm-int8").map(|m| m.license),
            Some("Apache-2.0")
        );
        // Los de siempre no cambian.
        assert_eq!(resolve_dimension("mxbai-embed-large"), 1024);
        assert_eq!(resolve_model_type("multilingual-e5-large"), "multilingual-e5-large");
        assert!(pinned_model_for("mxbai-embed-large").is_none());
        assert!(resolve_model("modelo-inventado").is_err());
    }

    #[test]
    fn oleada2_prefijos_e5_por_rol_idempotentes() {
        assert_eq!(
            apply_embedding_prefix("multilingual-e5-small-int8", EmbeddingRole::Query, "Marta color"),
            "query: Marta color"
        );
        assert_eq!(
            apply_embedding_prefix("multilingual-e5-small-int8", EmbeddingRole::Passage, "Marta es verde"),
            "passage: Marta es verde"
        );
        // Idempotente y sin tocar otros modelos (cero cambio para mxbai/bge).
        assert_eq!(
            apply_embedding_prefix("multilingual-e5-small-int8", EmbeddingRole::Query, "passage: ya"),
            "passage: ya"
        );
        assert_eq!(
            apply_embedding_prefix("mxbai-embed-large", EmbeddingRole::Query, "Marta color"),
            "Marta color"
        );
    }

    #[test]
    fn oleada2_reranker_interruptor_del_operador() {
        assert_eq!(parse_reranker_choice("auto"), RerankerChoice::Auto);
        assert_eq!(parse_reranker_choice("mmarco"), RerankerChoice::Mmarco);
        assert_eq!(parse_reranker_choice("jina"), RerankerChoice::Jina);
        assert_eq!(parse_reranker_choice("none"), RerankerChoice::None);
        // Errata del operador: auto, nunca encerrar ni apagar en silencio.
        assert_eq!(parse_reranker_choice("basura"), RerankerChoice::Auto);
    }

    #[test]
    fn oleada2_pinned_sin_provisionar_falla_en_llano_sin_descargar() {
        // TYLLUAN_MODELS_DIR puede apuntar a cualquier sitio en el runner;
        // lo que se prueba es el contrato: o carga verificado o error que
        // nombra el instalador. Nunca Ok con hash distinto.
        match verify_pinned_files(&PINNED_E5_SMALL_INT8) {
            Ok(dir) => assert_eq!(
                sha256_file(&dir.join("model_int8.onnx")).as_deref(),
                Some(PINNED_E5_SMALL_INT8.onnx_sha256)
            ),
            Err(e) => assert!(e.to_string().contains("provision_pinned_models"), "{e}"),
        }
    }

    #[test]
    fn test_model_path() {
        let path = EmbeddingEngine::model_path_from_config("bge-m3");
        assert!(path.is_some());
        let none_path = EmbeddingEngine::model_path_from_config("none");
        assert!(none_path.is_none());
    }

    #[test]
    fn test_resolve_model() {
        assert_eq!(resolve_model("mxbai-embed-large").unwrap(), EmbeddingModel::MxbaiEmbedLargeV1);
        assert_eq!(resolve_model("mxbai-embed-large-v1").unwrap(), EmbeddingModel::MxbaiEmbedLargeV1);
        assert_eq!(resolve_model("mxbai-q").unwrap(), EmbeddingModel::MxbaiEmbedLargeV1Q);
        assert_eq!(resolve_model("mxbai-quantized").unwrap(), EmbeddingModel::MxbaiEmbedLargeV1Q);
        assert_eq!(resolve_model("bge-m3").unwrap(), EmbeddingModel::BGEM3);
        assert_eq!(resolve_model("bge").unwrap(), EmbeddingModel::BGEM3);
        assert_eq!(resolve_model("nomic").unwrap(), EmbeddingModel::NomicEmbedTextV15);
        assert_eq!(resolve_model("minilm").unwrap(), EmbeddingModel::AllMiniLML6V2);
        assert_eq!(resolve_model("bge-small").unwrap(), EmbeddingModel::BGESmallENV15);
        assert_eq!(resolve_model("snowflake-arctic-embed-l").unwrap(), EmbeddingModel::SnowflakeArcticEmbedL);
        assert_eq!(resolve_model("arctic").unwrap(), EmbeddingModel::SnowflakeArcticEmbedL);
        assert_eq!(resolve_model("multilingual-e5-large").unwrap(), EmbeddingModel::MultilingualE5Large);
        assert_eq!(resolve_model("e5-large").unwrap(), EmbeddingModel::MultilingualE5Large);
        // The path form the loader actually passes (matcher: "models/<cfg>").
        assert_eq!(resolve_model("models/bge-m3").unwrap(), EmbeddingModel::BGEM3);
        assert_eq!(resolve_model("models/mxbai-embed-large").unwrap(), EmbeddingModel::MxbaiEmbedLargeV1);
        // ROADMAP_O3:61: unknown names are an explicit error, never a
        // silent substitution of the BGE-M3 baseline (a typo used to
        // trigger a ~1.2GB download of the wrong model without warning).
        for typo in ["unknown-custom", "bert-base-uncased", "glove", ""] {
            let err = resolve_model(typo).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("BGE-M3"), "error must name the substituted baseline: {msg}");
            assert!(msg.contains("Valid values"), "error must list valid values: {msg}");
        }
        let msg = resolve_model("unknown-custom").unwrap_err().to_string();
        assert!(msg.contains("unknown-custom"), "error must echo the offending value: {msg}");
    }

    #[test]
    fn locate_onnx_graph_supports_both_fastembed_layouts() {
        use std::fs;
        // Unique temp dir per run — no global cwd mutation (parallel-test safe).
        let base = std::env::temp_dir().join(format!(
            "tylluan-graph-layout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // Layout A: onnx/ subdir (bge-m3, arctic-embed-l).
        let a = base.join("a").join("snap");
        fs::create_dir_all(a.join("onnx")).unwrap();
        fs::write(a.join("onnx").join("model.onnx"), b"graph-a").unwrap();
        assert_eq!(
            locate_onnx_graph(&a),
            Some(a.join("onnx").join("model.onnx"))
        );
        // Layout B: snapshot root (Qdrant e5-large-onnx).
        let b = base.join("b").join("snap");
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("model.onnx"), b"graph-b").unwrap();
        assert_eq!(locate_onnx_graph(&b), Some(b.join("model.onnx")));
        // No graph at all -> None (honest unknown).
        let c = base.join("c").join("snap");
        fs::create_dir_all(&c).unwrap();
        assert_eq!(locate_onnx_graph(&c), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_resolve_dimension() {
        assert_eq!(resolve_dimension("mxbai-embed-large"), 1024);
        assert_eq!(resolve_dimension("mxbai-embed-large-v1"), 1024);
        assert_eq!(resolve_dimension("mxbai-q"), 1024);
        assert_eq!(resolve_dimension("bge-m3"), 1024);
        assert_eq!(resolve_dimension("bge-small"), 384);
        assert_eq!(resolve_dimension("minilm"), 384);
        assert_eq!(resolve_dimension("nomic-embed-text"), 768);
        assert_eq!(resolve_dimension("none"), 0);
        assert_eq!(resolve_dimension(""), 0);
    }

    #[test]
    fn test_model_display_name_and_type() {
        assert_eq!(model_display_name("mxbai-embed-large"), "Mxbai-Embed-Large-v1");
        assert_eq!(model_display_name("mxbai-q"), "Mxbai-Embed-Large-v1-Quantized");
        assert_eq!(model_display_name("bge-m3"), "BGE-M3");
        assert_eq!(resolve_model_type("mxbai-embed-large"), "mxbai-embed-large");
        assert_eq!(resolve_model_type("mxbai-q"), "mxbai-embed-large-q");
        assert_eq!(resolve_model_type("bge-m3"), "bge-m3");
        assert_eq!(resolve_model_type("arctic"), "snowflake-arctic-embed-l");
        assert_eq!(resolve_model_type("e5-large"), "multilingual-e5-large");
    }

    // WHY #[ignore] (hallazgo #11, arqueologia git): el ignore original viene
    // del commit inicial (6de098d, v0.1.0) — EmbeddingEngine::load usa fastembed,
    // que AUTO-DESCARGA el modelo al cache local en el primer run (bge-m3 = 1.2GB),
    // y la inferencia CPU tarda ~50s. No es que esten rotos: ambos PASAN
    // (verificado 2026-10-08, 2/2 ok en 50.69s con el cache del kernel ya
    // provisionado). Ejecutar manualmente: cargo test -p tylluan-kernel --lib
    // test_real_inference -- --ignored --test-threads=1
    /// T4868 (estrechado por el TL): solo la AUSENCIA de modelo justifica saltar un test de
    /// inferencia real. Cualquier otro error de carga (pesos presentes pero cargador roto,
    /// ONNX corrupto...) tiene que FALLAR, no saltar: si no, un modelo roto se leeria como "SKIP".
    fn modelo_ausente(e: &dyn std::fmt::Display) -> bool {
        e.to_string().contains("allow_hf_download=false")
    }

    #[test]
    fn t4868_el_skip_solo_cubre_la_ausencia_de_modelo() {
        let ausente = "allow_hf_download=false y BAAI/bge-m3 no esta completo en /cache";
        assert!(modelo_ausente(&ausente), "la puerta HF cerrada es ausencia de modelo");
        let roto = "ONNX corrupto: unexpected EOF reading model.onnx";
        assert!(!modelo_ausente(&roto), "un modelo roto NO es ausencia: tiene que fallar");
    }

    #[test]
    #[ignore = "real ONNX inference: fastembed auto-downloads 1.2GB (bge-m3) on first run and takes ~50s CPU — run with `-- --ignored` (see comment above)"]
    fn test_real_inference_bge_m3() {
        // T4868: en CI el job semanal corre `--lib -- --ignored` con
        // `allow_hf_download=false` y sin pesos provisionados, asi que `load` falla al
        // instante y ESTE test tumbaba el job entero. Igual que T4740 en A2A: requisito
        // explicito y salto explicito en vez de fallar por el entorno. El test sigue
        // midiendo lo mismo cuando el modelo esta en disco.
        let engine = match EmbeddingEngine::load("bge-m3") {
            Ok(e) => e,
            Err(e) => {
                if !modelo_ausente(&e) {
                    panic!("Failed to load engine (no es ausencia de modelo, no se salta): {e}");
                }
                eprintln!(
                    "SKIP test_real_inference_bge_m3: bge-m3 no esta provisionado ({e}). \
                     Este test necesita el modelo en el cache de fastembed; con \
                     allow_hf_download=false no se descarga. Para ejecutarlo: deja los pesos \
                     en models/ (o pon allow_hf_download=true) y corre \
                     `cargo test -p tylluan-kernel --lib test_real_inference -- --ignored --test-threads=1`"
                );
                return;
            }
        };
        let vector = engine.embed("Hello, TylluanNexus sovereignty").expect("Inference failed");
        assert_eq!(vector.len(), 1024, "BGE-M3 should produce 1024-dim vectors");
    }

    // Mismo motivo que test_real_inference_bge_m3 (hallazgo #11): auto-descarga
    // + latencia CPU real, no rotura. Pasan verificados con -- --ignored.
    #[test]
    #[ignore = "real ONNX inference: model auto-download + ~50s CPU — run with `-- --ignored` (see test_real_inference_bge_m3 comment)"]
    fn test_real_inference_minilm() {
        // Mismo gate que test_real_inference_bge_m3 (T4868): sin pesos provisionados y con
        // allow_hf_download=false, `load` falla al instante; se salta con aviso explicito en
        // vez de tumbar el job semanal por el entorno.
        let engine = match EmbeddingEngine::load("minilm") {
            Ok(e) => e,
            Err(e) => {
                if !modelo_ausente(&e) {
                    panic!("Failed to load engine (no es ausencia de modelo, no se salta): {e}");
                }
                eprintln!(
                    "SKIP test_real_inference_minilm: minilm no esta provisionado ({e}). \
                     Para ejecutarlo: deja los pesos en models/ (o allow_hf_download=true) y \
                     corre `cargo test -p tylluan-kernel --lib test_real_inference -- --ignored --test-threads=1`"
                );
                return;
            }
        };
        let vector = engine.embed("Hello from portable mode").expect("Inference failed");
        assert_eq!(vector.len(), 384, "MiniLM should produce 384-dim vectors");
        assert_eq!(engine.dimension(), 384);
    }

    // Regression (2026-09-27): the EmbedBatcher collector used to send every
    // caller the FULL merged batch and `embed_one` popped the last vector —
    // the wrong embedding for every caller except the final one whenever the
    // 5ms window merged >1 request (multi-caller misalignment).
    #[test]
    fn split_batch_results_returns_each_caller_its_own_slice() {
        let merged = vec![
            vec![1.0, 0.0],
            vec![2.0, 0.0],
            vec![3.0, 0.0],
            vec![4.0, 0.0],
        ];
        let sizes = [1usize, 2, 1];
        let split = split_batch_results(&sizes, merged.clone()).unwrap();
        assert_eq!(split.len(), 3);
        assert_eq!(split[0], vec![vec![1.0, 0.0]]);
        assert_eq!(split[1], vec![vec![2.0, 0.0], vec![3.0, 0.0]]);
        assert_eq!(split[2], vec![vec![4.0, 0.0]]);
        let remerged: Vec<Vec<f32>> = split.into_iter().flatten().collect();
        assert_eq!(remerged, merged, "slices must re-assemble the merged batch in order");
    }

    #[test]
    fn split_batch_results_single_caller_gets_everything() {
        let merged = vec![vec![1.0], vec![2.0]];
        let split = split_batch_results(&[2], merged).unwrap();
        assert_eq!(split, vec![vec![vec![1.0], vec![2.0]]]);
    }

    // ROADMAP_O3:60 regression: the unchecked slice index used to panic when
    // the model returned fewer/more vectors than requested — under
    // `panic = "abort"` that killed the whole kernel, not just the request.
    /// Stored text waits past the limit that rejects a query, on every entry.
    #[test]
    fn stored_text_is_never_rejected() {
        use crate::memory::inference_budget::{InferenceBudget, InferenceBudgetConfig};
        use std::sync::Arc;
        use std::time::Duration;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let budget = Arc::new(InferenceBudget::new(InferenceBudgetConfig { permits: 1, max_queue_wait_secs: 1 }));
        let engine = Arc::new(super::EmbeddingEngine::fake(budget.clone()));
        let sparse = Arc::new(super::SparseEngine::fake(budget.clone()));
        let (batcher, _thread) = super::EmbedBatcher::spawn(engine.clone(), 4, 1).unwrap();
        let batcher = Arc::new(batcher);
        let held = budget.acquire_sync().unwrap();

        let rejected = |e: anyhow::Error| e.to_string().contains("inference budget saturated");
        assert!(rejected(engine.embed_query("a question").unwrap_err()));
        assert!(rejected(engine.embed_bounded("returned, not stored").unwrap_err()));
        assert!(rejected(sparse.embed("a question").unwrap_err()));
        assert!(rejected(batcher.embed_one_within("q".into(), Some(Duration::from_millis(100))).unwrap_err()));

        type Job = Box<dyn FnOnce() -> anyhow::Result<()> + Send>;
        let (e1, e2, e3, s1, s2, b1) =
            (engine.clone(), engine.clone(), engine.clone(), sparse.clone(), sparse.clone(), batcher.clone());
        let handle = rt.handle().clone();
        let jobs: Vec<Job> = vec![
            Box::new(move || e1.embed("one").map(drop)),
            Box::new(move || e2.embed_batch(&["two"]).map(drop)),
            Box::new(move || handle.block_on(e3.embed_batch_async(vec!["three".into()])).map(drop)),
            Box::new(move || s1.embed_passage("four").map(drop)),
            Box::new(move || s2.embed_batch(&["five"]).map(drop)),
            Box::new(move || b1.embed_one("six".into()).map(drop)),
        ];
        let running: Vec<_> = jobs.into_iter().map(std::thread::spawn).collect();
        std::thread::sleep(Duration::from_millis(1600));
        assert!(running.iter().all(|t| !t.is_finished()), "stored text gave up");
        drop(held);
        for t in running {
            t.join().unwrap().unwrap();
        }
    }

    #[test]
    fn split_batch_results_rejects_wrong_model_output_size() {
        let short = vec![vec![1.0], vec![2.0]];
        let err = split_batch_results(&[1, 1, 1], short).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("2 embeddings for 3 requested"), "must report both counts: {msg}");

        let long = vec![vec![1.0], vec![2.0], vec![3.0]];
        let err = split_batch_results(&[1, 1], long).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("3 embeddings for 2 requested"), "must report both counts: {msg}");

        // Empty sizes + empty merged stays a valid no-op.
        assert!(split_batch_results(&[], Vec::new()).is_ok());
    }

    // CONTRACT-01 invariant: BGE-M3 is ALWAYS 1024 dimensions
    #[test]
    fn contract_01_bge_m3_1024_dimensions() {
        assert_eq!(resolve_dimension("bge-m3"), 1024);
        assert_eq!(resolve_dimension("BGE-M3"), 1024);
        assert_eq!(resolve_dimension("bge"), 1024);
        assert_eq!(resolve_dimension("BGE"), 1024);
        assert_eq!(resolve_dimension("mxbai-embed-large"), 1024);
        assert_eq!(resolve_dimension("MXBAI-EMBED-LARGE"), 1024);
        assert_eq!(resolve_dimension(""), 0);
        assert_eq!(resolve_dimension("none"), 0);
    }

    // ---- SparseVec serialization + scoring (no model needed) ----

    #[test]
    fn sparse_vec_roundtrip() {
        let sv = SparseVec { indices: vec![1, 42, 100_000], values: vec![0.5, 2.25, -1.0] };
        let (ib, vb) = sv.to_bytes();
        assert_eq!(ib.len(), 12);
        assert_eq!(vb.len(), 12);
        let back = SparseVec::from_bytes(&ib, &vb).unwrap();
        assert_eq!(sv, back);
    }

    #[test]
    fn sparse_vec_roundtrip_rejects_corrupt() {
        assert!(SparseVec::from_bytes(&[1, 2, 3], &[0; 8]).is_err(), "idx not %4");
        assert!(SparseVec::from_bytes(&[0; 8], &[1, 2, 3]).is_err(), "val not %4");
        assert!(SparseVec::from_bytes(&[0; 8], &[0; 4]).is_err(), "length mismatch");
    }

    #[test]
    fn sparse_dot_shared_indices_only() {
        let a = SparseVec { indices: vec![1, 2, 3], values: vec![1.0, 2.0, 4.0] };
        let b = SparseVec { indices: vec![2, 3, 9], values: vec![0.5, 0.5, 10.0] };
        assert!((a.dot(&b) - 3.0).abs() < 1e-6);
        assert!((a.dot(&b) - b.dot(&a)).abs() < 1e-6, "commutative");
        let disjoint = SparseVec { indices: vec![7, 8], values: vec![1.0, 1.0] };
        assert_eq!(a.dot(&disjoint), 0.0);
        let empty = SparseVec { indices: vec![], values: vec![] };
        assert_eq!(a.dot(&empty), 0.0);
    }

    /// Anti-drift (2026-09-28): embedding writes must never hardcode a model
    /// name. `save_embedding`/`INSERT INTO node_embeddings` must record the
    /// id of the engine that produced the vector — hardcoded "bge-m3"/"nomic"
    /// recreated permanently-stale rows under every other engine, feeding
    /// the Agnostic Reindexer's never-converging stale loop (98/196 nodes).
    #[test]
    fn no_hardcoded_model_names_in_embedding_writes() {
        let banned: &[&str] = &["\"bge-m3\"", "'bge-m3'", "\"nomic\"", "'nomic'"];
        let mut violations: Vec<String> = Vec::new();
        let mut stack: Vec<std::path::PathBuf> = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
                    && let Ok(src) = std::fs::read_to_string(&path) {
                        for (ln, line) in src.lines().enumerate() {
                            if (line.contains("save_embedding(") || line.contains("INSERT INTO node_embeddings"))
                                && banned.iter().any(|b| line.contains(b)) {
                                violations.push(format!("{}:{}", path.display(), ln + 1));
                            }
                        }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "hardcoded model names in embedding writes (use engine.engine_id()):\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn fingerprint_is_deterministic_and_sensitive() {
        let a = fingerprint_from_parts(&[("model_type", "bge-m3".into()), ("dims", "1024".into())]);
        let b = fingerprint_from_parts(&[("model_type", "bge-m3".into()), ("dims", "1024".into())]);
        assert_eq!(a, b, "same parts -> same fingerprint (stable across boots)");
        assert!(a.starts_with("sha256:"));
        let c = fingerprint_from_parts(&[("model_type", "bge-m3".into()), ("dims", "768".into())]);
        let d = fingerprint_from_parts(&[("model_type", "mxbai-embed-large".into()), ("dims", "1024".into())]);
        assert_ne!(a, c, "dims are part of the identity");
        assert_ne!(a, d, "model is part of the identity");
    }

    #[test]
    fn hf_repo_covers_every_resolvable_model_type() {
        for model_type in [
            "bge-m3",
            "bge-small",
            "mxbai-embed-large",
            "mxbai-embed-large-q",
            "nomic",
            "minilm",
        ] {
            assert!(hf_repo_for(model_type).is_some(), "{model_type} must map to its HF repo");
        }
        assert!(hf_repo_for("totally-unknown").is_none(), "unknown types never guess a repo");
    }

    /// Exercises the REAL fastembed cache discovery on machines that have it
    /// (dev box: yes). On CI runners without the model this silently skips:
    /// an honest None is a valid result there, nothing to verify.
    #[test]
    fn engine_fingerprint_matches_local_cache_when_present() {
        if let Some(fp) = compute_engine_fingerprint("bge-m3", 1024) {
            assert!(fp.starts_with("sha256:"), "v1 format: {fp}");
            assert_eq!(fp.len(), "sha256:".len() + 64, "full hex digest: {fp}");
            let again = compute_engine_fingerprint("bge-m3", 1024);
            assert_eq!(Some(fp), again, "deterministic across calls");
        }
    }

    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_resolve_onnx_thread_cap_precedence() {
        let _guard = ENV_MUTEX.lock().unwrap();

        // Ensure clean state
        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var("TYLLUAN_ORT_THREADS");
            std::env::remove_var("ORT_NUM_THREADS");
        }

        // 1. Neither env var nor config
        assert_eq!(resolve_onnx_thread_cap(None), None);

        // 2. Config only
        assert_eq!(resolve_onnx_thread_cap(Some(4)), Some(4));

        // 3. Config with 0 is clamped to 1
        assert_eq!(resolve_onnx_thread_cap(Some(0)), Some(1));

        // 4. ORT_NUM_THREADS overrides config
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("ORT_NUM_THREADS", "8");
        }
        assert_eq!(resolve_onnx_thread_cap(Some(4)), Some(8));
        assert_eq!(resolve_onnx_thread_cap(None), Some(8));

        // 5. TYLLUAN_ORT_THREADS overrides ORT_NUM_THREADS and config
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("TYLLUAN_ORT_THREADS", "2");
        }
        assert_eq!(resolve_onnx_thread_cap(Some(4)), Some(2));
        assert_eq!(resolve_onnx_thread_cap(None), Some(2));

        // 6. Zero in env var is clamped to 1
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("TYLLUAN_ORT_THREADS", "0");
        }
        assert_eq!(resolve_onnx_thread_cap(Some(4)), Some(1));

        // 7. Invalid string in env var falls through
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("TYLLUAN_ORT_THREADS", "not-a-number");
        }
        // Falls through to ORT_NUM_THREADS which is "8"
        assert_eq!(resolve_onnx_thread_cap(Some(4)), Some(8));

        // Clean up
        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var("TYLLUAN_ORT_THREADS");
            std::env::remove_var("ORT_NUM_THREADS");
        }
    }

    #[test]
    fn thread_cap_has_a_default_that_is_not_exported_to_children() {
        let _guard = ENV_MUTEX.lock().unwrap();
        const VARS: [&str; 4] =
            ["TYLLUAN_ORT_THREADS", "ORT_NUM_THREADS", "OMP_NUM_THREADS", "RAYON_NUM_THREADS"];
        let clear = || {
            for name in VARS {
                #[allow(unused_unsafe)]
                unsafe {
                    std::env::remove_var(name);
                }
            }
        };
        clear();
        assert_eq!(default_onnx_thread_cap(1), 1);
        assert_eq!(default_onnx_thread_cap(8), 2);
        assert_eq!(default_onnx_thread_cap(56), 4);
        assert!((1..=4).contains(&effective_onnx_thread_cap(None)), "no cap without config");
        assert_eq!(effective_onnx_thread_cap(Some(6)), 6);

        // Startup order: configured cap first, then the bare call before loading.
        apply_onnx_thread_cap(Some(7));
        apply_onnx_thread_cap(None);
        assert_eq!(std::env::var("ORT_NUM_THREADS").ok(), Some("7".to_string()));
        clear();

        // Nothing configured: the kernel is capped, its children are not told.
        ONNX_CAP_ALREADY_APPLIED.store(false, std::sync::atomic::Ordering::SeqCst);
        let applied = apply_onnx_thread_cap(None).expect("a cap");
        assert!((1..=4).contains(&applied), "{applied}");
        for name in VARS {
            assert_eq!(std::env::var(name).ok(), None, "{name}");
        }
        clear();
    }

    #[test]
    fn test_apply_onnx_thread_cap_sets_env_vars() {
        let _guard = ENV_MUTEX.lock().unwrap();

        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var("TYLLUAN_ORT_THREADS");
            std::env::remove_var("ORT_NUM_THREADS");
            std::env::remove_var("OMP_NUM_THREADS");
            std::env::remove_var("RAYON_NUM_THREADS");
        }

        let cap = apply_onnx_thread_cap(Some(3));
        assert_eq!(cap, Some(3));
        assert_eq!(std::env::var("ORT_NUM_THREADS").ok(), Some("3".to_string()));
        assert_eq!(std::env::var("OMP_NUM_THREADS").ok(), Some("3".to_string()));
        assert_eq!(std::env::var("RAYON_NUM_THREADS").ok(), Some("3".to_string()));

        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var("ORT_NUM_THREADS");
            std::env::remove_var("OMP_NUM_THREADS");
            std::env::remove_var("RAYON_NUM_THREADS");
        }
    }

    #[test]
    fn ort_version_compatible_mirrors_ort_minor_gate() {
        // Rejected cases: ort::api() would PANIC (hard abort under
        // panic="abort") on these — the probe must return false instead.
        assert!(!ort_version_compatible("1.5.2")); // the runner that broke the 2026-10-12 smoke
        assert!(!ort_version_compatible("1.8.1"));
        assert!(!ort_version_compatible("1")); // no minor component
        assert!(!ort_version_compatible("1.x.0")); // unparseable minor → 0, fail closed
        assert!(!ort_version_compatible("abc"));
        assert!(!ort_version_compatible(""));
        // One below and exactly the pinned requirement (derived, not hardcoded,
        // so a future ort-sys ORT_API_VERSION bump moves the boundary with us).
        assert!(!ort_version_compatible(&format!("1.{}.0", ort::MINOR_VERSION.saturating_sub(1))));
        assert!(ort_version_compatible(&format!("1.{}.0", ort::MINOR_VERSION)));
        // Newer minor: ort only WARNS (Ordering::Greater), never panics → compatible.
        assert!(ort_version_compatible(&format!("1.{}.0", ort::MINOR_VERSION + 1)));
        assert!(ort_version_compatible("1.99.9"));
    }

    /// D2: cada causa del fallback se clasifica y su diagnostico dice el
    /// arreglo en lenguaje llano (con versiones en la causa ONNX).
    #[test]
    fn d2_clasifica_causas_del_fallback_reranker() {
        assert_eq!(
            clasificar_fallo_reranker("ONNX Runtime dylib missing or incompatible with the pinned ort (needs GetVersionString 1.22.x)"),
            RerankerCausa::OnnxAusenteOIncompatible
        );
        assert_eq!(
            clasificar_fallo_reranker("RerankEngine deshabilitado (D-166): allow_hf_download=false y jinaai/jina-reranker no está completo"),
            RerankerCausa::ModeloAusente
        );
        assert_eq!(
            clasificar_fallo_reranker("Reranker init failed: session error"),
            RerankerCausa::CargaFallida
        );
        let diag = RerankerCausa::OnnxAusenteOIncompatible.diagnostico(Some("1.5.2"));
        assert!(diag.contains("1.5.2"), "version encontrada: {diag}");
        assert!(diag.contains(&ort_requerido()), "version necesaria: {diag}");
        assert!(diag.contains("install_onnxruntime.sh"), "arreglo: {diag}");
        assert!(diag.contains("RRF"), "consecuencia en lenguaje llano: {diag}");
        // El pin ort/ort-sys rc.10 exige ORT 1.22: el script instala 1.22.0.
        assert_eq!(ort::MINOR_VERSION, 22, "si sube el pin, actualiza install_onnxruntime.sh");
    }

    /// D2: solo el fallback degrada; desactivado por config y liberado por
    /// TTL no. El slot registra la causa y health_json la expone.
    #[test]
    fn d2_estado_del_slot_solo_degrada_en_fallback() {
        let slot = RerankerSlot::new();
        assert_eq!(slot.estado(), RerankerEstado::SinInicializar);
        assert!(!slot.estado().degradado());

        slot.marcar_desactivado();
        assert_eq!(slot.estado().codigo(), "desactivado");
        assert!(!slot.estado().degradado(), "apagarlo a proposito no es degradacion");

        slot.marcar_fallback(RerankerCausa::ModeloAusente, "sin pesos".to_string());
        assert_eq!(slot.estado().codigo(), "degradado_rrf");
        assert!(slot.estado().degradado());
        let json = slot.estado().health_json();
        assert_eq!(json["causa"], "modelo_ausente");
        assert!(json["diagnostico"].as_str().unwrap().contains("allow_hf_download"));
    }

    // ─── T-DSH-54: caché de huellas (sin modelos reales ni red) ───────────

    fn cache_test_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write test file");
        path
    }

    /// Fuerza una entrada con el sha256 que queramos para la MISMA
    /// (ruta, tamaño, mtime): si la caché se usa, ese valor debe salir.
    fn plant_cache_entry(
        cache_path: &std::path::Path,
        file: &std::path::Path,
        sha256: &str,
    ) -> (String, u64, u64) {
        let key = fingerprint_cache_key(file).expect("cache key");
        let mut cache = read_fingerprint_cache(cache_path);
        cache.entries.insert(
            key.0.clone(),
            FingerprintCacheEntry { size: key.1, mtime_ns: key.2, sha256: sha256.to_string() },
        );
        write_fingerprint_cache(cache_path, &cache);
        key
    }

    #[test]
    fn fingerprint_cache_status_reports_miss_then_hit() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_test_file(dir.path(), "model.onnx", b"pesos falsos del grafo");
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);

        let (first, hit) = sha256_file_cached_status(&file, Some(&cache_path)).unwrap();
        assert!(!hit, "la primera lectura es un miss (D-44 avisa del primer boot)");
        let (second, hit) = sha256_file_cached_status(&file, Some(&cache_path)).unwrap();
        assert!(hit, "la segunda lectura sale de la cache");
        assert_eq!(first, second, "la cache no cambia el sha256");
    }

    #[test]
    fn slow_fingerprint_log_threshold_covers_the_graph_not_the_tokenizer() {
        assert!(!needs_slow_fingerprint_log(17 * 1024 * 1024));
        assert!(needs_slow_fingerprint_log(1_340_000_000));
    }

    #[test]
    fn fingerprint_cache_hit_returns_stored_hash_without_rehashing() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_test_file(dir.path(), "model.onnx", b"pesos falsos del grafo");
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);

        // Primera llamada: hashea y escribe la entrada.
        let real = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        assert_eq!(real, sha256_file(&file).unwrap());
        assert!(read_fingerprint_cache(&cache_path).entries.len() == 1);

        // Saboteamos la entrada con el mismo (size, mtime) y otro sha: si
        // reutiliza la caché, devuelve el centinela sin re-hashear.
        let (key, _, _) = plant_cache_entry(&cache_path, &file, "sentinel-cache-hit");
        assert_eq!(sha256_file_cached(&file, Some(&cache_path)).unwrap(), "sentinel-cache-hit");
        assert!(read_fingerprint_cache(&cache_path).entries.contains_key(&key));
    }

    #[test]
    fn fingerprint_cache_invalidates_when_size_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_test_file(dir.path(), "model.onnx", b"corto");
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);
        let _ = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        plant_cache_entry(&cache_path, &file, "sentinel-size");

        // Cambia el contenido y el tamaño: la clave ya no coincide.
        std::fs::write(&file, b"contenido distinto y bastante mas largo").unwrap();
        let recomputed = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        assert_ne!(recomputed, "sentinel-size");
        assert_eq!(recomputed, sha256_file(&file).unwrap());
    }

    #[test]
    fn fingerprint_cache_invalidates_when_mtime_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_test_file(dir.path(), "model.onnx", b"mismo contenido");
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);
        let real = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        plant_cache_entry(&cache_path, &file, "sentinel-mtime");

        // Cambiar SOLO el mtime (mismo tamaño y contenido) debe invalidar.
        let handle = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
        handle
            .set_times(std::fs::FileTimes::new().set_modified(future))
            .expect("set mtime");
        drop(handle);

        let recomputed = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        assert_ne!(recomputed, "sentinel-mtime", "mtime distinto -> recalcula");
        assert_eq!(recomputed, real, "el sha256 real no cambia (solo el mtime)");
    }

    #[test]
    fn fingerprint_cache_corrupt_json_recomputes_and_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_test_file(dir.path(), "model.onnx", b"grafo");
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(&cache_path, b"{ esto no es json ").unwrap();

        let hash = sha256_file_cached(&file, Some(&cache_path)).unwrap();
        assert_eq!(hash, sha256_file(&file).unwrap());
        // El JSON corrupto se sustituye por uno válido con la entrada nueva.
        let key = fingerprint_cache_key(&file).unwrap();
        let reloaded = read_fingerprint_cache(&cache_path);
        assert_eq!(reloaded.version, FINGERPRINT_CACHE_VERSION);
        assert_eq!(reloaded.entries.get(&key.0).map(|e| e.sha256.clone()), Some(hash));
    }

    #[test]
    fn engine_fingerprint_is_identical_with_and_without_cache() {
        // Snapshot falso con el layout onnx/model.onnx (sin modelos reales).
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snapshots").join("rev-test");
        std::fs::create_dir_all(snapshot.join("onnx")).unwrap();
        std::fs::write(snapshot.join("onnx").join("model.onnx"), b"grafo falso").unwrap();
        std::fs::write(snapshot.join("tokenizer.json"), b"{\"tok\":1}").unwrap();
        let cache_path = dir.path().join("data").join(FINGERPRINT_CACHE_FILE);

        let without_cache = compute_engine_fingerprint_from_snapshot(
            &snapshot, "mxbai-embed-large", 1024, None,
        )
        .expect("huella sin cache");
        let with_cache_1 = compute_engine_fingerprint_from_snapshot(
            &snapshot, "mxbai-embed-large", 1024, Some(&cache_path),
        )
        .expect("huella con cache (1)");
        let with_cache_2 = compute_engine_fingerprint_from_snapshot(
            &snapshot, "mxbai-embed-large", 1024, Some(&cache_path),
        )
        .expect("huella con cache (2)");

        assert_eq!(without_cache, with_cache_1, "la caché no cambia la huella");
        assert_eq!(with_cache_1, with_cache_2, "segunda llamada = caché caliente");
        assert!(without_cache.starts_with("sha256:"), "formato de huella intacto");
        assert_eq!(without_cache.len(), "sha256:".len() + 64);
    }

    // ─── T-DSH-55: resultado de cargas de motor en paralelo ───────────────

    #[tokio::test]
    async fn engine_load_outcome_maps_failures_to_the_same_degradation_path() {
        // Éxito: el motor se propaga tal cual.
        let ok = tokio::task::spawn_blocking(|| Ok::<u32, anyhow::Error>(7));
        match await_engine_load(ok).await {
            EngineLoadOutcome::Loaded(v) => assert_eq!(v, 7),
            EngineLoadOutcome::Failed(e) => panic!("éxito inesperado: {e}"),
        }

        // Err de carga: Failed con el mensaje (main mantiene su warn/log/fallback).
        let err = tokio::task::spawn_blocking(|| Err::<u32, anyhow::Error>(anyhow::anyhow!("modelo no disponible")));
        match await_engine_load(err).await {
            EngineLoadOutcome::Failed(msg) => assert!(msg.contains("modelo no disponible")),
            EngineLoadOutcome::Loaded(_) => panic!("una carga fallida no debe pasar por éxito"),
        }

        // Panic de la tarea (JoinError): degradación, nunca propagación al arranque.
        let panicked = tokio::task::spawn_blocking(
            || -> Result<u32, anyhow::Error> { panic!("ort panic simulado") },
        );
        match await_engine_load(panicked).await {
            EngineLoadOutcome::Failed(msg) => assert!(msg.contains("abortada"), "mensaje: {msg}"),
            EngineLoadOutcome::Loaded(_) => panic!("un panic no debe propagarse como éxito"),
        }

        // El fallo de una sesión no contamina a las otras dos.
        let a = tokio::task::spawn_blocking(|| Ok::<u8, anyhow::Error>(1));
        let b = tokio::task::spawn_blocking(|| Err::<u8, anyhow::Error>(anyhow::anyhow!("sin sparse")));
        let c = tokio::task::spawn_blocking(|| Ok::<u8, anyhow::Error>(3));
        let (ra, rb, rc) = tokio::join!(await_engine_load(a), await_engine_load(b), await_engine_load(c));
        assert!(matches!(ra, EngineLoadOutcome::Loaded(1)));
        assert!(matches!(rb, EngineLoadOutcome::Failed(_)));
        assert!(matches!(rc, EngineLoadOutcome::Loaded(3)));
    }

    // ── D-166 (TL T3813, P1): el motor de embeddings no baja modelos de HF ───
    //
    // Asignado sobre el hallazgo de T3811: con `[nexus] allow_hf_download = false`
    // (default) los tres motores llamaban a `try_new` sin comprobar la bandera y
    // fastembed bajaba el peso dentro de esa llamada (~1,42 GB medidos en
    // `<cwd>/.fastembed_cache`; ver el bloque de comentario sobre
    // [`hf_download_gate`]). Están pensados para que una MUTACIÓN los tumbe:
    //   • quitar la llamada a `hf_download_gate`  → caen (2) y, en una máquina con
    //     dylib ONNX, también (1);
    //   • poner `allow = true` fijo en el call site → cae (2) y (6);
    //   • comprobar solo el `.onnx` (sin tokenizer) → cae (3);
    //   • que la puerta rechace siempre → cae (4);
    //   • quitar `with_cache_dir` (cache relativa al cwd) → cae (6).
    // Ninguno baja nada de la red: los snapshots son carpetas falsas diminutas.

    static SEQ_D166: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Directorio temporal aislado, propio de un test (no pisa nunca `models/` real).
    fn temp_d166(etiqueta: &str) -> std::path::PathBuf {
        let n = SEQ_D166.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "tylluan_d166_{}_{}_{}", etiqueta, std::process::id(), n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear el directorio temporal D-166");
        dir
    }

    /// Monta en `raiz` un snapshot con la estructura que lee fastembed:
    /// `<raiz>/models--<org>--<name>/snapshots/<rev>/<ficheros>`. Ficheros falsos
    /// de 21 bytes: estructura real, contenido irrelevante, coste de disco nulo.
    fn monta_snapshot_hf(raiz: &std::path::Path, hub_model: &str, rev: &str, ficheros: &[&str]) -> std::path::PathBuf {
        let hub_dir = raiz.join(format!("models--{}", hub_model.replace('/', "--")));
        let dir = hub_dir.join("snapshots").join(rev);
        std::fs::create_dir_all(&dir).expect("crear la carpeta de snapshot de prueba");
        for f in ficheros {
            if let Some(padre) = std::path::Path::new(f).parent()
                && !padre.as_os_str().is_empty()
            {
                std::fs::create_dir_all(dir.join(padre)).expect("crear subcarpetas del snapshot");
            }
            std::fs::write(dir.join(f), b"peso falso de prueba").expect("escribir el fichero de prueba");
        }
        // T3890: refs/main debe apuntar al rev para que hf-hub resuelva el
        // snapshot sin red (local_complete_snapshot ahora lo exige).
        let refs_dir = hub_dir.join("refs");
        std::fs::create_dir_all(&refs_dir).expect("crear refs de prueba");
        std::fs::write(refs_dir.join("main"), rev).expect("escribir refs/main de prueba");
        dir
    }

    /// (1) Call site real: sin pesos y sin permiso, el motor NO debe llegar a
    /// fastembed. Lo que se puede afirmar en cualquier máquina es que no se entra
    /// en fastembed («FastEmbed init failed»); con dylib ONNX además se afirma el
    /// motivo exacto (la puerta D-166), porque ahí el probe de ONNX pasa y el
    /// único `Err` posible antes de fastembed es el de la puerta.
    #[test]
    fn d166_sin_pesos_ni_permiso_el_motor_degrade_sin_llamar_a_fastembed() {
        let _guard = ENV_MUTEX.lock().unwrap();
        let modelos = temp_d166("motor_sin_pesos");
        let antes_modelos = std::env::var_os("TYLLUAN_MODELS_DIR");
        let antes_hf_home = std::env::var_os("HF_HOME");
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("TYLLUAN_MODELS_DIR", &modelos);
            std::env::remove_var("HF_HOME");
        }
        let resultado = EmbeddingEngine::load_with_device("mxbai-embed-large", &InferenceDevice::Cpu);
        #[allow(unused_unsafe)]
        unsafe {
            match antes_modelos {
                Some(v) => std::env::set_var("TYLLUAN_MODELS_DIR", v),
                None => std::env::remove_var("TYLLUAN_MODELS_DIR"),
            }
            match antes_hf_home {
                Some(v) => std::env::set_var("HF_HOME", v),
                None => std::env::remove_var("HF_HOME"),
            }
        }
        let mensaje = match resultado {
            Ok(_) => {
                let _ = std::fs::remove_dir_all(&modelos);
                panic!("D-166: el motor se cargó con models/ vacío y allow_hf_download=false — alguien está bajando el modelo de HuggingFace");
            }
            Err(e) => e.to_string(),
        };
        let _ = std::fs::remove_dir_all(&modelos);
        assert!(
            !mensaje.contains("FastEmbed init failed"),
            "D-166: se llegó a llamar a TextEmbedding::try_new sin pesos ni permiso. Mensaje real: {mensaje}"
        );
        if onnx_runtime_ort_compatible() {
            assert!(
                mensaje.contains("allow_hf_download=false"),
                "con dylib ONNX presente el rechazo debe venir de la puerta D-166. Mensaje real: {mensaje}"
            );
        }
    }

    /// (2) Puerta estructural, del estilo del gate `ort_entry_contract_tests` de
    /// `main.rs` (T1116/T1122): cada línea que entra en fastembed tiene que tener
    /// por delante la puerta de descarga y su lectura del flag real. No depende de
    /// ONNX ni de red, así que falla en CI igual que en la máquina de un
    /// desarrollador — que es justo donde el gate de conducta (1) es más débil.
    #[test]
    fn d166_cada_entrada_en_fastembed_va_por_detras_de_la_puerta_de_descarga() {
        let fuente = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/router/embeddings.rs"))
            .expect("leer la propia fuente de embeddings.rs");
        let lineas: Vec<&str> = fuente.lines().collect();
        // Marcadores construidos en RUNTIME de verdad: si este test los escribiera
        // como literales, la linea `let motores = [...]` no empieza por `//` ni por `"`,
        // asi que el gate estructural del BIN (`main.rs::ort_entry_contract_tests`)
        // la contaba como una entrada en ort sin sonda y se **auto-denunciaba**
        // (medido: `router\embeddings.rs:2658 enters ort via TextEmbedding::try_new`).
        // El comentario ya decia «runtime»; el codigo no lo hacia.
        let motores: Vec<String> = ["TextEmbedding", "SparseTextEmbedding", "TextRerank"]
            .iter()
            .map(|m| format!("{m}::try_new"))
            .collect();
        let sufijo = "(options)";
        let mut entradas = 0usize;
        for (i, linea) in lineas.iter().enumerate() {
            let l = linea.trim();
            if l.starts_with("//") || l.starts_with("///") {
                continue;
            }
            let entra_en_fastembed = motores.iter().any(|m| l.contains(&format!("{m}{sufijo}")));
            if !entra_en_fastembed {
                continue;
            }
            entradas += 1;
            let (mut puerta, mut flag_real, mut probe_ort) = (false, false, false);
            for k in (0..i).rev() {
                let anterior = lineas[k].trim();
                if anterior.starts_with("pub fn ") || anterior.starts_with("fn ") {
                    break;
                }
                if anterior.starts_with("hf_download_gate(") {
                    puerta = true;
                }
                if anterior.contains("nexus_allow_hf_download()") {
                    flag_real = true;
                }
                if anterior.contains("onnx_runtime_ort_compatible()") {
                    probe_ort = true;
                }
            }
            assert!(puerta, "D-166: la linea {} ({}) no va precedida de hf_download_gate(...) dentro de su fn — se está entrando en fastembed sin comprobar allow_hf_download", i + 1, l);
            assert!(flag_real, "D-166: la linea {} ({}) no pasa por nexus_allow_hf_download(): el call site está inventando el permiso", i + 1, l);
            assert!(probe_ort, "D-166: la linea {} ({}) perdió la guarda onnx_runtime_ort_compatible() que precede a la entrada en ort", i + 1, l);
        }
        assert_eq!(entradas, 3, "D-166: se esperan exactamente 3 entradas en fastembed (densa, sparse y reranker); hay {entradas} — si añadiste una, necesita su puerta");
    }

    /// (3) La puerta exige TODOS los ficheros que fastembed va a `.get()`, no solo
    /// el ONNX: si admitiera un snapshot al que le faltan los cuatro del tokenizer,
    /// `try_new` volvería a la red por ellos y la bandera seguiría mintiendo.
    #[test]
    fn d166_la_puerta_exige_onnx_y_los_cuatro_ficheros_del_tokenizer() {
        let raiz = temp_d166("incompleto");
        let onnx = "onnx/model.onnx";
        let tokenizer = ["tokenizer.json", "config.json", "special_tokens_map.json", "tokenizer_config.json"];

        monta_snapshot_hf(&raiz, "mixedbread-ai/mxbai-embed-large-v1", "rev1", &[onnx]);
        let extra: Vec<String> = Vec::new();
        let solo_onnx = hf_download_gate(&raiz, "mixedbread-ai/mxbai-embed-large-v1", onnx, &extra, false);
        assert!(solo_onnx.is_err(), "un snapshot sin el tokenizer NO debe colarse por la puerta: allow_hf_download=false volvería a la red por esos 4 ficheros");

        let faltan = format!("{:?}", tokenizer.join(", "));
        let err = solo_onnx.unwrap_err();
        assert!(err.contains("tokenizer.json"), "el error debe decir QUÉ falta (eso es lo que hace accionable el degradado); faltaban: {faltan}");

        monta_snapshot_hf(
            &raiz,
            "mixedbread-ai/mxbai-embed-large-v1",
            "rev1",
            &[onnx, "added_tokens.json"],
        );
        for f in tokenizer {
            std::fs::write(raiz.join("models--mixedbread-ai--mxbai-embed-large-v1/snapshots/rev1").join(f), b"x").unwrap();
        }
        let completo = hf_download_gate(&raiz, "mixedbread-ai/mxbai-embed-large-v1", onnx, &[String::from("added_tokens.json")], false);
        assert!(completo.is_ok(), "con el ONNX + additional_files + el tokenizer completo, la puerta NO debe bloquear: {:?}", completo.unwrap_err());
        let _ = std::fs::remove_dir_all(&raiz);
    }

    /// (4) El caso de producción (José): pesos en la copia acoplada `models/fastembed`
    /// ⇒ la puerta pasa, y pasa por la revisión **completa** más reciente aunque la
    /// más nueva esté incompleta. Sin esto, el arreglo rompería el arranque offline.
    #[test]
    fn d166_pesos_completos_en_el_dir_acoplado_pasan_sin_descarga() {
        let raiz = temp_d166("completo");
        let hub = "BAAI/bge-m3";
        let onnx = "onnx/model.onnx";
        let tokenizer = ["tokenizer.json", "config.json", "special_tokens_map.json", "tokenizer_config.json"];
        let viejo_completo = monta_snapshot_hf(&raiz, hub, "aaa_revision_vieja_completa", &[onnx]);
        for f in tokenizer {
            std::fs::write(viejo_completo.join(f), b"x").unwrap();
        }
        // Revisión más nueva (`zzz` ordena después) a la que le falta el ONNX.
        monta_snapshot_hf(&raiz, hub, "zzz_revision_nueva_incompleta", &["config.json"]);

        // T3890: refs/main debe apuntar a la revisión completa para que el gate pase.
        let hub_dir = raiz.join(format!("models--{}", hub.replace('/', "--")));
        std::fs::write(hub_dir.join("refs").join("main"), "aaa_revision_vieja_completa").unwrap();

        let extra: Vec<String> = Vec::new();
        let pase = hf_download_gate(&raiz, hub, onnx, &extra, false);
        assert!(pase.is_ok(), "la revisión completa anterior debe servir (es lo que hay hoy en maquinas con models/ provisionado): {:?}", pase.unwrap_err());
        let _ = std::fs::remove_dir_all(&raiz);
    }

    /// (5) Con permiso explícito del operador la puerta no estorba (aunque avise).
    #[test]
    fn d166_con_permiso_explicito_del_operador_la_puerta_no_bloquea() {
        let raiz = temp_d166("con_permiso");
        let extra: Vec<String> = Vec::new();
        let pase = hf_download_gate(&raiz, "mixedbread-ai/mxbai-embed-large-v1", "onnx/model.onnx", &extra, true);
        assert!(pase.is_ok(), "allow_hf_download=true es una decision del operador: la puerta no la sustituye");
        let _ = std::fs::remove_dir_all(&raiz);
    }

    /// (6) D-166 (b): la cache que se le pasa a fastembed es **absoluta** y está en
    /// la carpeta compartida de modelos — no `./.fastembed_cache` según el cwd — y
    /// `HF_HOME` manda sobre ella, igual que hace `pull_from_hf` de fastembed. Esta
    /// precedencia está FIJADA aquí a propósito: la puerta comprueba esta misma
    /// carpeta, así que cambiarla sin cambiar la comprobación volvería a abrir el hueco.
    #[test]
    fn d166_la_cache_hf_es_absoluta_compartida_y_hf_home_manda() {
        let _guard = ENV_MUTEX.lock().unwrap();
        let modelos = temp_d166("cache_dir");
        let antes_modelos = std::env::var_os("TYLLUAN_MODELS_DIR");
        let antes_hf_home = std::env::var_os("HF_HOME");

        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("TYLLUAN_MODELS_DIR", &modelos);
            std::env::remove_var("HF_HOME");
        }
        let cache = fastembed_hf_cache_dir();
        assert!(cache.is_absolute(), "la cache HF tiene que ser absoluta; la de un arranque no debe depender del cwd: {}", cache.display());
        assert_eq!(cache, modelos.join("fastembed"), "la cache HF debe ser la copia acoplada <models>/fastembed, el sitio que ya miran fastembed_cache_dirs y el inventario");

        let hf = temp_d166("hf_home");
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("HF_HOME", &hf);
        }
        assert_eq!(fastembed_hf_cache_dir(), hf, "pull_from_hf (common.rs:170-172 de fastembed 5.8.0) pone HF_HOME por delante del cache_dir que le pasamos; la puerta tiene que comprobar ESA carpeta");
        #[allow(unused_unsafe)]
        unsafe {
            match antes_modelos {
                Some(v) => std::env::set_var("TYLLUAN_MODELS_DIR", v),
                None => std::env::remove_var("TYLLUAN_MODELS_DIR"),
            }
            match antes_hf_home {
                Some(v) => std::env::set_var("HF_HOME", v),
                None => std::env::remove_var("HF_HOME"),
            }
        }
        let _ = std::fs::remove_dir_all(&modelos);
        let _ = std::fs::remove_dir_all(&hf);
    }

    /// (7) Sin config cargada (el caso de `cargo test` y del primer arranque) el
    /// permiso se asume `false`: la puerta no puede abrirse por defecto.
    #[test]
    fn d166_sin_config_leida_el_descargo_sigue_prohibido() {
        assert!(!nexus_allow_hf_download(), "el default tiene que ser NO descargar; si esto sale true, alguien está leyendo un config ajeno o invirtiendo el default de [nexus] allow_hf_download");
    }

    /// (8) T3875: `refs/main` debe apuntar a un snapshot completo. Sin él, hf-hub
    /// no puede resolver el commit y try_new llamaría a download() (red) aunque
    /// allow_hf_download=false. La puerta debe bloquear.
    #[test]
    fn t3875_sin_refs_main_la_puerta_bloquea_sin_red() {
        let raiz = temp_d166("t3875_sin_refs");
        let hub = "mixedbread-ai/mxbai-embed-large-v1";
        let onnx = "onnx/model.onnx";
        let tokenizer = ["tokenizer.json", "config.json", "special_tokens_map.json", "tokenizer_config.json"];
        let rev = monta_snapshot_hf(&raiz, hub, "rev1", &[onnx]);
        for f in tokenizer {
            std::fs::write(rev.join(f), b"x").unwrap();
        }
        // T3890: monta_snapshot_hf ahora escribe refs/main; para probar el caso
        // sin refs/main, hay que borrarlo.
        let hub_dir = format!("models--{}", hub.replace('/', "--"));
        let _ = std::fs::remove_file(raiz.join(&hub_dir).join("refs").join("main"));
        let extra: Vec<String> = Vec::new();
        // Sin refs/main: la puerta debe bloquear (no se puede confiar en cache.get()).
        let sin_refs = hf_download_gate(&raiz, hub, onnx, &extra, false);
        assert!(
            sin_refs.is_err(),
            "sin refs/main la puerta debe bloquear: hf-hub no puede resolver el commit sin red"
        );
        let err = sin_refs.unwrap_err();
        assert!(
            err.contains("allow_hf_download=false"),
            "el error debe indicar que la puerta bloqueó por allow_hf_download=false"
        );

        // Con refs/main apuntando al snapshot completo: la puerta pasa.
        let hub_dir = format!("models--{}", hub.replace('/', "--"));
        let refs_dir = raiz.join(&hub_dir).join("refs");
        std::fs::create_dir_all(&refs_dir).unwrap();
        std::fs::write(refs_dir.join("main"), "rev1").unwrap();
        let con_refs = hf_download_gate(&raiz, hub, onnx, &extra, false);
        assert!(
            con_refs.is_ok(),
            "con refs/main correcto la puerta debe pasar: {:?}",
            con_refs.unwrap_err()
        );
        let _ = std::fs::remove_dir_all(&raiz);
    }

    /// (9) T3895: `refs/main` apuntando a un snapshot incompleto o inexistente
    /// también debe bloquear la puerta. Sin este test, la rama del fix
    /// `refs/main apunta a snapshot incompleto` no está cubierta.
    #[test]
    fn t3895_refs_main_apunta_a_snapshot_incompleto_bloquea() {
        let raiz = temp_d166("t3895_incompleto");
        let hub = "mixedbread-ai/mxbai-embed-large-v1";
        let onnx = "onnx/model.onnx";
        let tokenizer = ["tokenizer.json", "config.json", "special_tokens_map.json", "tokenizer_config.json"];
        // Snapshot completo con todos los ficheros.
        let rev = monta_snapshot_hf(&raiz, hub, "rev1", &[onnx]);
        for f in tokenizer {
            std::fs::write(rev.join(f), b"x").unwrap();
        }
        // Snapshot incompleto (solo un fichero, no el ONNX ni el tokenizer).
        monta_snapshot_hf(&raiz, hub, "rev2", &["config.json"]);

        // T3895: apuntar refs/main a la revisión incompleta.
        let hub_dir = format!("models--{}", hub.replace('/', "--"));
        std::fs::write(raiz.join(&hub_dir).join("refs").join("main"), "rev2").unwrap();

        let extra: Vec<String> = Vec::new();
        let bloqueado = hf_download_gate(&raiz, hub, onnx, &extra, false);
        assert!(
            bloqueado.is_err(),
            "refs/main apuntando a un snapshot incompleto debe bloquear"
        );
        let err = bloqueado.unwrap_err();
        assert!(
            err.contains("allow_hf_download=false"),
            "el error debe indicar que la puerta bloqueó por allow_hf_download=false"
        );
        let _ = std::fs::remove_dir_all(&raiz);
    }

    /// U-K01-TESTS-FUERTES: snapshot incompleto (falta 1 required file).
    /// Mut1 (.all->.any en L792) lo hace pasar (DEBIL), base lo rechaza (FUERTE).
    #[test]
    fn k01_strong_incomplete_snapshot_rejected() {
        let cache = tempfile::tempdir().unwrap();
        let model = super::resolve_model("bge-m3").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        let files = super::fastembed_required_files(&info.model_file, &info.additional_files);
        // Write all EXCEPT one tokenizer file
        let hub = cache.path().join(format!("models--{}", info.model_code.replace('/', "--")));
        let snapshot = hub.join("snapshots").join("abc123");
        for file in &files {
            if file == "special_tokens_map.json" {
                continue; // skip one required file
            }
            let path = snapshot.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir_all(hub.join("refs")).unwrap();
        std::fs::write(hub.join("refs").join("main"), "abc123").unwrap();
        assert!(!super::dense_model_cached_in(cache.path(), "bge-m3"), "incomplete snapshot must be rejected");
    }

    /// U-K01-TESTS-FUERTES: refs/main ausente o roto.
    /// Mut2 (.all->.any en L806) no cambia nada sin refs/main, pero mut3 (return None->Some) lo hace pasar (DEBIL).
    /// Base: sin refs/main -> None (correcto).
    #[test]
    fn k01_strong_refs_main_missing_rejected() {
        let cache = tempfile::tempdir().unwrap();
        let model = super::resolve_model("bge-m3").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        let files = super::fastembed_required_files(&info.model_file, &info.additional_files);
        let hub = cache.path().join(format!("models--{}", info.model_code.replace('/', "--")));
        let snapshot = hub.join("snapshots").join("abc123");
        for file in &files {
            let path = snapshot.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        // NO refs/main created
        assert!(!super::dense_model_cached_in(cache.path(), "bge-m3"), "missing refs/main must be rejected");
    }

    /// U-K01-TESTS-FUERTES: refs/main apunta a snapshot incompleto.
    /// Mut2 (.all->.any en L806) lo hace pasar (DEBIL), base lo rechaza (FUERTE).
    #[test]
    fn k01_strong_refs_main_points_to_incomplete_rejected() {
        let cache = tempfile::tempdir().unwrap();
        let model = super::resolve_model("bge-m3").unwrap();
        let info = fastembed::TextEmbedding::get_model_info(&model).unwrap();
        let files = super::fastembed_required_files(&info.model_file, &info.additional_files);
        let hub = cache.path().join(format!("models--{}", info.model_code.replace('/', "--")));
        // Complete snapshot at abc123
        let snapshot = hub.join("snapshots").join("abc123");
        for file in &files {
            let path = snapshot.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        // INCOMPLETE snapshot at def456 (missing one file)
        let bad_snapshot = hub.join("snapshots").join("def456");
        for file in &files {
            if file == "special_tokens_map.json" {
                continue;
            }
            let path = bad_snapshot.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        // refs/main points to bad snapshot
        std::fs::create_dir_all(hub.join("refs")).unwrap();
        std::fs::write(hub.join("refs").join("main"), "def456").unwrap();
        assert!(!super::dense_model_cached_in(cache.path(), "bge-m3"), "refs/main pointing to incomplete must be rejected");
    }

    /// U-K01-TESTS-FUERTES: snapshot completo mezclado con otro modelo en mismo cache.
    /// Ninguna mutacion debe afectar esto (aislamiento por repo).
    #[test]
    fn k01_strong_complete_snapshot_mixed_with_other_model() {
        let cache = tempfile::tempdir().unwrap();
        // Model A: bge-m3 complete
        let model_a = super::resolve_model("bge-m3").unwrap();
        let info_a = fastembed::TextEmbedding::get_model_info(&model_a).unwrap();
        let files_a = super::fastembed_required_files(&info_a.model_file, &info_a.additional_files);
        let hub_a = cache.path().join(format!("models--{}", info_a.model_code.replace('/', "--")));
        let snapshot_a = hub_a.join("snapshots").join("abc123");
        for file in &files_a {
            let path = snapshot_a.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir_all(hub_a.join("refs")).unwrap();
        std::fs::write(hub_a.join("refs").join("main"), "abc123").unwrap();

        // Model B: mxbai complete (different repo)
        let model_b = super::resolve_model("mxbai-embed-large").unwrap();
        let info_b = fastembed::TextEmbedding::get_model_info(&model_b).unwrap();
        let files_b = super::fastembed_required_files(&info_b.model_file, &info_b.additional_files);
        let hub_b = cache.path().join(format!("models--{}", info_b.model_code.replace('/', "--")));
        let snapshot_b = hub_b.join("snapshots").join("xyz789");
        for file in &files_b {
            let path = snapshot_b.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir_all(hub_b.join("refs")).unwrap();
        std::fs::write(hub_b.join("refs").join("main"), "xyz789").unwrap();

        assert!(super::dense_model_cached_in(cache.path(), "bge-m3"), "bge-m3 complete must be found");
        assert!(super::dense_model_cached_in(cache.path(), "mxbai-embed-large"), "mxbai complete must be found");
    }
}
