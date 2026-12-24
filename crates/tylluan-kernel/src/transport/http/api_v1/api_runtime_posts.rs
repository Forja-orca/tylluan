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
                .map(|p| json!({
                    "post_id": p.post_id, "kind": p.kind, "label": p.label,
                    "card_id": p.card_id, "connected_agent_id": p.card_id,
                    "profile_id": p.profile_id, "enabled": p.enabled,
                    "limit_always": p.limit_always, "version": p.version,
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
    /// E2.2 edicion del puesto (D s14: PUT edita y asigna). Si viene
    /// algun campo de edicion, expected_version es obligatorio.
    #[serde(default)] pub label: Option<String>,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub profile_id: Option<Option<String>>,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default)] pub limit_always: Option<bool>,
    #[serde(default)] pub sort_order: Option<i64>,
    #[serde(default)] pub expected_version: Option<i64>,
}

/// PUT /api/v1/runtime/posts/{post_id} {card_id|null}.
/// 404 puesto o card desconocidos; mover implicito si la card estaba en otro.
pub async fn assign_post_handler(
    State(state): State<Arc<HttpState>>,
    Path(post_id): Path<String>,
    Json(req): Json<AssignPostRequest>,
) -> axum::response::Response {
    // E2.2 (D s5.2): asignar/editar puestos es solo del operador
    // humano; dev-bypass e interno ya no bastan aunque la ruta sea
    // clase Operador.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.is_human_operator() {
        return (StatusCode::FORBIDDEN, Json(json!({"error": {"code": "operator_only",
            "message": "Solo el operador humano asigna puestos."}}))).into_response();
    }
    if !crate::config::TylluanConfig::workflows_or_default().enabled {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": {"code": "runtime_disabled",
            "message": "El Runtime esta apagado por el interruptor del operador."}}))).into_response();
    }
    // Edicion de campos si el cuerpo trae alguno (antes de asignar).
    let edits = req.label.is_some() || req.description.is_some() || req.profile_id.is_some()
        || req.enabled.is_some() || req.limit_always.is_some() || req.sort_order.is_some();
    if edits {
        let Some(expected) = req.expected_version else {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "invalid_field",
                "message": "Editar un puesto exige expected_version."}}))).into_response();
        };
        let actor = principal.operator_id();
        let result = state.agent_cards.with_runtime_conn(|conn| {
            let cur = crate::runtime_workflows::crud::get_post(conn, &post_id)?
                .ok_or(crate::runtime_workflows::crud::CrudError::NotFound("post"))?;
            let write = crate::runtime_workflows::crud::PostWrite {
                post_id: post_id.clone(),
                label: req.label.clone().unwrap_or(cur.label),
                description: req.description.clone().unwrap_or(cur.description),
                profile_id: req.profile_id.clone().unwrap_or(cur.profile_id),
                enabled: req.enabled.unwrap_or(cur.enabled),
                limit_always: req.limit_always.unwrap_or(cur.limit_always),
                sort_order: req.sort_order.unwrap_or(cur.sort_order),
            };
            crate::runtime_workflows::crud::update_post(conn, &write, expected, &actor,
                now_unix() as i64)
        });
        if let Err(e) = result {
            let status = match e.code() {
                "not_found" => StatusCode::NOT_FOUND,
                "version_conflict" | "in_use" => StatusCode::CONFLICT,
                "invalid_field" => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            return (status, Json(json!({"error": {"code": e.code(),
                "message": e.to_string()}}))).into_response();
        }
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
        Ok(warnings) => (StatusCode::OK, Json(json!({
            "post_id": post_id,
            "card_id": card_id,
            "connected_agent_id": card_id,
            "warnings": warnings,
        }))).into_response(),
        Err(e) if e.to_string().contains("same_agent_executor_reviewer") => {
            (StatusCode::CONFLICT, Json(json!({
                "error": {"code": "same_agent_executor_reviewer", "message": e.to_string()}
            }))).into_response()
        }
        Err(e) => {
        tracing::error!("runtime-posts internal error: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
    },
    }
}
