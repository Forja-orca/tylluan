use axum::{Json, extract::State};
use std::sync::Arc;

use crate::security::coherence_gate;
use crate::security::friction_log;
use crate::transport::http::HttpState;
use crate::security::sentinel::{self, SentinelMode};

/// ADR-011 §2.5 observability: cumulative Coherence Gate counters since kernel start.
///
/// H-53 (C-3): el endpoint ya existía y solo exponía 3 contadores. Para poder
/// **validar** `coherence_semantic_scope` en vivo hacen falta dos cosas más, y
/// entran aquí sin ruta nueva:
/// - `semantic_scope`: el valor de `[security] coherence_semantic_scope` leído
///   de la config (el mismo que `main.rs` fija al arrancar; si el fichero cambia
///   tras el arranque, lo que está EN EJECUCIÓN sigue siendo el del arranque —
///   el valor mostrado es el de la config en este instante, no un snapshot del
///   proceso).
/// - Los contadores de capa semántica (`total_semantic_penalized` y compañía),
///   que son la evidencia medible del efecto del scope.
pub async fn coherence_gate_stats() -> impl axum::response::IntoResponse {
    let stats = coherence_gate::cumulative_stats();
    let cfg_scope = crate::config::TylluanConfig::load()
        .map(|c| c.security.coherence_semantic_scope)
        .unwrap_or_else(|_| coherence_gate::SEMANTIC_SCOPE_OFF.to_string());
    let known = matches!(
        cfg_scope.as_str(),
        coherence_gate::SEMANTIC_SCOPE_OFF
            | coherence_gate::SEMANTIC_SCOPE_ALL
            | coherence_gate::SEMANTIC_SCOPE_CONFLICTING_TOP
    );
    Json(serde_json::json!({
        "ok": true,
        "total_seen": stats.total_seen,
        "total_eliminated": stats.total_eliminated,
        "total_penalized": stats.total_penalized,
        "total_pattern_eliminated": stats.total_pattern_eliminated,
        "total_provenance_penalized": stats.total_provenance_penalized,
        "total_semantic_penalized": stats.total_semantic_penalized,
        "semantic_scope": cfg_scope,
        "semantic_scope_known": known,
        "semantic_scope_note": "valor de [security] coherence_semantic_scope en la config actual; el proceso fija el suyo al arrancar (main.rs), un cambio posterior en el fichero no se aplica sin reinicio. Un valor desconocido (typo) se comporta como 'off': no penaliza por parecido (U98); semantic_scope_known=false lo hace visible.",
        "note": "counters since last kernel start, not a persisted historical log",
    }))
}

/// ADR-011 §2 observability: Signal Loop progress toward the 5,000-row
/// LightReranker training threshold.
pub async fn recall_feedback_stats(State(state): State<Arc<HttpState>>) -> impl axum::response::IntoResponse {
    const THRESHOLD: i64 = 5000;
    let (resolved, pending) = feedback_counts(
        state.silva.resolved_feedback_count().await,
        state.silva.pending_feedback_count().await,
    );
    let pct = if THRESHOLD > 0 {
        (resolved as f64 / THRESHOLD as f64 * 100.0).min(100.0)
    } else {
        0.0
    };
    Json(serde_json::json!({
        "ok": true,
        "resolved": resolved,
        "pending": pending,
        "threshold": THRESHOLD,
        "pct": pct,
    }))
}

/// T-DSH-79: los fallos de lectura de los contadores dejan de ser silenciosos;
/// el contrato de la respuesta (0) no cambia.
fn feedback_counts(
    resolved: anyhow::Result<i64>,
    pending: anyhow::Result<i64>,
) -> (i64, i64) {
    let resolved = resolved.unwrap_or_else(|error| {
        tracing::warn!(
            error = %error,
            "recall_feedback_stats: no se pudo contar 'resolved'; mostrando 0"
        );
        0
    });
    let pending = pending.unwrap_or_else(|error| {
        tracing::warn!(
            error = %error,
            "recall_feedback_stats: no se pudo contar 'pending'; mostrando 0"
        );
        0
    });
    (resolved, pending)
}

/// Friction log observability: aggregate friction stats across all sessions.
pub async fn friction_stats_handler() -> impl axum::response::IntoResponse {
    let stats = friction_log::get_global_friction_stats();
    Json(serde_json::json!({
        "ok": true,
        "total_sessions": stats.total_sessions,
        "total_workflows": stats.total_workflows,
        "total_events": stats.total_events,
        "manual_interventions": stats.manual_interventions,
        "routing_errors": stats.routing_errors,
        "routing_ambiguous": stats.routing_ambiguous,
        "coloquio_roundtrips": stats.coloquio_roundtrips,
        "timeouts": stats.timeouts,
        "retries": stats.retries,
        "guild_errors": stats.guild_errors,
        "avg_round_trips_per_workflow": stats.avg_round_trips_per_workflow,
        "total_friction_score": stats.total_friction_score,
    }))
}

#[cfg(test)]
mod tests {
    use super::feedback_counts;

    /// D215: el invariante de la capa 2 tiene que ser expresable en el JSON, con el término del
    /// centinela incluido. En producción se veía 93/0/0 y se leía como juez colgado.
    #[test]
    fn d215_el_json_de_la_capa2_declara_el_termino_del_centinela() {
        let v = super::write_gate_stats_json();
        assert!(
            v.get("layer2_skipped_sentinel").is_some(),
            "falta layer2_skipped_sentinel: sin él, spawned != answered + unavailable"
        );
        let invariante = v.get("invariant").and_then(|i| i.as_str()).unwrap_or("");
        assert!(
            invariante.contains("layer2_skipped_sentinel"),
            "el invariante publicado tiene que nombrar el término del centinela: {invariante}"
        );
        // H2: TODOS los términos del invariante tienen que ser claves del payload.
        for c in ["layer2_spawned", "layer2_answered", "layer2_unavailable",
                  "layer2_skipped_sentinel", "layer2_in_flight"] {
            assert!(v.get(c).is_some(), "el invariante cita {c} y no está en el payload");
        }
        // La igualdad `spawned == suma` NO se afirma aquí: los contadores son
        // estáticos de proceso y otros tests llaman a `note_skipped_sentinel()`.

        let nota = v.get("note").and_then(|n| n.as_str()).unwrap_or("");
        assert!(
            nota.contains("layer2_skipped_sentinel"),
            "la nota sigue dejando creer que spawned-answered-unavailable es un juez colgado"
        );
    }

    /// T-DSH-79: los fallos de los contadores avisan y el contrato (0) no cambia.
    #[test]
    fn feedback_counts_warns_and_keeps_zero_contract() {
        let captured = crate::test_support::capture_warns(|| {
            let counts = feedback_counts(
                Err(anyhow::anyhow!("boom-resolved")),
                Err(anyhow::anyhow!("boom-pending")),
            );
            assert_eq!(counts, (0, 0));
        });
        assert!(
            captured.contains("mostrando 0"),
            "el fallo debe avisar, got: {captured}"
        );
    }

    #[test]
    fn feedback_counts_does_not_warn_on_success() {
        let captured = crate::test_support::capture_warns(|| {
            assert_eq!(feedback_counts(Ok(7), Ok(3)), (7, 3));
        });
        assert!(
            !captured.contains("mostrando 0"),
            "un éxito no debe avisar, got: {captured}"
        );
    }
}


// ── T-DSH-114: interruptor del centinela (MCP + REST) ────────────────────────

/// `GET /api/v1/security/sentinel` — estado del centinela (sin tokens ni rutas).
pub async fn sentinel_status_handler() -> impl axum::response::IntoResponse {
    let mut body = sentinel::health_json();
    // D-134: los contadores de la capa 2 del write-gate existian y **no los leia
    // nadie** (ni tests, ni `/health`, ni ningun endpoint). Eso es lo que permitio
    // que la fila ASI06 dijera "Closed" mientras la capa 2 no corria: no habia
    // forma de verlo. Se exponen aqui, junto al componente que los provoca.
    if let Some(obj) = body.as_object_mut() {
        obj.insert("write_gate".to_string(), write_gate_stats_json());
    }
    axum::Json(body)
}

/// D-134: contadores de la **capa 2** del write-gate (juez de gramatica efimero).
///
/// La capa 2 es **fail-open**: si el juez no esta disponible, el nodo se escribe
/// igual y solo la capa 1 (determinista) ha actuado. Estos numeros son la unica
/// prueba observable de que la capa 2 esta viva o muerta.
///
/// Funcion aparte para poder probarla sin montar el handler.
pub fn write_gate_stats_json() -> serde_json::Value {
    use crate::security::write_gate::{
        judge_answered_count, judge_deterministic_count, judge_last_answered_unix,
        judge_marked_review_count, judge_quarantined_count, judge_skipped_sentinel_count,
        judge_spawn_count, judge_unavailable_count, LAYER2_POLICY,
    };
    // SEG-ASI06-G1 (T8691): resultado aplicado; solo suman los UPDATE con filas > 0.
    // G3: last_answered_unix = 0 significa "el juez nunca respondió desde el arranque".
    let last_answered_unix = judge_last_answered_unix();
    let last_answered_age_s = if last_answered_unix == 0 {
        serde_json::Value::Null
    } else {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        serde_json::json!(now.saturating_sub(last_answered_unix))
    };
    serde_json::json!({
        "layer2_spawned": judge_spawn_count(),
        "layer2_answered": judge_answered_count(),
        // Oleada2-D: subconjunto de answered dado por reglas locales sin
        // modelo (interruptor: [security] deterministic_judge_fallback).
        "layer2_deterministic": judge_deterministic_count(),
        "layer2_unavailable": judge_unavailable_count(),
        // D215: cuando el centinela local responde, la capa 2 no llega a invocarse.
        "layer2_skipped_sentinel": judge_skipped_sentinel_count(),
        "layer2_in_flight": judge_spawn_count().saturating_sub(
            judge_answered_count() + judge_unavailable_count() + judge_skipped_sentinel_count()
        ),
        // SEG-ASI06-G1 (T8691): contadores de RESULTADO. Antes solo se veia que el
        // juez respondia, no que sus veredictos llegaran a marcar algun nodo.
        "layer2_quarantined": judge_quarantined_count(),
        "layer2_marked_review": judge_marked_review_count(),
        // SEG-ASI06-G2 (T8691): si hay juez de gramatica configurado en disco
        // (modelo presente + enabled/mode). Distingue "no configurado" de "fallo".
        "layer2_configured": crate::security::grammar_judge::is_configured(),
        // SEG-ASI06-G3/G4 (T8691): cuando respondio el juez por ultima vez y edad.
        "layer2_last_answered_unix": last_answered_unix,
        "layer2_last_answered_age_s": last_answered_age_s,
        "invariant": "layer2_spawned == layer2_answered + layer2_unavailable + layer2_skipped_sentinel + en_vuelo",
        // V-06 (T4849): constante de diseno, no medida. Quien quiera saber si la capa 2
        // guarda mire `layer2_unavailable` y `layer2_policy`.
        // SEG-ASI06: la política declarada viene de la constante nombrada, no de un literal.
        "layer2_fails_open": LAYER2_POLICY == "fail_open",
        "layer2_policy": LAYER2_POLICY,
        "note": "layer 2 is fail-open BY DESIGN: when no judge is available (llama.cpp judge off and [security] deterministic_judge_fallback=false) the node is written anyway and only layer 1 applied; layer2_deterministic counts answers from the local deterministic judge (subset of layer2_answered). In mode=observe layer 2 does not guard by design and /health shows it; layer2_unavailable > 0 means it was ASKED and could not answer; layer2_skipped_sentinel counts the times the local sentinel answered first, so spawned - answered - unavailable is NOT a hung judge. SEG-ASI06-G1G4: layer2_quarantined and layer2_marked_review count UPDATEs that actually changed rows (rows > 0) from the grammar judge or the sentinel in enforce mode; layer2_configured reports whether a grammar judge is configured on disk; layer2_last_answered_unix (0 = never) and layer2_last_answered_age_s (null = never) show the last grammar-judge answer and its age, all counters are process-lifetime and reset on restart.",
    })
}

#[derive(serde::Deserialize)]
pub struct SentinelModePayload {
    pub mode: String,
}

/// `POST /api/v1/security/sentinel/mode` — cambia el modo en caliente.
/// Misma clase de auth que las rutas de config (ver `operator_class_required`).
pub async fn set_sentinel_mode_handler(
    axum::Json(p): axum::Json<SentinelModePayload>,
) -> impl axum::response::IntoResponse {
    let raw = p.mode.trim().to_ascii_lowercase();
    let mode = match raw.as_str() {
        "off" => SentinelMode::Off,
        "observe" => SentinelMode::Observe,
        "enforce" => SentinelMode::Enforce,
        _ => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({
                    "ok": false,
                    "error": "mode inválido: usa off|observe|enforce",
                })),
            );
        }
    };
    let previous = sentinel::set_mode(mode);
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({
            "ok": true,
            "previous": previous.as_str(),
            "mode": mode.as_str(),
            "state": sentinel::health_json(),
        })),
    )
}

#[cfg(test)]
mod tests_write_gate_stats {
    use super::*;

    /// D-134: el JSON tiene las cuatro claves y la nota dice lo unico que importa:
    /// que la capa 2 falla abierto. Sin esto, `judge_unavailable_count` seguia sin
    /// leerse en ningun sitio (era un contador decorativo).
    #[test]
    fn d134_el_json_del_write_gate_lleva_los_contadores_y_avisa() {
        let v = write_gate_stats_json();
        for clave in ["layer2_spawned", "layer2_answered", "layer2_unavailable"] {
            assert!(v.get(clave).is_some(), "falta {clave} en {v}");
        }
        assert_eq!(v.get("layer2_fails_open"), Some(&serde_json::json!(true)));
        assert_eq!(v.get("layer2_policy"), Some(&serde_json::json!("fail_open")));
        // SEG-ASI06: el JSON declara la misma constante nombrada que el módulo.
        assert_eq!(
            v.get("layer2_policy"),
            Some(&serde_json::json!(crate::security::write_gate::LAYER2_POLICY))
        );
        let nota = v.get("note").and_then(|n| n.as_str()).unwrap_or("");
        assert!(nota.contains("BY DESIGN"), "la nota debe decir que el fail-open es de diseno: {nota}");
        assert!(nota.contains("observe"), "y nombrar el modo observe: {nota}");
        let nota = v.get("note").and_then(|n| n.as_str()).unwrap_or_default();
        assert!(nota.contains("fail-open"), "{nota}");
        assert!(nota.contains("layer 1"), "{nota}");
    }

    /// SEG-ASI06-G1G4 (T8691): el JSON expone resultado (quarantined/marked_review),
    /// configured, last_answered y edad, sin cambiar la politica fail-open.
    /// Sin las claves nuevas este test falla.
    #[test]
    fn seg_asi06_g1g4_el_json_expone_resultado_configured_y_edad() {
        let v = write_gate_stats_json();
        assert_eq!(
            v.get("layer2_quarantined").and_then(|x| x.as_u64()),
            Some(crate::security::write_gate::judge_quarantined_count()),
            "falta layer2_quarantined o no refleja el contador: {v}"
        );
        assert_eq!(
            v.get("layer2_marked_review").and_then(|x| x.as_u64()),
            Some(crate::security::write_gate::judge_marked_review_count()),
            "falta layer2_marked_review o no refleja el contador: {v}"
        );
        assert!(
            v.get("layer2_configured").is_some_and(|x| x.is_boolean()),
            "falta layer2_configured booleano: {v}"
        );
        let last = v.get("layer2_last_answered_unix").and_then(|x| x.as_u64());
        assert!(last.is_some(), "falta layer2_last_answered_unix numerico: {v}");
        let age = v.get("layer2_last_answered_age_s");
        assert!(age.is_some(), "falta layer2_last_answered_age_s: {v}");
        if last == Some(0) {
            assert!(age.is_some_and(|a| a.is_null()), "sin respuesta la edad debe ser null: {v}");
        } else {
            assert!(age.is_some_and(|a| a.is_u64()), "con respuesta la edad debe ser numerica: {v}");
        }
        // La politica no se toca (fail-open por diseno).
        assert_eq!(v.get("layer2_policy"), Some(&serde_json::json!("fail_open")));
        assert_eq!(v.get("layer2_fails_open"), Some(&serde_json::json!(true)));
        let nota = v.get("note").and_then(|n| n.as_str()).unwrap_or("");
        for clave in ["layer2_quarantined", "layer2_marked_review", "layer2_configured", "layer2_last_answered"] {
            assert!(nota.contains(clave), "la nota debe explicar {clave}: {nota}");
        }
    }

    /// H1 de Hermes (D215): borrar las DOS llamadas de producción dejaba el test del JSON
    /// en verde. Pin sobre la región de producción (antes de `mod tests`).
    #[test]
    fn d215_los_dos_retornos_que_esquivan_la_capa2_anotan_el_esquivado() {
        const SRC: &str = include_str!("../../../security/write_gate.rs");
        let corte = SRC.find("mod tests").unwrap_or(SRC.len());
        let veces = SRC[..corte].matches("note_skipped_sentinel();").count();
        assert_eq!(veces, 2, "los dos retornos que esquivan la capa 2 tienen que anotarlo");
    }
}
