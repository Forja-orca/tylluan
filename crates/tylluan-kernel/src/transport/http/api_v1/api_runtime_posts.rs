//! RUNTIME-CARDS pieza 1 (orden de Jose 13-dic-2026): puestos del flujo.
//! Contrato FIJO PLAN_RUNTIME_CARDS.md: GET posts, PUT assign. 1 card por
//! puesto; asignar una card la MUEVE (queda en 0..1 puesto). Sin tool MCP nueva.
//! NOTA: el nombre `api_runtime` ya estaba TOMADO por la vista REST del
//! TaskRegistry (T-DSH-140/U25); los puestos viven aqui (api_runtime_posts).

use axum::{Json, extract::{Path, State}, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::transport::http::HttpState;

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// GET /api/v1/runtime/posts -> [{post_id, kind, label, card_id|null}]
/// kind: TL|operario|worker|barredor|revisor|... (seed idempotente de los 5 base).
pub async fn posts_handler(State(state): State<Arc<HttpState>>) -> axum::response::Response {
    if let Err(e) = state.agent_cards.seed_posts_if_empty(now_unix()) {
        return {
        tracing::error!("runtime-posts internal error: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
    };
    }
    match state.agent_cards.list_posts() {
        Ok(posts) => {
            let items: Vec<serde_json::Value> = posts
                .into_iter()
                .map(|(post_id, kind, label, card_id)| {
                    json!({"post_id": post_id, "kind": kind, "label": label, "card_id": card_id})
                })
                .collect();
            (StatusCode::OK, Json(items)).into_response()
        }
        Err(e) => {
        tracing::error!("runtime-posts internal error: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
    },
    }
}

#[derive(Deserialize)]
pub struct AssignPostRequest {
    pub card_id: Option<String>,
}

/// PUT /api/v1/runtime/posts/{post_id} {card_id|null}.
/// 404 puesto o card desconocidos; mover implicito si la card estaba en otro.
pub async fn assign_post_handler(
    State(state): State<Arc<HttpState>>,
    Path(post_id): Path<String>,
    Json(req): Json<AssignPostRequest>,
) -> axum::response::Response {
    // F4 (deep2): asignar puestos del flujo es gestion de clase operador.
    let caller = super::api_agent_cards::caller_identity();
    if !caller.is_operator {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "only operator class can assign runtime posts"}))).into_response();
    }
    let known_post = matches!(state.agent_cards.post_exists(&post_id), Ok(true));
    if !known_post {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "post not found"}))).into_response();
    }
    if let Some(cid) = &req.card_id {
        let known_card = matches!(state.agent_cards.get(cid), Ok(Some(_)));
        if !known_card {
            return (StatusCode::NOT_FOUND, Json(json!({"error": "card not found"}))).into_response();
        }
    }
    match state.agent_cards.assign_post(&post_id, req.card_id.as_deref()) {
        Ok(()) => (StatusCode::OK, Json(json!({
            "post_id": post_id,
            "card_id": req.card_id,
        }))).into_response(),
        Err(e) => {
        tracing::error!("runtime-posts internal error: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
    },
    }
}
