use axum::{Json, extract::State, response::IntoResponse};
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
/// Resolved-feedback threshold (ADR-011).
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


// ---------------------------------------------------------------------------
// Oleada 4 E/F/G: shell de defensa (canarios/espejismo, perimetro, equipo).
// La identidad de quien reporta/reclama sale del Principal autenticado,
// nunca del payload. El texto de un reporte es dato, no ordenes.
// ---------------------------------------------------------------------------

fn defense_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn defense_shell(
    state: &Arc<HttpState>,
) -> std::sync::MutexGuard<'static, crate::security::defense_shell::DefenseShell> {
    let cfg = state.config.read().await.defense.clone();
    crate::security::defense_shell::global(
        &cfg,
        state.auth_token.as_deref(), // sin token: clave aleatoria persistente, nunca constante (J)
    )
}

/// Oleada 5-G (residual A-1): defensa en profundidad en el handler.
/// La clase de ruta ya es `HumanOperator`, pero el handler repite la
/// exigencia con el principal completo (contexto incluido): el
/// dev-bypass y el agente stdio son clase operador para ACL y aun
/// asi NO son el operador humano que libera/confirma/repara/exporta.
fn human_operator_err(accion: &str) -> Option<(axum::http::StatusCode, Json<serde_json::Value>)> {
    let principal = crate::transport::http::auth::Principal::capture();
    if principal.is_human_operator() {
        None
    } else {
        Some(defense_err(format!(
            "solo el operador humano (token maestro o sesion de panel) {accion}; el dev-bypass y el agente stdio son agentes, no el operador"
        )))
    }
}

fn defense_err(msg: String) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    (
        axum::http::StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "ok": false, "error": msg })),
    )
}

pub async fn defense_status_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    let mut shell = defense_shell(&state).await;
    Json(serde_json::json!({ "ok": true, "defense": shell.status(defense_now()) }))
}

pub async fn defense_event_handler(
    State(state): State<Arc<HttpState>>,
    Json(ev): Json<crate::security::defense_shell::PassiveEvent>,
) -> impl axum::response::IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    // Fuente fijada por el canal autenticado: el `source` del payload se
    // ignora. Un agente declarado no puede fabricar operator/guardian.
    let channel = if principal.is_operator() {
        crate::security::defense_shell::Channel::Operator
    } else {
        crate::security::defense_shell::Channel::Agent {
            reporter: principal.origin_id(),
            credential: principal.principal_key.clone()
                .unwrap_or_else(|| principal.origin_id()),
        }
    };
    let mut shell = defense_shell(&state).await;
    let outcome = shell.observe(&ev, &channel, defense_now());
    Json(serde_json::json!({ "ok": true, "outcome": outcome }))
}

pub async fn defense_inbox_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let mut shell = defense_shell(&state).await;
    match shell.inbox(&principal.origin_id(), defense_now()) {
        Ok(tasks) => (axum::http::StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "tasks": tasks }))),
        Err(e) => defense_err(e),
    }
}

#[derive(serde::Deserialize)]
pub struct DefenseTaskPayload {
    pub incident_id: String,
    pub role: crate::security::defense_shell::Role,
}

pub async fn defense_ack_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<DefenseTaskPayload>,
) -> impl axum::response::IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let mut shell = defense_shell(&state).await;
    match shell.ack(&principal.origin_id(), &p.incident_id, p.role, defense_now()) {
        Ok(()) => (axum::http::StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => defense_err(e),
    }
}

pub async fn defense_claim_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<DefenseTaskPayload>,
) -> impl axum::response::IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let mut shell = defense_shell(&state).await;
    match shell.claim(&principal.origin_id(), &p.incident_id, p.role, defense_now()) {
        Ok(()) => (axum::http::StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => defense_err(e),
    }
}

/// Lista de incidentes del operador: descubrir el id y liberar sin que
/// un agente se lo pase. Solo operador (clase de ruta + handler).
pub async fn defense_incidents_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.is_operator() {
        return (axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": "solo el operador lista incidentes" })));
    }
    let mut shell = defense_shell(&state).await;
    (axum::http::StatusCode::OK, Json(serde_json::json!({
        "ok": true,
        "incidents": shell.operator_incidents(defense_now()),
        "alerts": shell.operator_alerts(),
    })))
}

#[derive(serde::Deserialize)]
pub struct DefenseAlertAckPayload {
    pub incident_id: String,
}

pub async fn defense_alert_ack_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<DefenseAlertAckPayload>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("confirma avisos") {
        return err;
    }
    let mut shell = defense_shell(&state).await;
    let acked = shell.ack_operator_alert(&p.incident_id);
    (axum::http::StatusCode::OK, Json(serde_json::json!({ "ok": true, "acked": acked })))
}

#[derive(serde::Deserialize)]
pub struct DefenseReleasePayload {
    pub incident_id: String,
    #[serde(default)]
    pub falso_positivo: bool,
}

/// Solo operador humano (clase HumanOperator + handler, oleada 5-G).
pub async fn defense_release_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<DefenseReleasePayload>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("libera una contencion") {
        return err;
    }
    let mut shell = defense_shell(&state).await;
    match shell.operator_release(&p.incident_id, p.falso_positivo, defense_now()) {
        Ok(()) => (axum::http::StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => defense_err(e),
    }
}

/// Oleada 5 D: probar el canal externo de aviso (solo operador humano).
/// Envía un payload sintético marcado como prueba por la misma guardia
/// SSRF y devuelve el resultado real; la URL y el secreto no salen.
pub async fn defense_webhook_test_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("prueba el aviso externo") {
        return err;
    }
    let cfg = state.config.read().await.defense.clone();
    let payload = serde_json::json!({
        "tipo": "tylluan-incidente-prueba",
        "incident_id": "prueba-operador",
        "severidad": "info",
        "confianza": "low",
        "estado": "open",
        "abierto_en": defense_now(),
        "detalle": "Prueba pedida por el operador desde el panel; no es un incidente real.",
    });
    match crate::security::defense_webhook::send_now(&cfg, &payload).await {
        Ok(status) => (axum::http::StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "envio": status }))),
        Err(e) => (axum::http::StatusCode::OK,
            Json(serde_json::json!({ "ok": false, "error": e }))),
    }
}

#[derive(serde::Deserialize)]
pub struct DefenseQuarantinePayload {
    #[serde(default)]
    pub incident_id: Option<String>,
    #[serde(default)]
    pub canario_hash: Option<String>,
}

/// K residual: levantar la cuarentena de un canario (solo operador humano).
/// Antes un falso positivo apagaba el canario para siempre.
pub async fn defense_quarantine_lift_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<DefenseQuarantinePayload>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("levanta la cuarentena de un canario") {
        return err;
    }
    let mut shell = defense_shell(&state).await;
    match shell.operator_lift_quarantine(
        p.incident_id.as_deref(), p.canario_hash.as_deref())
    {
        Ok(lifted) => (axum::http::StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "levantada": lifted }))),
        Err(e) => defense_err(e),
    }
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

// ---------------------------------------------------------------------------
// Oleada 5 bloque B: vigia firmado del guardian (hueco 3). Solo operador
// (clase de ruta Operator): la exportacion lleva el detalle de hallazgos.
// ---------------------------------------------------------------------------

fn guardian_watch_key(state: &Arc<HttpState>) -> [u8; 32] {
    let dir = crate::config::data_dir();
    let installation =
        crate::security::defense_shell::resolve_key(state.auth_token.as_deref(), &dir);
    crate::security::guardian_watch::watch_key(&installation)
}


/// Estado llano del vigia (correccion F, M-5): `ok` solo es `true`
/// con exportacion presente, firma valida y sin hallazgos. Sin
/// exportacion (ciclo nunca corrido, escritura fallida o vigia
/// apagado) es `ok: false` con estado `sin-exportacion` nombrado:
/// ningun panel ni automatizacion debe leer verde sin verificacion.
fn guardian_watch_status_json(
    verdict: Option<&crate::security::guardian_watch::VerifyVerdict>,
    vigia_plain: String,
    autocuracion_plain: String,
    ultimo_ciclo: serde_json::Value,
) -> serde_json::Value {
    let (estado, verificado, detalle) = match verdict {
        None => (
            "sin-exportacion".to_string(),
            false,
            "No hay exportacion firmada en disco: el vigia aun no ha corrido un ciclo, la escritura fallo o esta apagado. Sin exportacion no hay verificacion que dar por buena.".to_string(),
        ),
        Some(v) if !v.valida => (v.estado.clone(), false, v.plain.clone()),
        Some(v) => (v.estado.clone(), true, v.plain.clone()),
    };
    let ok = verificado && estado == "sin-hallazgos";
    serde_json::json!({
        "ok": ok,
        "estado": estado,
        "verificado": verificado,
        "detalle": detalle,
        "vigia": vigia_plain,
        "autocuracion": autocuracion_plain,
        "ultimo_ciclo": ultimo_ciclo,
        "exportacion_en_disco": verdict,
    })
}

/// Estado del vigia: modo llano, ultimo ciclo asincrono y veredicto
/// sobre el fichero exportado tal cual esta ahora en disco.
pub async fn guardian_watch_status_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    let cfg = state.config.read().await.security.guardian_watch.clone();
    let key = guardian_watch_key(&state);
    let verdict = tokio::task::spawn_blocking(move || {
        let path = crate::security::guardian_watch::export_path(&crate::config::data_dir());
        match std::fs::read(&path) {
            Ok(bytes) => Some(crate::security::guardian_watch::verify_export_bytes(&bytes, &key)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(crate::security::guardian_watch::VerifyVerdict {
                valida: false,
                estado: "hallazgo".into(),
                plain: format!("La exportacion existe pero no se puede leer ({e}): sospechosa, nunca buena."),
                generated_at_unix: None,
            }),
        }
    })
    .await
    .ok()
    .flatten();
    let mode = crate::security::guardian_watch::vigia_mode(&cfg.vigia_firmado);
    Json(guardian_watch_status_json(
        verdict.as_ref(),
        mode.plain(&cfg.vigia_firmado),
        crate::security::guardian_watch::heal_mode(&cfg.autocuracion)
            .plain(&cfg.autocuracion),
        serde_json::to_value(crate::security::guardian_watch::last_cycle())
            .unwrap_or(serde_json::Value::Null),
    ))
}

/// Exportacion firmada para el operador: corre un ciclo (verifica la
/// anterior antes de regenerar). Si la anterior no verifica, 409 con
/// el hallazgo en llano y la evidencia intacta: nunca se sirve como
/// buena ni se pisa.
pub async fn guardian_export_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("exporta el guardian") {
        return err.into_response();
    }
    let cfg = state.config.read().await.clone();
    let token = state.auth_token.clone();
    let result = tokio::task::spawn_blocking(move || {
        let dir = crate::config::data_dir();
        let installation =
            crate::security::defense_shell::resolve_key(token.as_deref(), &dir);
        let now = chrono::Utc::now().timestamp();
        let cycle = crate::security::guardian_watch::watch_cycle(
            &dir,
            &crate::transport::server::handler_do::audit::guild_audit_db_path(),
            Some(&cfg),
            &installation,
            now,
        );
        crate::security::guardian_watch::record_cycle(cycle.clone());
        let envelope = if cycle.exportada {
            std::fs::read(crate::security::guardian_watch::export_path(&dir))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        } else {
            None
        };
        (cycle, envelope)
    })
    .await;
    match result {
        Ok((cycle, Some(envelope))) => {
            // `ok` = sin hallazgos, no solo "se exporto": el estado
            // firmado va nombrado y `exportada` dice lo otro.
            let estado = envelope
                .get("export")
                .and_then(|e| e.get("estado"))
                .and_then(|e| e.as_str())
                .unwrap_or("sin-estado")
                .to_string();
            Json(serde_json::json!({
                "ok": estado == "sin-hallazgos",
                "exportada": true,
                "estado": estado,
                "ciclo": cycle,
                "sobre_firmado": envelope,
            }))
            .into_response()
        }
        Ok((cycle, None)) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({ "ok": false, "ciclo": cycle })),
        )
            .into_response(),
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "ok": false,
                "error": format!("el vigia no pudo correr: {e}; no se finge verificacion"),
            })),
        )
            .into_response(),
    }
}

/// Verifica una copia de la exportacion que trae el operador (p. ej.
/// guardada fuera de la maquina): firma invalida = hallazgo, nunca verde.
pub async fn guardian_export_verify_handler(
    State(state): State<Arc<HttpState>>,
    body: axum::body::Bytes,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("verifica la exportacion del guardian") {
        return err.into_response();
    }
    let key = guardian_watch_key(&state);
    let verdict = crate::security::guardian_watch::verify_export_bytes(&body, &key);
    let status = if verdict.valida {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::CONFLICT
    };
    (status, Json(serde_json::json!({ "ok": verdict.valida, "veredicto": verdict }))).into_response()
}

// ---------------------------------------------------------------------------
// Oleada 5 bloque B: autocuracion acotada (hueco 4). Solo operador.
// ---------------------------------------------------------------------------

/// Candidatos de la lista blanca ahora mismo + lo excluido y por que.
pub async fn guardian_heal_status_handler(
    State(state): State<Arc<HttpState>>,
) -> impl axum::response::IntoResponse {
    let cfg = state.config.read().await.security.guardian_watch.clone();
    let key = guardian_watch_key(&state);
    let candidates = tokio::task::spawn_blocking(move || {
        crate::security::guardian_watch::heal_candidates(&crate::config::data_dir(), &key)
    })
    .await
    .unwrap_or_default();
    Json(serde_json::json!({
        "ok": true,
        "autocuracion": crate::security::guardian_watch::heal_mode(&cfg.autocuracion)
            .plain(&cfg.autocuracion),
        "candidatos": candidates,
        "excluido": crate::security::guardian_watch::HEAL_EXCLUDED_PLAIN,
    }))
}

#[derive(serde::Deserialize)]
pub struct GuardianHealApplyPayload {
    pub id: String,
    #[serde(default)]
    pub confirmar: bool,
}

/// Aplica una reparacion de la lista blanca. En modo preguntar exige
/// `confirmar: true` del operador; en apagado no repara ni confirmado.
pub async fn guardian_heal_apply_handler(
    State(state): State<Arc<HttpState>>,
    Json(p): Json<GuardianHealApplyPayload>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("aplica la autocuracion") {
        return err.into_response();
    }
    let cfg = state.config.read().await.clone();
    let token = state.auth_token.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let dir = crate::config::data_dir();
        let installation =
            crate::security::defense_shell::resolve_key(token.as_deref(), &dir);
        crate::security::guardian_watch::heal_apply(
            &dir,
            &crate::transport::server::handler_do::audit::guild_audit_db_path(),
            Some(&cfg),
            &installation,
            &p.id,
            p.confirmar,
            chrono::Utc::now().timestamp(),
        )
    })
    .await;
    match outcome {
        Ok(outcome) => {
            let status = match outcome.estado.as_str() {
                "reparado" | "propuesto" => axum::http::StatusCode::OK,
                _ => axum::http::StatusCode::CONFLICT,
            };
            (status, Json(serde_json::json!({ "ok": status == axum::http::StatusCode::OK, "resultado": outcome })))
                .into_response()
        }
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": format!("la autocuracion no pudo correr: {e}") })),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct GuardianHealRollbackPayload {
    pub snapshot: String,
}

/// Rollback exacto de una reparacion desde su snapshot.
pub async fn guardian_heal_rollback_handler(
    State(_state): State<Arc<HttpState>>,
    Json(p): Json<GuardianHealRollbackPayload>,
) -> impl axum::response::IntoResponse {
    if let Some(err) = human_operator_err("hace rollback de la autocuracion") {
        return err.into_response();
    }
    let outcome = tokio::task::spawn_blocking(move || {
        crate::security::guardian_watch::heal_rollback(
            &crate::config::data_dir(),
            &p.snapshot,
            chrono::Utc::now().timestamp(),
        )
    })
    .await;
    match outcome {
        Ok(outcome) => {
            let ok = outcome.estado == "rollback";
            let status = if ok {
                axum::http::StatusCode::OK
            } else {
                axum::http::StatusCode::CONFLICT
            };
            (status, Json(serde_json::json!({ "ok": ok, "resultado": outcome }))).into_response()
        }
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": format!("el rollback no pudo correr: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests_vigia_sin_exportacion {
    use super::guardian_watch_status_json;
    use crate::security::guardian_watch::VerifyVerdict;

    fn verdict(valida: bool, estado: &str) -> VerifyVerdict {
        VerifyVerdict {
            valida,
            estado: estado.into(),
            plain: "detalle".into(),
            generated_at_unix: Some(1),
        }
    }

    /// M-5 ataque: sin exportacion no hay verde silencioso.
    #[test]
    fn sin_exportacion_ok_false_nombrado() {
        let v = guardian_watch_status_json(None, "vigia".into(), "heal".into(),
            serde_json::Value::Null);
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["estado"], "sin-exportacion");
        assert_eq!(v["verificado"], false);
        assert!(v["detalle"].as_str().unwrap().contains("Sin exportacion"), "{v}");
    }

    /// Legitimo: firma valida y sin hallazgos = ok; con hallazgos o
    /// firma invalida, verificado/ok lo dicen sin maquillar.
    #[test]
    fn ok_solo_con_firma_valida_y_sin_hallazgos() {
        let v = guardian_watch_status_json(Some(&verdict(true, "sin-hallazgos")),
            "vigia".into(), "heal".into(), serde_json::Value::Null);
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["verificado"], true);
        let v = guardian_watch_status_json(Some(&verdict(true, "con-hallazgos")),
            "vigia".into(), "heal".into(), serde_json::Value::Null);
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["verificado"], true, "firma valida, hallazgos nombrados");
        assert_eq!(v["estado"], "con-hallazgos");
        let v = guardian_watch_status_json(Some(&verdict(false, "hallazgo")),
            "vigia".into(), "heal".into(), serde_json::Value::Null);
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["verificado"], false);
    }
}
