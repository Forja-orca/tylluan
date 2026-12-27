// U-O5-HUECOS-TEST (d): defense_release_handler repite la exigencia de
// operador HUMANO (human_operator_err) detras de la clase de ruta
// HumanOperator; ningun test ejercitaba el handler como no-humano. Un test
// HTTP no sirve para pintar esa mutacion (el middleware 403-aria igual):
// se llama al handler directo con un Principal dev-bypass scopeado, que es
// clase operador para ACL pero NO operador humano (principal.rs:119).
mod support;
use axum::extract::{State, Json};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use tylluan_kernel::transport::http::auth::{Principal, AclAuthKind, AclContext};
use tylluan_kernel::transport::http::api_v1::api_security::{defense_release_handler, DefenseReleasePayload};

#[tokio::test(flavor = "multi_thread")]
async fn o5_release_handler_exige_operador_humano() {
    let state = support::test_state_custom("o5_release_guard", Some("master-test-token".to_string()), false).await;
    let dev = Principal {
        role: Some("admin".to_string()),
        auth_kind: Some(AclAuthKind::DevBypass),
        bound_agent_id: None,
        principal_key: Some("dev-bypass".to_string()),
        context: Some(AclContext::DevBypass),
    };
    assert!(!dev.is_human_operator(), "precondicion: dev-bypass no es operador humano");
    let payload = DefenseReleasePayload { incident_id: "incidente-inexistente".into(), falso_positivo: false };
    let resp = dev.scope(defense_release_handler(State(state), Json(payload))).await.into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "no-humano debe recibir 403");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["ok"], false);
    let err = v["error"].as_str().unwrap_or("");
    assert!(err.contains("operador humano"), "el 403 debe ser el de la guardia, no el de operator_release: {err}");
}
