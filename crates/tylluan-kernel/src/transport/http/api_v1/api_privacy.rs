//! 4.3: el operador marca una memoria como privada (operator class, ver `ROUTE_CLASSES`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use std::sync::Arc;

use crate::transport::http::HttpState;

#[derive(serde::Deserialize)]
pub struct SetPrivateBody {
    /// `false` la vuelve compartida.
    #[serde(default = "yes")]
    pub private: bool,
    /// Agente que la sigue leyendo; por defecto, el que la escribio.
    #[serde(default)]
    pub owner: Option<String>,
}

fn yes() -> bool {
    true
}

/// `POST /api/v1/silva/node/{id}/private`
pub async fn silva_set_private_handler(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(body): Json<SetPrivateBody>,
) -> impl IntoResponse {
    match state.silva.set_node_private(&id, body.private, body.owner.as_deref()).await {
        Ok(Some(owner)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "id": id, "private": body.private, "owner": owner })),
        ),
        Ok(None) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "node not found" }))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))),
    }
}
