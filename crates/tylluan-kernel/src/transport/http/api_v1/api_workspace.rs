//! M04/F9-2 primer incremento (ADR-026 §3.3): REST de SOLO LECTURA del broker
//! de espacio de trabajo, sobre el `WorkspaceStore` ya en main (F9-0/F9-1).
//!
//! - Opt-in: hasta `[workspace] enabled = true` todas responden 404 con JSON.
//! - Solo GET: claim/heartbeat/release/assign (escritura) son F9-2 posterior.
//! - Sin tool MCP nueva (CONTRACT-01 intacto).
//! - Auth: clase por defecto de /api/v1 (agent-class); no esta en
//!   `operator_class_required`, igual que el resto de GET de solo lectura.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::transport::http::HttpState;
use crate::workspace::{HEARTBEAT_MS, LEASE_MS, WorkspaceStore};

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, msg: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}

fn disabled() -> (StatusCode, Json<Value>) {
    err(
        StatusCode::NOT_FOUND,
        "workspace REST disabled: set [workspace] enabled = true in tylluan.toml",
    )
}

async fn workspace_enabled(state: &HttpState) -> bool {
    state.config.read().await.workspace.enabled
}

/// Store cacheado del broker: `init_schema` corre UNA sola vez por proceso
/// (F9-2-NITS nit 1), no en cada GET (contencion del bloqueo de escritura).
static STORE: std::sync::OnceLock<Arc<WorkspaceStore>> = std::sync::OnceLock::new();

fn open_store() -> Result<Arc<WorkspaceStore>, (StatusCode, Json<Value>)> {
    if let Some(s) = STORE.get() {
        return Ok(s.clone());
    }
    let store = WorkspaceStore::open_default().map_err(|e| {
        tracing::error!("workspace: fallo abriendo workspace.db: {e:#}");
        err(StatusCode::INTERNAL_SERVER_ERROR, "workspace internal error")
    })?;
    Ok(STORE.get_or_init(|| Arc::new(store)).clone())
}

/// F9-2-NITS nit 2: el 500 devuelve un mensaje generico al cliente; el detalle
/// del error va solo al log.
fn internal(e: anyhow::Error) -> (StatusCode, Json<Value>) {
    tracing::error!("workspace handler: {e:#}");
    err(StatusCode::INTERNAL_SERVER_ERROR, "workspace internal error")
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub since: Option<i64>,
    pub limit: Option<i64>,
}

/// GET /api/v1/workspace/status — estado del broker (solo lectura).
pub async fn workspace_status_handler(State(state): State<Arc<HttpState>>) -> ApiResult {
    if !workspace_enabled(&state).await {
        return Err(disabled());
    }
    let store = open_store()?;
    let events = store.event_count().map_err(internal)?;
    Ok(Json(json!({
        "enabled": true,
        "lease_ms": LEASE_MS,
        "heartbeat_ms": HEARTBEAT_MS,
        "event_count": events,
    })))
}

/// GET /api/v1/workspace/tasks?status=&limit= — tareas materializadas (F9-0).
pub async fn workspace_tasks_handler(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    if !workspace_enabled(&state).await {
        return Err(disabled());
    }
    let store = open_store()?;
    let rows = store
        .list_tasks(q.status.as_deref(), q.limit.unwrap_or(100))
        .map_err(internal)?;
    Ok(Json(json!({ "tasks": rows })))
}

/// GET /api/v1/workspace/claims — reclamos activos (F9-0 `active_claims`).
pub async fn workspace_claims_handler(State(state): State<Arc<HttpState>>) -> ApiResult {
    if !workspace_enabled(&state).await {
        return Err(disabled());
    }
    let store = open_store()?;
    let rows = store.active_claims().map_err(internal)?;
    Ok(Json(json!({ "claims": rows })))
}

/// GET /api/v1/workspace/agents — agentes registrados y su ultimo latido.
pub async fn workspace_agents_handler(State(state): State<Arc<HttpState>>) -> ApiResult {
    if !workspace_enabled(&state).await {
        return Err(disabled());
    }
    let store = open_store()?;
    let rows = store.list_agents().map_err(internal)?;
    Ok(Json(json!({ "agents": rows })))
}

/// GET /api/v1/workspace/events?since=&limit= — eventos append-only recientes.
pub async fn workspace_events_handler(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    if !workspace_enabled(&state).await {
        return Err(disabled());
    }
    let store = open_store()?;
    let rows = store
        .list_events(q.since.unwrap_or(0), q.limit.unwrap_or(100))
        .map_err(internal)?;
    Ok(Json(json!({ "events": rows })))
}
#[cfg(test)]
mod tests {
    use super::*;

    /// F9-2-NITS nit 2: el cuerpo del 500 no debe filtrar el detalle interno al
    /// cliente (antes del fix devuelve `{e:#}` completo -> este test falla).
    #[test]
    fn nit2_el_500_no_filtra_detalle_al_cliente() {
        let (status, Json(body)) = internal(anyhow::anyhow!("detalle-secreto path=D:/x/y"));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let s = body.to_string();
        assert!(!s.contains("detalle-secreto"), "nit2: el 500 filtra el detalle: {s}");
        assert!(!s.contains("D:/x/y"), "nit2: el 500 filtra la ruta: {s}");
        assert!(s.contains("internal"), "debe llevar mensaje generico: {s}");
    }
}
