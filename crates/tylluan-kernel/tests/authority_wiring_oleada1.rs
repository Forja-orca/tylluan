//! Oleada 1.5/1.6 revisión F: cableado de producto handler → autoridad.
//!
//! - REST `memory/write` con principal de agente: autoridad Agent con
//!   origen = binding autenticado (el `agent_id` del payload no manda),
//!   sin gobierno de efectos.
//! - Guild: techo Untrusted.
//! - Superficie del operador: confirm (ligado al hash) / revoke-source /
//!   revive solo clase operador; el agente recibe 403.
//! - REST DELETE = olvido efectivo: tumba + historia purgada; revive
//!   del operador permite reescribir.

mod support;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use tower::ServiceExt;
use tylluan_kernel::memory::authority::Authority;
use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};

fn guild_principal(name: &str) -> Principal {
    Principal {
        role: Some("writer".to_string()),
        auth_kind: Some(AclAuthKind::GuildToken),
        bound_agent_id: Some(format!("guild:{name}")),
        principal_key: Some(format!("test:guild:{name}")),
        context: Some(AclContext::HttpAuthenticated {
            role: "writer".to_string(),
        }),
    }
}

async fn call(
    app: &axum::Router,
    principal: Principal,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(path);
    let body = match body {
        Some(b) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let req = builder.body(body).unwrap();
    let resp = principal
        .scope(async { app.clone().oneshot(req).await.unwrap() })
        .await;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_rest_a_autoridad_y_superficie_operador() {
    let state = support::test_state("auth-wiring").await;
    let app = support::build_test_app(state.clone());

    // Escritura de agente declarando otro agent_id: manda el binding.
    let (status, body) = call(
        &app,
        support::agent_principal("muse"),
        "POST",
        "/api/v1/memory/write",
        Some(serde_json::json!({
            "content": "la llave está en el cajón azul",
            "agent_id": "operator",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node_id = body["node_id"].as_str().unwrap().to_string();
    let content_hash = body["content_hash"].as_str().unwrap().to_string();
    let verdict = state
        .silva
        .verify_memory_authority(&node_id)
        .await
        .unwrap()
        .expect("veredicto");
    assert_eq!(verdict.authority, Authority::Agent);
    assert_eq!(verdict.origin.as_deref(), Some("muse"));
    assert_eq!(verdict.channel.as_deref(), Some("agent"));
    assert!(verdict.signature_valid);
    assert!(!verdict.can_govern_effect);
    assert!(!state.silva.memory_can_govern_effect(&node_id).await.unwrap());

    // El agente no puede confirmarse a sí mismo.
    let (status, _) = call(
        &app,
        support::agent_principal("muse"),
        "POST",
        "/api/v1/memory/authority/confirm",
        Some(serde_json::json!({"node_id": node_id, "content_hash": content_hash})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Hash distinto tampoco eleva ni siendo operador.
    let (status, _) = call(
        &app,
        support::operator_principal(),
        "POST",
        "/api/v1/memory/authority/confirm",
        Some(serde_json::json!({"node_id": node_id, "content_hash": "0".repeat(64)})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!state.silva.memory_can_govern_effect(&node_id).await.unwrap());

    // Operador + hash exacto: gobierna.
    let (status, body) = call(
        &app,
        support::operator_principal(),
        "POST",
        "/api/v1/memory/authority/confirm",
        Some(serde_json::json!({"node_id": node_id, "content_hash": content_hash})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["can_govern_effect"], true);
    assert!(state.silva.memory_can_govern_effect(&node_id).await.unwrap());

    // Revocación por fuente (solo operador): deja de gobernar.
    let (status, _) = call(
        &app,
        support::agent_principal("muse"),
        "POST",
        "/api/v1/memory/authority/revoke-source",
        Some(serde_json::json!({"origin": "muse", "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(
        &app,
        support::operator_principal(),
        "POST",
        "/api/v1/memory/authority/revoke-source",
        Some(serde_json::json!({"origin": "muse", "reason": "fuente comprometida"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["revoked"].as_u64().unwrap() >= 1);
    assert!(!state.silva.memory_can_govern_effect(&node_id).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guild_no_confiable_y_delete_rest_es_olvido_con_tumba() {
    let state = support::test_state("auth-guild-forget").await;
    let app = support::build_test_app(state.clone());

    // Guild escribiendo por REST: techo Untrusted, origen guild:<nombre>.
    let (status, body) = call(
        &app,
        guild_principal("knowledge"),
        "POST",
        "/api/v1/memory/write",
        Some(serde_json::json!({"content": "dato de guild sin verificar"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let guild_node = body["node_id"].as_str().unwrap().to_string();
    let verdict = state
        .silva
        .verify_memory_authority(&guild_node)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(verdict.authority, Authority::Untrusted);
    assert_eq!(verdict.origin.as_deref(), Some("guild:knowledge"));

    // Nodo propio del agente; DELETE REST por su dueño = olvido.
    let (status, body) = call(
        &app,
        support::agent_principal("muse"),
        "POST",
        "/api/v1/memory/write",
        Some(serde_json::json!({"content": "secreto temporal del agente"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node_id = body["node_id"].as_str().unwrap().to_string();
    assert!(!state.silva.memory_history(&node_id).await.unwrap().is_empty());

    // Un tercero no puede olvidarlo (propiedad, A-04).
    let (status, _) = call(
        &app,
        support::agent_principal("otro"),
        "DELETE",
        &format!("/api/v1/silva/nodes/{node_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(state.silva.get_node(&node_id).await.unwrap().is_some());

    let (status, body) = call(
        &app,
        support::agent_principal("muse"),
        "DELETE",
        &format!("/api/v1/silva/nodes/{node_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["forgotten"], true);
    assert!(state.silva.get_node(&node_id).await.unwrap().is_none());
    assert!(state.silva.is_tombstoned(&node_id).await.unwrap());
    assert!(
        state.silva.memory_history(&node_id).await.unwrap().is_empty(),
        "la historia se purga al olvidar"
    );

    // Revive: agente 403, operador ok, y el id puede volver a escribirse.
    let (status, _) = call(
        &app,
        support::agent_principal("muse"),
        "POST",
        "/api/v1/memory/authority/revive",
        Some(serde_json::json!({"node_id": node_id})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(
        &app,
        support::operator_principal(),
        "POST",
        "/api/v1/memory/authority/revive",
        Some(serde_json::json!({"node_id": node_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revived"], true);
    assert!(!state.silva.is_tombstoned(&node_id).await.unwrap());
}
