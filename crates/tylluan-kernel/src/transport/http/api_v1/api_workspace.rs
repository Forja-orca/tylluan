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

fn open_store() -> Result<WorkspaceStore, (StatusCode, Json<Value>)> {
    WorkspaceStore::open_default()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &format!("workspace db: {e:#}")))
}

fn internal(e: anyhow::Error) -> (StatusCode, Json<Value>) {
    err(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}"))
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
