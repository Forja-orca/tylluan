//! RUNTIME-CARDS pieza 1 (orden de Jose 13-dic-2026): puestos del flujo.
//! GET posts, PUT assign. 1 card por puesto; una card puede ocupar
//! varios puestos. Sin tool MCP nueva.
//! NOTA: el nombre `api_runtime` ya estaba TOMADO por la vista REST del
//! TaskRegistry (T-DSH-140/U25); los puestos viven aqui (api_runtime_posts).

use axum::{Json, extract::{Path, State}, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::transport::http::HttpState;

/// GET /api/v1/runtime/posts -> [{post_id, kind, label, card_id|null}]
/// kind: TL|operario|worker|barredor|revisor|... (seed idempotente de los 5 base).
pub async fn posts_handler(State(state): State<Arc<HttpState>>) -> axum::response::Response {
    match state.agent_cards.list_posts() {
        Ok(posts) => {
            let items: Vec<serde_json::Value> = posts
                .into_iter()
                .map(|p| json!({
                    "post_id": p.post_id, "kind": p.kind, "label": p.label,
                    "card_id": p.card_id, "connected_agent_id": p.card_id,
                    "version": p.version,
                }))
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
#[serde(deny_unknown_fields)]
pub struct AssignPostRequest {
    /// Alias historico; en rutas nuevas manda `connected_agent_id`.
    #[serde(default)]
    pub card_id: Option<String>,
    #[serde(default)]
    pub connected_agent_id: Option<String>,
}

/// PUT /api/v1/runtime/posts/{post_id} {card_id|null}.
/// 404 puesto o card desconocidos; mover implicito si la card estaba en otro.
pub async fn assign_post_handler(
    State(state): State<Arc<HttpState>>,
    Path(post_id): Path<String>,
    Json(req): Json<AssignPostRequest>,
) -> axum::response::Response {
    // Asignar puestos es solo del operador humano; dev-bypass e interno
    // no bastan aunque la ruta sea clase Operador.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.is_human_operator() {
        return (StatusCode::FORBIDDEN, Json(json!({"error": {"code": "operator_only",
            "message": "Solo el operador humano asigna puestos."}}))).into_response();
    }
    let known_post = matches!(state.agent_cards.post_exists(&post_id), Ok(true));
    if !known_post {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "post not found"}))).into_response();
    }
    let card_id = req.connected_agent_id.clone().or_else(|| req.card_id.clone());
    if let Some(cid) = &card_id {
        let known_card = matches!(state.agent_cards.get(cid), Ok(Some(_)));
        if !known_card {
            return (StatusCode::NOT_FOUND, Json(json!({"error": "card not found"}))).into_response();
        }
    }
    match state.agent_cards.assign_post(&post_id, card_id.as_deref()) {
        Ok(()) => (StatusCode::OK, Json(json!({
            "post_id": post_id,
            "card_id": card_id,
            "connected_agent_id": card_id,
        }))).into_response(),
        Err(e) => {
        tracing::error!("runtime-posts internal error: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
    },
    }
}
