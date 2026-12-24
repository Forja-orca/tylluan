//! HERDR-F1: `GET /api/v1/runtime/herdr/presence` — presencia de paneles
//! de Herdr, solo operador humano, solo lectura (ver `crate::herdr`).
//!
//! El socket de Herdr es control total de terminales: esta ruta no se
//! entrega a ningún agente. La clase de ruta es Operador y el handler lo
//! repite estrechando a humano real (sesión de panel o token maestro por
//! cabecera, sin binding de agente): credencial de agente, guild, OAuth,
//! token por query, dev-bypass e interno reciben 403 `operator_only`
//! aunque la ruta les llegara. Sin tool MCP nueva (CONTRACT-01 intacto).

use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde_json::json;
use std::sync::Arc;

use crate::transport::http::HttpState;
use crate::transport::http::auth::{AclAuthKind, Principal};

/// Solo humano real: la sesión del panel o el token maestro por
/// cabecera, sin binding de agente. Quien custodia el token maestro es
/// el operador; todo lo demás, denegado.
pub fn is_human_operator(principal: &Principal) -> bool {
    principal.bound_agent_id.is_none()
        && matches!(
            principal.auth_kind,
            Some(AclAuthKind::MasterToken) | Some(AclAuthKind::PanelSession)
        )
}

pub async fn herdr_presence_handler(
    State(state): State<Arc<HttpState>>,
) -> axum::response::Response {
    if !is_human_operator(&Principal::capture()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": {
                    "code": "operator_only",
                    "message": "La presencia de Herdr es solo del operador: el socket de Herdr no se entrega a ningun agente.",
                }
            })),
        )
            .into_response();
    }
    // El interruptor se lee en cada petición: apagarlo en pantalla apaga
    // la lectura de socket en la siguiente, sin caché ni reinicio.
    let cfg = state.config.read().await.herdr.clone();
    let foto = tokio::task::spawn_blocking(move || crate::herdr::read_presence(&cfg))
        .await
        .unwrap_or_else(|_| crate::herdr::HerdrPresence {
            enabled: false,
            status: "unreachable",
            source: "herdr_socket_agent_list",
            observed_at_unix: 0,
            panels: Vec::new(),
            note: "Presencia desconocida.",
        });
    (StatusCode::OK, Json(json!(foto))).into_response()
}
