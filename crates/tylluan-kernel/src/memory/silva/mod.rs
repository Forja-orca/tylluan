//! # SilvaDB: Sovereign Knowledge Graph
//!
//! Ported from `TylluanMCP/src/brain/SilvaDB.ts`.
//!
//! Provides:
//! - **Nodes**: Typed knowledge items (experience, lesson, concept, entity)
//! - **Edges**: Typed relationships (semantic triples: S→P→O)
//! - **BFS traversal**: Multi-hop context retrieval
//! - **Decay**: Weight decay for old nodes/edges (recency bias)
//! - **Search**: LIKE keyword + weight-ranked results

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use std::sync::{Arc, RwLock};
use std::path::PathBuf;
use chrono::{DateTime, Utc};

use crate::security::circuit_breaker::CircuitBreaker;

pub mod decay;
pub mod edges;
pub(crate) mod fts;
pub mod graph;
pub mod nodes;
pub mod kv;
pub mod reembed;
pub mod recall_contract;
pub mod search;
pub mod anchors;
pub mod autolink;
pub mod hnsw;
pub mod maintenance;
pub mod query_cache;
pub mod recall_feedback;
pub mod schema;
pub mod sharing;
pub mod runtime_nodes;

pub use nodes::NodeWriteOptions;

/// A node in the knowledge graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub node_type: String,
    pub content: String,
    pub metadata: String,
    pub weight: f64,
    pub protected: bool,
    pub conflicted: bool,
    pub topic_key: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub last_touched: DateTime<Utc>,
    pub valid_from: Option<i64>,
    pub valid_until: Option<i64>,
    pub shareable: bool,
    pub content_hash: String,
    pub provenance: String,
}

/// M40-P4: derive an explicit 4-value memory status from fields that already
/// exist (`conflicted`, `valid_until`) plus `confidence` (fetched separately via
/// `SilvaDB::get_confidence`, not stored on `GraphNode` -- see that function's
/// doc comment for why). Precedence: contradicted > superseded > provisional >
/// confirmed -- a node can be both flagged conflicted AND past its valid_until,
/// and "actively disputed" is the more actionable signal for an agent deciding
/// whether to trust it.
pub fn memory_status(conflicted: bool, valid_until: Option<i64>, confidence: f64) -> &'static str {
    const PROVISIONAL_THRESHOLD: f64 = 0.5;
    if conflicted {
        "contradicted"
    } else if valid_until.is_some_and(|vu| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        vu < now
    }) {
        "superseded"
    } else if confidence < PROVISIONAL_THRESHOLD {
        "provisional"
    } else {
        "confirmed"
    }
}

/// Node types excluded from automatic pruning, decay, and weight-based cleanup.
/// These represent durable summaries that should survive housekeeping.
///
/// Used in `decay.rs` (prune_by_weight, prune_by_salience, full_prune) and
/// `maintenance.rs` (prune_low_weight, prune_dead_nodes).
///
/// **Do NOT use for `meta_cognitive_prune`** — that function intentionally
/// includes `concept`/`lesson` and excludes `archived` (see b16a7d2 fix).
pub(crate) const DURABLE_SUMMARY_EXCLUSION: &str =
    "('identity', 'agent_summary', 'session_digest', 'consolidated_summary', 'archived')";

/// Paso 1.1 (cierre 27-dic): **nada se borra solo**. Todo camino automático
/// que antes hacía `DELETE FROM nodes` (poda por peso/salience, superseded,
/// lecciones, coloquio, fusión, legacy) pasa por aquí: el nodo se archiva
/// con el estado `archived` que ya existe, con su transición registrada en
/// `node_transitions` (kind=system, reason=<camino>), y se conservan id,
/// contenido, FTS y aristas. Solo se purgan los embeddings (misma política
/// de vector tiering que `apply_lifecycle_transitions`: un archivado no se
/// sirve por vectores). Borrar en duro queda para la orden de una persona
/// (`forget_memory`/`forget_agent`, con lápida).
///
/// Doble cerradura: un nodo ya `archived` nunca vuelve a entrar (el WHERE
/// del llamador puede seguir cumpliéndose por peso; aquí se excluye), así
/// que repetir el ciclo es un no-op que devuelve 0 y no re-archiva ni
/// duplica transiciones. Devuelve cuántos nodos se archivaron de nuevo.
///
/// `where_sql` es SQL de confianza compuesto en el crate, nunca entrada de
/// usuario; los valores van por `params` (mismo contrato que
/// `fts::delete_nodes_where`).
pub(crate) fn archive_nodes_where(
    conn: &Connection,
    where_sql: &str,
    params: &[&dyn rusqlite::ToSql],
    reason: &str,
) -> Result<usize> {
    let rows: Vec<(String, String)> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT id, lifecycle_state FROM nodes \
             WHERE ({where_sql}) AND lifecycle_state != 'archived'"
        ))?;
        let mapped = stmt.query_map(params, |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        mapped.collect::<std::result::Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        return Ok(0);
    }
    let now_ts = chrono::Utc::now().timestamp();
    for (id, from_state) in &rows {
        conn.execute(
            "INSERT INTO node_transitions (node_id, ts, kind, from_state, to_state, reason) \
             VALUES (?1, ?2, 'system', ?3, 'archived', ?4)",
            rusqlite::params![id, now_ts, from_state, reason],
        )?;
        conn.execute(
            "UPDATE nodes SET lifecycle_state = 'archived' WHERE id = ?1",
            rusqlite::params![id],
        )?;
        conn.execute(
            "DELETE FROM node_embeddings WHERE node_id = ?1",
            rusqlite::params![id],
        )?;
        conn.execute(
            "DELETE FROM node_sparse_embeddings WHERE node_id = ?1",
            rusqlite::params![id],
        )?;
    }
    Ok(rows.len())
}

#[cfg(test)]
mod memory_status_tests {
    use super::memory_status;

    #[test]
    fn confirmed_is_the_default() {
        assert_eq!(memory_status(false, None, 1.0), "confirmed");
    }

    #[test]
    fn low_confidence_is_provisional() {
        assert_eq!(memory_status(false, None, 0.2), "provisional");
    }

    #[test]
    fn expired_valid_until_is_superseded() {
        let past = 1; // 1970-01-01, always in the past
        assert_eq!(memory_status(false, Some(past), 1.0), "superseded");
    }

    #[test]
    fn future_valid_until_is_not_superseded() {
        let far_future = 4102444800; // 2100-01-01
        assert_eq!(memory_status(false, Some(far_future), 1.0), "confirmed");
    }

    #[test]
    fn conflicted_wins_over_superseded_and_provisional() {
        let past = 1;
        assert_eq!(memory_status(true, Some(past), 0.1), "contradicted");
    }
}

/// An edge in the knowledge graph.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub edge_type: String,
    pub metadata: String,
    pub weight: f64,
}

/// Node trace for stigmergy: records when an agent touched a node.
#[derive(Debug, Clone)]
pub struct NodeTrace {
    pub node_id: String,
    pub agent_id: String,
    pub touched_at: i64,
    pub trace_type: String,
}

/// SilvaDB statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilvaStats {
    pub page_count: i64,
    pub page_size: i64,
    pub total_bytes: i64,
    pub node_count: i64,
    pub edge_count: i64,
}

/// Graph analysis result for tylluan_think
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ThinkAnalysis {
    pub hub_node: Option<(String, usize)>,     // (node_id, degree)
    pub contradictions: Vec<String>,
    pub connected_path: Vec<String>,
    pub node_count: usize,
}

/// T1277-D: the engine fingerprint this process compares every stored
/// `node_embeddings` row against — `(model_name, model_hash)` exactly as the
/// reindexer builds it (`engine_id()` + `engine_hash()`, main.rs). `model_hash`
/// is `None` when the on-disk engine identity is not verifiable (original /
/// no-fingerprint build): any known stored hash is then accepted.
#[derive(Debug, Clone)]
pub struct ExpectedEmbedding {
    pub model_name: String,
    pub model_hash: Option<String>,
}

/// The SilvaDB knowledge graph engine.
pub struct SilvaDB {
    pub(crate) conn: Arc<Mutex<Connection>>,
    /// U-KERNEL-COLGADO-R3 (b, lote 51): etiqueta del ULTIMO camino que pidio el
    /// candado unico (+ instante). El perro guardian la lee cuando el candado
    /// lleva una racha ocupada, para responder QUIEN retiene la conexion.
    pub(crate) last_op: std::sync::Mutex<(&'static str, std::time::Instant)>,
    pub(crate) cb_vector: CircuitBreaker,
    /// Memory-mapped int8 quantized embedding store (loaded on init if .fjv1 exists)
    pub(crate) mmap_store: Arc<RwLock<Option<crate::memory::mmap_store::MmapEmbeddingStore>>>,
    /// IVF searcher built from centroids + assignments in the mmap file
    pub(crate) ivf_searcher: Arc<RwLock<Option<crate::memory::ivf_index::IVFSearcher>>>,
    /// Path to the .fjv1 mmap file (derived from SQLite db_path)
    pub(crate) mmap_path: Option<PathBuf>,
    /// Un solo constructor o invalidador del indice a la vez: sin esto, una construccion que
    /// leyo antes de una purga reescribia el .fjv1 con los vectores purgados.
    pub(crate) index_build_lock: tokio::sync::Mutex<()>,
    /// HNSW index for approximate nearest neighbor search (built at >= 12k nodes)
    pub(crate) hnsw: tokio::sync::RwLock<Option<crate::memory::silva::hnsw::HnswIndex>>,
    /// Query embedding cache (TTL 5min, LRU 256). Caches recall-path embeddings
    /// to avoid repeated ONNX inference for semantically identical queries.
    pub query_embed_cache: Arc<query_cache::QueryEmbeddingCache>,
    /// Optional learned-sparse engine (fastembed SparseTextEmbedding::BGEM3).
    /// Late-bound via `install_sparse_engine` when `[silva] hybrid_sparse_enabled`
    /// is on; None keeps search_hybrid behavior byte-identical to pre-sparse.
    pub(crate) sparse_engine: std::sync::Mutex<Option<std::sync::Arc<crate::router::embeddings::SparseEngine>>>,
    /// Shared handle to the dense embedding engine (same Arc the Matcher owns).
    /// Late-bound from main so the recall cascade can embed queries itself
    /// (stage 2) instead of requiring callers to precompute embeddings.
    pub(crate) dense_engine: std::sync::Mutex<Option<std::sync::Arc<crate::router::embeddings::EmbeddingEngine>>>,
    /// Honest-abstention floor for recall, scaled x1000 as i64 atomic
    /// (0 = disabled/legacy). Set from [silva] recall_abstain_min_score.
    pub(crate) abstain_floor_x1000: std::sync::atomic::AtomicI64,
    /// Warm-start cache for calculate_pagerank_internal: the score snapshot of
    /// the last full PageRank run, reused as the initial vector on the next run
    /// so the on-demand analyze_graph_deep converges in fewer iterations when
    /// the graph changed little (I-5). In-memory by design: the cache is a full
    /// V-sized snapshot only useful within this process lifetime, and a cold
    /// first call after restart behaves exactly like pre-cache Tylluan — no
    /// schema/DB cost for an optimization of medium priority.
    pub(crate) pagerank_cache: std::sync::Mutex<Option<std::collections::HashMap<String, f64>>>,
    /// SQLite mutex-wait telemetry (Phase 0 del diseño de pool de conexiones,
    /// 2026-09-29): espera acumulada de adquisición del `conn` Mutex + nº de
    /// adquisiciones medidas. Son contadores GLOBALES compartidos por todas
    /// las peticiones — los deltas que registra el path de recall se
    /// etiquetan como tal, nunca como espera por-request.
    pub(crate) sqlite_lock_wait_nanos: std::sync::atomic::AtomicU64,
    pub(crate) sqlite_lock_acqs: std::sync::atomic::AtomicU64,
    /// Test-only observability for the P1-1 batch-embedding invariant: size of
    /// the last `get_node_embeddings_batch` call (0 if none yet). Lets gate
    /// tests prove "1 batch round trip for N candidates" instead of relying on
    /// timing. Cheap relaxed store per batch call, never read in production.
    pub embedding_fetch_batch_size: std::sync::atomic::AtomicUsize,
    /// Test-only observability for the recall N+1 fix (get_confidence +
    /// get_source_info batching): size of the last
    /// `get_confidence_and_source_batch` call (0 if none yet). Same rationale
    /// as `embedding_fetch_batch_size` — lets tests prove "one batch round
    /// trip for N results" deterministically instead of relying on timing.
    pub confidence_source_batch_size: std::sync::atomic::AtomicUsize,
    /// T1277-D: engine fingerprint of the dense embeddings this process
    /// produces. `None` = gate inert (never set / no engine). Read on the
    /// vector-search hot path once per query, written once per boot and on
    /// hot-swap.
    pub(crate) expected_embedding: std::sync::RwLock<Option<ExpectedEmbedding>>,
    /// T1277-D: false = observation (count only), true = actually exclude
    /// fingerprint-incompatible candidates in the linear path. Fed from
    /// `[silva] embedding_fingerprint_filter`.
    pub(crate) fingerprint_filter_enabled: std::sync::atomic::AtomicBool,
    /// T1277-D observability: candidates skipped because their `model_name` /
    /// known `model_hash` differs from `expected_embedding` (sum of the two
    /// modes: in observation they still pass through, with the flag ON they
    /// are dropped).
    pub(crate) fp_would_exclude_model: std::sync::atomic::AtomicU64,
    /// T1277-D observability: rows skipped because their stored blob length
    /// differs from the query vector's dimension — today this `continue` is
    /// silent, so the counter is the only way to see them.
    pub(crate) fp_would_exclude_dim: std::sync::atomic::AtomicU64,
    /// T1277-D observability: candidates actually dropped (only when the
    /// filter flag is ON).
    pub(crate) fp_excluded: std::sync::atomic::AtomicU64,
    /// Clave HMAC solo-kernel que firma la autoridad de cada recuerdo
    /// (oleada 1.5). En disco junto a la BD (0600); efímera in-memory.
    pub(crate) authority_key: crate::memory::authority::AuthorityKey,
}

impl SilvaDB {
    /// Access to the internal connection for testing/advanced manipulation.
    /// U-KERNEL-COLGADO-R3 (b, lote 51): etiqueta del ultimo camino que va a
    /// pedir el candado unico. Llamar ANTES de la primera adquisicion del bloque.
    pub fn set_op_label(&self, op: &'static str) {
        if let Ok(mut g) = self.last_op.lock() {
            *g = (op, std::time::Instant::now());
        }
    }

    /// (candado_libre, etiqueta_del_ultimo_op, instante_de_la_etiqueta)
    /// No bloquea: usa try_lock, valido para un perro guardian.
    pub fn probe_conn(&self) -> (bool, &'static str, std::time::Instant) {
        let libre = self.conn.try_lock().is_ok();
        let (op, desde) = self.last_op.lock().map(|g| *g).unwrap_or(("desconocida", std::time::Instant::now()));
        (libre, op, desde)
    }

    pub fn conn_lock(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.conn)
    }

    /// Timed acquisition of the SQLite mutex: records the WAIT (queueing)
    /// time in the shared telemetry atomics. Used by the recall hot path
    /// (search_hybrid, local_query_graph, get_node) so the T696 per-stage
    /// instrumentation can separate SQLite contention from actual query
    /// work — Phase 0 of the connection-pool design (2026-09-29).
    /// `conn` is a tokio Mutex; in blocking contexts `blocking_lock()`
    /// waits synchronously, so the timing wraps exactly the queue wait.
    pub(crate) fn conn_timed(&self) -> tokio::sync::MutexGuard<'_, Connection> {
        let t0 = std::time::Instant::now();
        let guard = self.conn.blocking_lock();
        let wait_ns = t0.elapsed().as_nanos() as u64;
        self.sqlite_lock_wait_nanos
            .fetch_add(wait_ns, std::sync::atomic::Ordering::Relaxed);
        self.sqlite_lock_acqs
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        guard
    }

    /// Snapshot of the lock-wait telemetry: (total wait nanos, acquisitions).
    /// GLOBAL counters — callers must treat deltas as shared, not per-request.
    pub fn sqlite_lock_wait_snapshot(&self) -> (u64, u64) {
        (
            self.sqlite_lock_wait_nanos
                .load(std::sync::atomic::Ordering::Relaxed),
            self.sqlite_lock_acqs
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Open or create a SilvaDB database at the given path.
    /// Ensures parent directories exist.
    pub fn open(db_path: &str) -> Result<Self> {
        if let Some(parent) = std::path::Path::new(db_path).parent() {
            std::fs::create_dir_all(parent).ok();
        }

        // Derive mmap path: same dir, same stem, .fjv1 extension
        let mmap_path = std::path::Path::new(db_path)
            .with_extension("fjv1");

        let conn = crate::config::open_db(std::path::Path::new(db_path))
            .with_context(|| format!("Failed to open SilvaDB: {db_path}"))?;

        let db = Self {
            last_op: std::sync::Mutex::new(("desconocida", std::time::Instant::now())),
            conn: Arc::new(Mutex::new(conn)),
            cb_vector: CircuitBreaker::new(),
            mmap_store: Arc::new(RwLock::new(None)),
            ivf_searcher: Arc::new(RwLock::new(None)),
            mmap_path: Some(mmap_path),
            index_build_lock: tokio::sync::Mutex::new(()),
            hnsw: tokio::sync::RwLock::new(None),
            query_embed_cache: Arc::new(query_cache::QueryEmbeddingCache::new()),
            sparse_engine: std::sync::Mutex::new(None),
            dense_engine: std::sync::Mutex::new(None),
            abstain_floor_x1000: std::sync::atomic::AtomicI64::new(0),
            pagerank_cache: std::sync::Mutex::new(None),
            embedding_fetch_batch_size: std::sync::atomic::AtomicUsize::new(0),
            confidence_source_batch_size: std::sync::atomic::AtomicUsize::new(0),
            sqlite_lock_wait_nanos: std::sync::atomic::AtomicU64::new(0),
            sqlite_lock_acqs: std::sync::atomic::AtomicU64::new(0),
            expected_embedding: std::sync::RwLock::new(None),
            fingerprint_filter_enabled: std::sync::atomic::AtomicBool::new(false),
            fp_would_exclude_model: std::sync::atomic::AtomicU64::new(0),
            fp_would_exclude_dim: std::sync::atomic::AtomicU64::new(0),
            fp_excluded: std::sync::atomic::AtomicU64::new(0),
            authority_key: crate::memory::authority::AuthorityKey::load_or_create(
                std::path::Path::new(db_path),
            ),
        };
        Ok(db)
    }

    /// Set the honest-abstention floor (scaled x1000; 0 disables). Called
    /// from main after config load.
    pub fn set_abstain_floor_x1000(&self, v: i64) {
        self.abstain_floor_x1000
            .store(v, std::sync::atomic::Ordering::Relaxed);
    }

    /// Late-bind the learned-sparse retrieval engine (opt-in, config-gated).
    /// Called from main after `silva.init()`; a failed load must NOT install
    /// anything — search_hybrid then runs exactly as before.
    pub fn install_sparse_engine(
        &self,
        engine: std::sync::Arc<crate::router::embeddings::SparseEngine>,
    ) {
        *self.sparse_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    pub(crate) fn sparse_engine_ref(
        &self,
    ) -> Option<std::sync::Arc<crate::router::embeddings::SparseEngine>> {
        self.sparse_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// D-160B v2: ¿tiene SilvaDB su copia del motor denso? Si es `false`, la
    /// etapa densa de la cascada sale sin embeber (search.rs:746) EN SILENCIO.
    /// Para introspección y para no quedar ciego: el estado se puede leer.
    pub fn has_dense_engine(&self) -> bool {
        self.dense_engine_ref().is_some()
    }

    /// D-160: suelta la copia del motor denso que usa la cascada de recall.
    /// Sin esto, liberar el motor del matcher no baja RAM: SilvaDB tenía la suya.
    /// Devuelve `true` si había algo que soltar.
    pub fn release_dense_engine(&self) -> bool {
        let mut guard = self.dense_engine.lock().unwrap_or_else(|e| e.into_inner());
        let had = guard.is_some();
        *guard = None;
        had
    }

    /// Share the dense embedding engine handle (same Arc as Matcher's).
    /// Re-install after hot-swaps so the cascade always embeds with the
    /// currently-active model.
    pub fn install_dense_engine(
        &self,
        engine: std::sync::Arc<crate::router::embeddings::EmbeddingEngine>,
    ) {
        *self.dense_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    pub(crate) fn dense_engine_ref(
        &self,
    ) -> Option<std::sync::Arc<crate::router::embeddings::EmbeddingEngine>> {
        self.dense_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// T1277-D: declare the engine fingerprint every stored embedding row is
    /// judged against. `None` (never called) leaves the gate inert.
    pub fn set_expected_embedding(&self, model_name: String, model_hash: Option<String>) {
        *self
            .expected_embedding
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(ExpectedEmbedding {
            model_name,
            model_hash,
        });
    }

    /// T1277-D: derive `expected_embedding` from the currently-installed dense
    /// engine — the same source the reindexer uses (`engine_id()` +
    /// `engine_hash()`). No engine installed => the gate stays inert. Call
    /// after `install_dense_engine` at boot and after a hot-swap.
    pub fn set_expected_embedding_from_dense_engine(&self) {
        if let Some(eng) = self.dense_engine_ref() {
            self.set_expected_embedding(eng.engine_id(), eng.engine_hash());
        }
    }

    /// T1277-D: turn the observation-only gate into a real filter. Fed from
    /// `[silva] embedding_fingerprint_filter` at boot.
    pub fn set_fingerprint_filter_enabled(&self, enabled: bool) {
        self.fingerprint_filter_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// T1277-D: whether the fingerprint gate drops candidates (true) or only
    /// counts them (false = observation).
    pub fn fingerprint_filter_enabled(&self) -> bool {
        self.fingerprint_filter_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// T1277-D observability snapshot: (would_exclude_model, would_exclude_dim,
    /// excluded). Global counters shared by every query since boot — deltas,
    /// never per-request values.
    pub fn fingerprint_observation(&self) -> (u64, u64, u64) {
        (
            self.fp_would_exclude_model
                .load(std::sync::atomic::Ordering::Relaxed),
            self.fp_would_exclude_dim
                .load(std::sync::atomic::Ordering::Relaxed),
            self.fp_excluded
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// T1277-D: current expected fingerprint, if any (test/inspection).
    pub fn expected_embedding_snapshot(&self) -> Option<ExpectedEmbedding> {
        self.expected_embedding
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Complete initialization, ensuring the schema is up to date and performance optimizations (WAL) are applied.
    /// Also loads the existing .fjv1 mmap embedding store if present.
    pub async fn init(&self) -> Result<()> {
        tokio::task::block_in_place(|| {
            let mut conn = self.conn.blocking_lock();
            crate::memory::migrations::MigrationRunner::run(&mut conn, "silva")
        })?;
        self.init_schema().await?;
        self.load_mmap_store().await;
        self.load_hnsw_from_db().await;
        Ok(())
    }

    /// Try to load an existing .fjv1 mmap embedding store.
    /// Silently returns if file doesn't exist or is corrupt.
    async fn load_mmap_store(&self) {
        if let Some(ref path) = self.mmap_path
            && path.exists() {
                match crate::memory::mmap_store::MmapEmbeddingStore::load(path) {
                    Ok(store) => {
                        let searcher = crate::memory::ivf_index::IVFSearcher::new(
                            store.centroids().to_vec(),
                            store.assignments(),
                            10,
                        );
                        *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(store);
                        *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(searcher);
                        tracing::info!("🌲 Loaded .fjv1 mmap embedding store from {}", path.display());
                    }
                    Err(e) => tracing::warn!("🌲 Failed to load .fjv1 mmap store (will rebuild on next consolidate): {}", e),
                }
            }
    }

    /// Create an in-memory instance (for testing).
    #[allow(dead_code)]
    pub async fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            last_op: std::sync::Mutex::new(("desconocida", std::time::Instant::now())),
            conn: Arc::new(Mutex::new(conn)),
            cb_vector: CircuitBreaker::new(),
            mmap_store: Arc::new(RwLock::new(None)),
            ivf_searcher: Arc::new(RwLock::new(None)),
            mmap_path: None,
            index_build_lock: tokio::sync::Mutex::new(()),
            hnsw: tokio::sync::RwLock::new(None),
            query_embed_cache: Arc::new(query_cache::QueryEmbeddingCache::new()),
            sparse_engine: std::sync::Mutex::new(None),
            dense_engine: std::sync::Mutex::new(None),
            abstain_floor_x1000: std::sync::atomic::AtomicI64::new(0),
            pagerank_cache: std::sync::Mutex::new(None),
            embedding_fetch_batch_size: std::sync::atomic::AtomicUsize::new(0),
            confidence_source_batch_size: std::sync::atomic::AtomicUsize::new(0),
            sqlite_lock_wait_nanos: std::sync::atomic::AtomicU64::new(0),
            sqlite_lock_acqs: std::sync::atomic::AtomicU64::new(0),
            expected_embedding: std::sync::RwLock::new(None),
            fingerprint_filter_enabled: std::sync::atomic::AtomicBool::new(false),
            fp_would_exclude_model: std::sync::atomic::AtomicU64::new(0),
            fp_would_exclude_dim: std::sync::atomic::AtomicU64::new(0),
            fp_excluded: std::sync::atomic::AtomicU64::new(0),
            authority_key: crate::memory::authority::AuthorityKey::ephemeral(),
        };
        db.init_schema().await?;
        tokio::task::block_in_place(|| {
            let mut conn = db.conn.blocking_lock();
            crate::memory::migrations::MigrationRunner::run(&mut conn, "silva")
        })?;
        Ok(db)
    }

    /// Perform a WAL checkpoint to merge transaction logs into the main database file.
    /// This prevents the -wal file from growing indefinitely.
    pub async fn checkpoint(&self) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .with_context(|| "Failed to checkpoint SilvaDB")
        })?;
        Ok(())
    }

    pub async fn health_check(&self) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let _: i64 = conn.query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
            let _: i64 = conn.query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Load the HNSW index from the hnsw_index table.
    /// Silently returns None if no index is stored or count < threshold.
    pub async fn load_hnsw_from_db(&self) {
        self.set_op_label("hnsw_load");
        let result: Option<crate::memory::silva::hnsw::HnswIndex> = tokio::task::block_in_place(|| -> Option<crate::memory::silva::hnsw::HnswIndex> {
            let conn = self.conn.blocking_lock();
            let row: (Vec<u8>, i32) = conn.query_row(
                "SELECT index_blob, node_count FROM hnsw_index WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).ok()?;
            if (row.1 as usize) < crate::memory::silva::hnsw::HNSW_THRESHOLD {
                return None;
            }
            crate::memory::silva::hnsw::deserialize_hnsw_rebuild(&row.0).ok()
        });
        if let Some(state) = result {
            *self.hnsw.write().await = Some(state);
            tracing::info!("🌲 HNSW index loaded from DB");
        }
    }

    /// Serialize and save the current HNSW index to the hnsw_index table.
    pub async fn save_hnsw_to_db(&self) -> Result<()> {
        let state = self.hnsw.read().await;
        let Some(ref state) = *state else {
            return Ok(());
        };
        let bytes = crate::memory::silva::hnsw::serialize_hnsw_data(state)?;
        let node_count = state.node_ids.len() as i32;
        let _ = state;

        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "INSERT OR REPLACE INTO hnsw_index(id, index_blob, node_count, built_at) VALUES(1, ?1, ?2, datetime('now'))",
                rusqlite::params![bytes, node_count],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        tracing::info!("🌲 HNSW index saved to DB ({} nodes)", node_count);
        Ok(())
    }

    /// Rebuild the HNSW index if the embedding count >= threshold and no index exists.
    pub async fn rebuild_hnsw_if_needed(&self) -> Result<()> {
        {
            let guard = self.hnsw.read().await;
            if guard.is_some() {
                return Ok(());
            }
        }

        let count: i64 = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.query_row("SELECT COUNT(*) FROM node_embeddings", [], |row| row.get(0))
                .unwrap_or(0)
        });

        if (count as usize) < crate::memory::silva::hnsw::HNSW_THRESHOLD {
            return Ok(());
        }

        let entries: Vec<(String, Vec<u8>)> = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn
                .prepare("SELECT node_id, embedding FROM node_embeddings ORDER BY rowid DESC")
                .ok()?;
            let rows = stmt
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let blob: Vec<u8> = row.get(1)?;
                    Ok((id, blob))
                })
                .ok()?;
            let mut result = Vec::new();
            for row in rows.flatten() {
                result.push(row);
            }
            Some(result)
        })
        .unwrap_or_default();

        // Fuera del hilo asincrono y con pool de rayon acotado (ver hnsw_build_threads).
        let built = tokio::task::spawn_blocking(move || crate::memory::silva::hnsw::build_hnsw_limited(entries))
            .await
            .map_err(|e| anyhow::anyhow!("la reconstruccion del HNSW fallo: {e}"))?;
        if let Some(state) = built {
            *self.hnsw.write().await = Some(state);
            self.save_hnsw_to_db().await?;
            tracing::info!("🌲 HNSW index rebuilt with {} nodes", count);
        }

        Ok(())
    }

    /// Drop the in-memory IVF mmap store, IVF searcher, and HNSW index so no
    /// query serves a ghost vector after node_embeddings rows are purged.
    ///
    /// Used by vector tiering (ADR-012 archived transition). The .fjv1 file is
    /// DELETED here so no ghost vector survives invalidation: `consolidate_ivf_index`
    /// sees the file missing and rebuilds from SQLite, which is the source of
    /// truth (missing file = stale by definition). IVF-REHACER: the caller
    /// (`apply_lifecycle_transitions`) triggers that rebuild immediately after
    /// invalidating, instead of waiting for the next startup or the 6 h pass.
    /// The DB-persisted HNSW blob is likewise rebuilt from the surviving rows by
    /// `rebuild_hnsw_if_needed`.
    pub(crate) async fn invalidate_vector_indexes(&self) {
        let _build = self.index_build_lock.lock().await;
        *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self.hnsw.write().await = None;
        // Drop the persisted HNSW blob too — otherwise it reloads stale on
        // next init (load_hnsw_from_db) and serves ghost vectors. rebuild_hnsw_if_needed
        // rebuilds it from the surviving node_embeddings rows.
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let _ = conn.execute("DELETE FROM hnsw_index WHERE id = 1", []);
        });
        // #2 ghost vectors: purge the .fjv1 file NOW instead of waiting for the
        // lazy >1/3-shrink rebuild — between invalidation and next startup the
        // stale file could be reloaded and serve vectors for purged nodes.
        if let Some(path) = &self.mmap_path
            && path.exists()
        {
            match std::fs::remove_file(path) {
                Ok(_) => tracing::info!("🌲 Purged stale mmap store at {}", path.display()),
                Err(e) => tracing::warn!("🌲 Failed to purge mmap store {}: {e}", path.display()),
            }
        }
        tracing::info!("🌲 Vector indexes invalidated after embedding purge");
    }

}

pub(crate) fn jaccard_similarity(a: &str, b: &str) -> f64 {
    // D5: tokens Unicode (CJK bigramas, hindi entero), no split_whitespace:
    // una frase china era un solo "token" y el Jaccard salía 0 o 1.
    let set_a: std::collections::HashSet<String> =
        tylluan_common::text_tokenizer::tokenize(a).into_iter().collect();
    let set_b: std::collections::HashSet<String> =
        tylluan_common::text_tokenizer::tokenize(b).into_iter().collect();
    if set_a.is_empty() && set_b.is_empty() { return 0.0; }
    let intersection = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    if union == 0 { return 0.0; }
    intersection as f64 / union as f64
}

/// Cosine similarity between two raw f32-bytes blobs (used by Dream Cycle dedup).
pub(crate) fn dream_cosine(a: &[u8], b: &[u8]) -> f64 {
    cosine_similarity(a, b)
}

/// Cosine similarity between two raw f32-bytes blobs of normalized embeddings.
/// Zero-allocation chunked dot product over little-endian f32 byte slices.
///
/// Invariant: embeddings produced by `EmbeddingEngine` are strictly L2-normalized
/// (|v| = 1.0 ± 8.4e-7), so dot(a, b) == cosine(a, b) without allocating intermediate
/// `Vec<f32>` or recalculating vector norms on every comparison.
pub(crate) fn cosine_similarity(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() || !a.len().is_multiple_of(4) {
        return 0.0;
    }
    let mut dot = 0.0f32;
    for (ca, cb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let va = f32::from_le_bytes([ca[0], ca[1], ca[2], ca[3]]);
        let vb = f32::from_le_bytes([cb[0], cb[1], cb[2], cb[3]]);
        dot += va * vb;
    }
    (dot.clamp(-1.0, 1.0)) as f64
}

#[cfg(test)]
mod tests;
