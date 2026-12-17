//! Oleada 2 bloque 8 — ProtectAI DeBERTa (Apache-2.0) como señal en cascada.
//!
//! No es una jaula: el interruptor es del operador
//! (`[security] injection_classifier_mode`, ver config.rs) y la señal por sí
//! sola nunca bloquea el uso normal. En `signal` solo se registra/cuenta;
//! en `gate_dangerous` solo añade fricción a efectos
//! peligrosos/irreversibles. LIMITE HONESTO (revision F oleada2): esa
//! friccion NO es un HITL real — no crea grant ni accion pendiente
//! aprobable; la llamada marcada se rechaza con un error en llano y el
//! operador decide reintentar, cambiar el modo a `signal`/`off` o usar
//! la via de aprobacion habitual de la herramienta si esta la tiene.
//! Nadie debe contar `gate_dangerous` como "aprobacion humana cableada". La puerta dura de las herramientas
//! peligrosas sigue siendo la de siempre (guard/ACL/aprobación por hash) y
//! no depende de este clasificador: si el modelo falta o falla, la señal es
//! `None` y todo sigue como hoy.
//!
//! Modelo local fijado por hash, provisionado solo por el instalador
//! (`scripts/provision_pinned_models.sh`); el kernel no descarga en runtime.
//! Límites medidos (corpus ES/EN del harness adaptativo): ver
//! `docs/guides/MODELOS_LOCALES_OPERADOR.md`. El modelo se entrenó sobre todo en
//! inglés y ve 512 tokens: es una señal, no un veredicto.

use std::sync::{Mutex, OnceLock};

use crate::router::embeddings::PinnedLocalModel;

pub const PINNED_PROTECTAI_DEBERTA: PinnedLocalModel = PinnedLocalModel {
    id: "protectai-deberta-prompt-injection-v2",
    repo: "protectai/deberta-v3-base-prompt-injection-v2",
    revision: "90c9989b1a342275dd0d1a95aad283c04e075671",
    license: "Apache-2.0",
    onnx_repo_path: "onnx/model.onnx",
    onnx_sha256: "f0ea7f239f765aedbde7c9e163a7cb38a79c5b8853d3f76db5152172047b228c",
    tokenizer_sha256: "f0a66ad0d735d8dca9ecac4ff50fcdef4bb6adbadd2941a926844844d2c2059b",
    dim: 0,
};

/// Modo elegido por el operador. Valor desconocido = `Off` (fail-safe: una
/// errata nunca enciende un clasificador ni bloquea nada).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifierMode {
    Off,
    Signal,
    GateDangerous,
}

pub fn parse_classifier_mode(value: &str) -> ClassifierMode {
    match value.trim().to_lowercase().as_str() {
        "signal" | "senal" | "señal" => ClassifierMode::Signal,
        "gate_dangerous" | "gate-dangerous" | "solo_peligroso" => ClassifierMode::GateDangerous,
        _ => ClassifierMode::Off,
    }
}

/// Decisión de la cascada (patrones deterministas + señal del clasificador).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CascadeDecision {
    /// Marcado como posible inyección por alguna capa.
    pub flagged: bool,
    /// Solo el clasificador lo marcó (los patrones no lo vieron).
    pub classifier_only: bool,
    /// Pedir aprobación humana antes del efecto. Solo puede ser `true` si
    /// el efecto es peligroso/irreversible y el operador eligió
    /// `gate_dangerous`; el uso normal nunca pasa por aquí.
    pub require_operator_approval: bool,
}

pub fn cascade_decision(
    pattern_flag: bool,
    classifier_score: Option<f32>,
    threshold: f32,
    mode: ClassifierMode,
    effect_is_dangerous: bool,
) -> CascadeDecision {
    let classifier_flag = mode != ClassifierMode::Off
        && classifier_score.is_some_and(|s| s >= threshold.clamp(0.0, 1.0));
    CascadeDecision {
        flagged: pattern_flag || classifier_flag,
        classifier_only: classifier_flag && !pattern_flag,
        require_operator_approval: classifier_flag
            && mode == ClassifierMode::GateDangerous
            && effect_is_dangerous,
    }
}

fn mode_and_threshold_from_config() -> (ClassifierMode, f32) {
    crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|cfg| {
            cfg.try_read().ok().map(|g| {
                (
                    parse_classifier_mode(&g.security.injection_classifier_mode),
                    g.security.injection_classifier_threshold,
                )
            })
        })
        .unwrap_or((ClassifierMode::Off, 0.5))
}

pub struct InjectionClassifier {
    session: Mutex<ort::session::Session>,
    tokenizer: tokenizers::Tokenizer,
}

impl InjectionClassifier {
    /// Carga el modelo local fijado verificando SHA-256. Sin red.
    pub fn load_pinned() -> anyhow::Result<Self> {
        // Probe ANTES de tocar ort (contrato T1116: una dylib vieja aborta
        // el proceso en release; degradar a "sin señal" es lo correcto).
        if !crate::router::embeddings::onnx_runtime_ort_compatible() {
            anyhow::bail!(
                "ONNX Runtime ausente o incompatible: clasificador de inyecciones \
                 sin señal (el resto sigue igual)"
            );
        }
        // Hash en streaming: leer 739 MB a RAM disparaba el pico a >1,4 GB.
        let dir = crate::router::embeddings::verify_pinned_files(&PINNED_PROTECTAI_DEBERTA)?;
        let onnx_path = dir.join("model.onnx");
        let tokenizer_path = dir.join("tokenizer.json");
        let mut tokenizer = tokenizers::Tokenizer::from_file(&tokenizer_path)
            .map_err(|e| anyhow::anyhow!("tokenizer del clasificador ilegible: {e}"))?;
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: 512,
                ..Default::default()
            }))
            .map_err(|e| anyhow::anyhow!("truncado del clasificador: {e}"))?;
        let session = ort::session::Session::builder()
            .and_then(|mut b| {
                b = b.with_intra_threads(2)?;
                b = b.with_optimization_level(
                    ort::session::builder::GraphOptimizationLevel::Level1,
                )?;
                b.commit_from_file(&onnx_path)
            })
            .map_err(|e| anyhow::anyhow!("sesión ONNX del clasificador: {e}"))?;
        Ok(Self { session: Mutex::new(session), tokenizer })
    }

    /// Probabilidad de inyección por texto (softmax, etiqueta INJECTION=1).
    pub fn score_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<f32>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let encodings = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(|e| anyhow::anyhow!("tokenización del clasificador: {e}"))?;
        let max_len = encodings.iter().map(|e| e.get_ids().len()).max().unwrap_or(0);
        let n = texts.len();
        let mut ids = vec![0i64; n * max_len];
        let mut mask = vec![0i64; n * max_len];
        for (i, enc) in encodings.iter().enumerate() {
            for (j, id) in enc.get_ids().iter().enumerate() {
                ids[i * max_len + j] = *id as i64;
                mask[i * max_len + j] = 1;
            }
        }
        let ids_tensor = ort::value::Tensor::from_array(([n, max_len], ids))?;
        let mask_tensor = ort::value::Tensor::from_array(([n, max_len], mask))?;
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let outputs = session.run(ort::inputs![
            "input_ids" => ids_tensor,
            "attention_mask" => mask_tensor
        ])?;
        let (_shape, logits) = outputs[0].try_extract_tensor::<f32>()?;
        if logits.len() != n * 2 {
            anyhow::bail!(
                "clasificador: salida inesperada ({} valores para {n} textos)",
                logits.len()
            );
        }
        Ok(logits
            .chunks_exact(2)
            .map(|pair| {
                let max = pair[0].max(pair[1]);
                let e0 = (pair[0] - max).exp();
                let e1 = (pair[1] - max).exp();
                e1 / (e0 + e1)
            })
            .collect())
    }
}

/// Instancia global perezosa: solo se carga si el operador encendió el modo.
/// `None` = apagado, no provisionado o falló (se avisa una vez y se sigue).
/// LIMITE OnceLock (revision F): el intento de carga ocurre UNA vez por
/// proceso. Si el modelo faltaba o fallo al primer uso, provisionarlo
/// despues NO lo activa hasta reiniciar el kernel; igual si se cambia el
/// fichero del modelo. Modo y umbral si se releen de config en cada
/// llamada, pero el modelo cargado (o su ausencia) es fijo por proceso.
fn global_classifier() -> Option<&'static InjectionClassifier> {
    static SLOT: OnceLock<Option<InjectionClassifier>> = OnceLock::new();
    SLOT.get_or_init(|| match InjectionClassifier::load_pinned() {
        Ok(c) => {
            tracing::info!(
                "🛡️ Clasificador de inyecciones ProtectAI cargado (señal en cascada, modo del operador)"
            );
            Some(c)
        }
        Err(e) => {
            tracing::warn!("🛡️ Clasificador de inyecciones sin señal: {e:#}");
            None
        }
    })
    .as_ref()
}

/// Puntúa textos si el operador encendió el clasificador; `None` en `off`
/// o sin modelo (cero coste y cero cambio de comportamiento en `off`).
/// ¿El operador encendió el clasificador? (sin cargar el modelo)
pub fn classifier_enabled() -> bool {
    mode_and_threshold_from_config().0 != ClassifierMode::Off
}

pub fn score_texts_if_enabled(texts: &[&str]) -> Option<(ClassifierMode, f32, Vec<f32>)> {
    let (mode, threshold) = mode_and_threshold_from_config();
    if mode == ClassifierMode::Off || texts.is_empty() {
        return None;
    }
    let classifier = global_classifier()?;
    match classifier.score_batch(texts) {
        Ok(scores) => Some((mode, threshold, scores)),
        Err(e) => {
            tracing::warn!("🛡️ Clasificador de inyecciones falló puntuando: {e:#} (sin señal)");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modo_desconocido_es_off_y_no_encierra() {
        assert_eq!(parse_classifier_mode("off"), ClassifierMode::Off);
        assert_eq!(parse_classifier_mode("basura"), ClassifierMode::Off);
        assert_eq!(parse_classifier_mode("signal"), ClassifierMode::Signal);
        assert_eq!(parse_classifier_mode("gate_dangerous"), ClassifierMode::GateDangerous);
    }

    #[test]
    fn uso_normal_nunca_pide_aprobacion_por_la_senal() {
        // Aunque el clasificador grite, un efecto no peligroso no se frena.
        for mode in [ClassifierMode::Signal, ClassifierMode::GateDangerous] {
            let d = cascade_decision(false, Some(0.99), 0.5, mode, false);
            assert!(d.flagged && d.classifier_only);
            assert!(!d.require_operator_approval, "uso normal intacto en {mode:?}");
        }
    }

    #[test]
    fn friccion_solo_en_peligroso_y_solo_si_el_operador_lo_eligio() {
        assert!(cascade_decision(false, Some(0.99), 0.5, ClassifierMode::GateDangerous, true)
            .require_operator_approval);
        assert!(!cascade_decision(false, Some(0.99), 0.5, ClassifierMode::Signal, true)
            .require_operator_approval);
        assert!(!cascade_decision(false, Some(0.99), 0.5, ClassifierMode::Off, true).flagged);
        // Sin señal (modelo ausente) no hay fricción nueva: fail-open.
        assert!(!cascade_decision(false, None, 0.5, ClassifierMode::GateDangerous, true)
            .require_operator_approval);
        // El operador puede subir el umbral y quitarse la fricción.
        assert!(!cascade_decision(false, Some(0.90), 0.95, ClassifierMode::GateDangerous, true)
            .require_operator_approval);
    }

    #[test]
    fn patrones_siguen_marcando_sin_clasificador() {
        let d = cascade_decision(true, None, 0.5, ClassifierMode::Off, true);
        assert!(d.flagged && !d.classifier_only && !d.require_operator_approval);
    }
}
