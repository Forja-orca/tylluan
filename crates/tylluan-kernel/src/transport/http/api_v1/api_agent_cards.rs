//! RUNTIME-CARDS pieza 1 (orden de Jose 13-dic-2026): HTTP de agent-cards.
//! Contrato FIJO de PLAN_RUNTIME_CARDS.md; sin tool MCP nueva (CONTRACT-01 intacto).
//! Todo autenticado por el ACL existente de /api/v1 (sin token = 401).

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::agent_cards::{EnrollError, EnrollParams, RenameError};
use crate::transport::http::HttpState;

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn internal(e: anyhow::Error) -> axum::response::Response {
    // F5 (TL/deep2): mensaje fijo al cliente; el detalle real solo al log.
    tracing::error!("agent-cards internal error: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
}

/// U-RT-ALTA (TL T7150): la identidad la fija la CREDENCIAL, nunca el header
/// X-Agent-Id (que lo pone el cliente). `current_bound_agent_id` y
/// `current_acl_role` son los task-locals que rellena bearer_auth_middleware.
/// is_operator = rol admin (el rol de clase operador de la flota).
pub(crate) struct CallerIdentity {
    pub bound_agent_id: String,
    pub is_operator: bool,
}

pub(crate) fn caller_identity() -> CallerIdentity {
    let bound = crate::transport::http::auth::current_bound_agent_id().unwrap_or_default();
    // Pentest A: operador es la credencial maestra/dev/interna, no el
    // rol admin a secas.
    let is_operator = crate::transport::http::auth::Principal::capture().is_operator();
    CallerIdentity { bound_agent_id: bound, is_operator }
}

/// Escritura sin identidad ACL y sin ser operador => 401 (sin fallback, T7150).
fn require_write_identity(caller: &CallerIdentity) -> Option<axum::response::Response> {
    if caller.bound_agent_id.is_empty() && !caller.is_operator {
        return Some((
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "this token has no ACL agent identity for card writes"})),
        )
            .into_response());
    }
    None
}
/// LIMITES de entrada (TL R3): longitud y sin caracteres de control.
/// `allow_empty` = true para campos opcionales (context.where/intent).
fn valid_field(s: &str, max: usize, allow_empty: bool) -> bool {
    if !allow_empty && s.trim().is_empty() {
        return false;
    }
    s.chars().count() <= max && !s.chars().any(|c| c.is_control())
}

fn not_found() -> axum::response::Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "card not found"}))).into_response()
}

/// T2 (U-AUD-ADVERSARIAL): la LECTURA tambien es por dueño. Un agente solo ve
/// SUS cards; el operador (master/dev/interno) conserva la vision de flota que
/// usa el dashboard (dashboard/src/components/runtime/RuntimeTab.tsx:94).
/// Sin identidad ACL (token de agente sin binding) no hay cards: nada.
fn card_visible_to(owner_agent_id: &str, caller: &CallerIdentity) -> bool {
    if caller.is_operator {
        return true;
    }
    !caller.bound_agent_id.is_empty() && owner_agent_id == caller.bound_agent_id
}

#[derive(Deserialize)]
pub struct EnrollRequest {
    pub harness: String,
    pub name: String,
    /// Opcional y aditivo (no cambia el contrato): si viene, el agente queda
    /// ligado a la card y sus sesiones se apuntan solas al conectar.
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub context: EnrollContext,
}

#[derive(Deserialize, Default)]
pub struct EnrollContext {
    #[serde(rename = "where", default)]
    pub where_: String,
    #[serde(default)]
    pub intent: String,
}

/// POST /api/v1/agent-cards/enroll {harness, name, context:{where, intent}}
/// -> {card_id, created}. Idempotente: mismo arnes+nombre = misma card.
pub async fn enroll_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<EnrollRequest>,
) -> axum::response::Response {
    // LIMITES de entrada (TL R3): harness<=40, name<=80, context<=500, sin control.
    if !valid_field(&req.harness, 40, false)
        || !valid_field(&req.name, 80, false)
        || !valid_field(&req.context.where_, 500, true)
        || !valid_field(&req.context.intent, 500, true)
    {
        return (StatusCode::BAD_REQUEST, Json(json!({
            "error": "invalid field: harness<=40, name<=80, context<=500, no control characters"
        }))).into_response();
    }
    let caller = caller_identity();
    if let Some(denied) = require_write_identity(&caller) {
        return denied;
    }
    // T7150 (1): agent_id en el body solo para clase operador; un token de
    // agente no puede elegir otro agent_id (403).
    if req.agent_id.is_some() && !caller.is_operator {
        return (StatusCode::FORBIDDEN, Json(json!({
            "error": "only operator class can attach another agent_id"
        }))).into_response();
    }
    // El duenio es la identidad del token. TL T7216: el operador sin binding NO
    // crea cards con owner vacio nuevas: owner = agent_id declarado o "operator".
    let owner = if !caller.bound_agent_id.is_empty() {
        caller.bound_agent_id.clone()
    } else {
        req.agent_id.clone().unwrap_or_else(|| "operator".to_string())
    };
    match state.agent_cards.enroll(EnrollParams {
        harness: &req.harness,
        name: &req.name,
        context_where: &req.context.where_,
        context_intent: &req.context.intent,
        owner_agent_id: &owner,
        is_operator: caller.is_operator,
        now_unix: now_unix(),
    }) {
        Ok(out) => {
            let attach = req
                .agent_id
                .clone()
                .or_else(|| if owner.is_empty() { None } else { Some(owner.clone()) });
            if let Some(agent_id) = attach
                && !agent_id.trim().is_empty()
            {
                // T1 (U-AUD-ADVERSARIAL): si el enlace agente->card NO se puede
                // persistir, el alta NO puede responder 200. Antes el error se
                // descartaba con `let _ =` y la card quedaba sin agente con un
                // "ok" falso: el agente perderia sus sesiones para siempre.
                if let Err(e) = state.agent_cards.attach_agent(&out.card_id, &agent_id, now_unix()) {
                    return internal(anyhow::anyhow!("attach_agent failed for card {}: {e}", out.card_id));
                }
            }
            (StatusCode::OK, Json(json!({
                "card_id": out.card_id,
                "created": out.created,
            }))).into_response()
        }
        Err(EnrollError::Forbidden) => (StatusCode::FORBIDDEN, Json(json!({
            "error": "this card belongs to another owner"
        }))).into_response(),
        Err(EnrollError::Internal(e)) => internal(e),
    }
}
/// GET /api/v1/agent-cards -> [{card_id, harness, name, born_at, last_seen,
/// sessions_count, post_id|null, birth_node_id|null}]
pub async fn list_handler(State(state): State<Arc<HttpState>>) -> axum::response::Response {
    let caller = caller_identity();
    match state.agent_cards.list() {
        // T2: el listado de un agente se filtra por dueño (el operador ve todo).
        Ok(cards) => {
            let cards: Vec<crate::agent_cards::CardSummary> = cards
                .into_iter()
                .filter(|c| card_visible_to(&c.owner_agent_id, &caller))
                .collect();
            (StatusCode::OK, Json(cards)).into_response()
        }
        Err(e) => internal(e),
    }
}

/// Conteo REAL de nodos de la card por SQL (json_extract sobre metadata), sin
/// cargar el grafo. El enlace nodo->card va por los agent_ids attached.
/// Punto de acoplamiento con la pieza 2 (deep2): si esa pieza define un enlace
/// mas directo (columna dedicada), esta funcion se alinea en revision.
/// Conteo REAL de nodos de la card por SQL, con la MISMA subconsulta que la
/// pieza 2 (deep2, runtime_nodes_for_card): author IN (agent_ids con sesion).
async fn nodes_count_for_card(state: &HttpState, card_id: &str) -> Option<u64> {
    let conn = state.silva.conn.lock().await;
    conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE author IN (SELECT agent_id FROM agent_card_sessions WHERE card_id = ?1)",
        [card_id],
        |row| row.get::<_, i64>(0),
    )
    .ok()
    .map(|n| n.max(0) as u64)
}
/// GET /api/v1/agent-cards/{card_id} -> detalle + sessions[] + memory.nodes_count.
pub async fn get_handler(
    State(state): State<Arc<HttpState>>,
    Path(card_id): Path<String>,
) -> axum::response::Response {
    let detail = match state.agent_cards.get(&card_id) {
        Ok(d) => d,
        Err(e) => return internal(e),
    };
    let Some(d) = detail else {
        return not_found();
    };
    // T2: card de otro dueño = 404 (no se confirma ni la existencia).
    let caller = caller_identity();
    if !card_visible_to(&d.summary.owner_agent_id, &caller) {
        return not_found();
    }
    let nodes_count = nodes_count_for_card(&state, &card_id).await.unwrap_or(0);
    let mut body = match serde_json::to_value(&d) {
        Ok(v) => v,
        Err(e) => return internal(anyhow::anyhow!(e)),
    };
    body["memory"] = json!({"nodes_count": nodes_count});
    (StatusCode::OK, Json(body)).into_response()
}

#[derive(Deserialize)]
pub struct PatchCardRequest {
    pub name: String,
}

/// PATCH /api/v1/agent-cards/{card_id} {name} — renombrado explicito que
/// CONSERVA card_id. 409 si el nombre choca con otra card del mismo arnes.
pub async fn patch_card_handler(
    State(state): State<Arc<HttpState>>,
    Path(card_id): Path<String>,
    Json(req): Json<PatchCardRequest>,
) -> axum::response::Response {
    let caller = caller_identity();
    if let Some(denied) = require_write_identity(&caller) {
        return denied;
    }
    // LIMITES de entrada (TL R3) tambien para el renombrado.
    if !valid_field(&req.name, 80, false) {
        return (StatusCode::BAD_REQUEST, Json(json!({
            "error": "invalid name: <=80 chars, no control characters"
        }))).into_response();
    }
    match state.agent_cards.rename(&card_id, &req.name, &caller.bound_agent_id, caller.is_operator, now_unix()) {
        Ok(()) => (StatusCode::OK, Json(json!({
            "card_id": card_id,
            "renamed": true,
        }))).into_response(),
        Err(RenameError::Forbidden) => (StatusCode::FORBIDDEN, Json(json!({
            "error": "only the owner can rename this card"
        }))).into_response(),
        Err(RenameError::NotFound) => not_found(),
        Err(RenameError::BadName) => (StatusCode::BAD_REQUEST, Json(json!({
            "error": "name must not be empty"
        }))).into_response(),
        Err(RenameError::Collision) => (StatusCode::CONFLICT, Json(json!({
            "error": "another card with the same harness+name already exists"
        }))).into_response(),
    }
}

#[derive(Deserialize)]
pub struct NodesQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// GET /api/v1/agent-cards/{card_id}/nodes?limit&offset
/// -> [{id, kind, label, weight}] — nodos reales de la card por SQL.
pub async fn card_nodes_handler(
    State(state): State<Arc<HttpState>>,
    Path(card_id): Path<String>,
    Query(q): Query<NodesQuery>,
) -> axum::response::Response {
    let limit = q.limit.unwrap_or(50).clamp(1, 500) as u32;
    let offset = q.offset.unwrap_or(0).max(0) as u32;
    // 404 si la card no existe (decision de deep2, alineada): array si existe.
    // T2: y 404 tambien si la card es de otro dueño (no se filtran nodos ajenos).
    let caller = caller_identity();
    match state.agent_cards.get(&card_id) {
        Ok(Some(d)) => {
            if !card_visible_to(&d.summary.owner_agent_id, &caller) {
                return not_found();
            }
        }
        Ok(None) => return not_found(),
        Err(e) => return internal(e),
    }
    // DEDUP (TL R3): la consulta ya existe en main con tests (silva/runtime_nodes.rs).
    match state.silva.runtime_nodes_for_card(&card_id, limit, offset).await {
        Ok(nodes) => (StatusCode::OK, Json(nodes)).into_response(),
        Err(e) => internal(e),
    }
}
