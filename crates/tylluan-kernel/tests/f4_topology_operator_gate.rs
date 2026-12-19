//! F4 (decision TL T7897, 2026-12-18): los 3 GET de topologia
//! (federation/peers, guilds/peers, mesh/peers) pasan de AgentRead a Operator.
//!
//! Este test FALLA SIN el cambio de ROUTE_CLASSES: con AgentRead, un token de
//! agente writer lee las 3 rutas con 200; con el cambio, el token de agente
//! recibe 403 (clase operador) y el maestro (operador) sigue con 200.
//!
//! Patron copiado de d5032_agent_token_issuance.rs: config temporal con
//! dev_mode=false + emision real del token de agente via /api/v1/acl/tokens
//! con ETag. Un solo test por binario a proposito: el override de config es un
//! OnceLock por proceso.

mod support;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::{build_router, HttpState};

const MAESTRO: &str = "f4-topology-maestro";
const HOST: &str = "127.0.0.1:47216";

const TOPOLOGY_GETS: &[(&str, &str)] = &[
    ("GET", "/api/v1/federation/peers"),
    ("GET", "/api/v1/guilds/peers"),
    ("GET", "/api/v1/mesh/peers"),
];

fn config_temporal() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_f4top_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir f4top");
    let path = dir.join("tylluan.toml");
    std::fs::write(
        &path,
        r#"[nexus]
host = "127.0.0.1"
port = 47216
dev_mode = false
allow_hf_download = false

[security]
encrypt_at_rest = false

[security.acl]
default_role = "admin"

[security.acl.roles]
admin = ["*"]
writer = ["knowledge", "coloquio"]
"#,
    )
    .expect("config temporal f4top");
    path
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn call(state: &Arc<HttpState>, method: Method, path: &str, bearer: Option<&str>, body: &str) -> Resp {
    let app = build_router(state.clone());
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        // Host loopback para que el guard Origin+Host no sea lo que responda:
        // este test es de la capa AUTH, no de la capa origin.
        .header("host", HOST)
        .header("content-type", "application/json");
    if let Some(t) = bearer {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let res = app
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .expect("el router no debe partirse");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap_or_default();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f4_topology_gets_require_operator_not_agent() {
    let cfg_path = config_temporal();
    TylluanConfig::set_config_path_override(cfg_path);
    let state = support::test_state_custom("f4top", Some(MAESTRO.to_string()), false).await;

    // Emision real de un token de agente (writer / read-only), mismo flujo que
    // d5032 prueba de principio a fin.
    let etag = {
        let r = call(&state, Method::GET, "/api/v1/config", Some(MAESTRO), "").await;
        assert_eq!(r.status, StatusCode::OK, "GET /config: {}", r.body);
        r.headers
            .get("x-config-etag")
            .and_then(|v| v.to_str().ok())
            .expect("GET /api/v1/config debe traer x-config-etag")
            .to_string()
    };
    let cuerpo = format!(
        r#"{{"agent_id":"deep2","role":"writer","scope":"read-only","etag":"{etag}"}}"#
    );
    let emitido = call(&state, Method::POST, "/api/v1/acl/tokens", Some(MAESTRO), &cuerpo).await;
    assert_eq!(emitido.status, StatusCode::CREATED, "emision: {}", emitido.body);
    let v: serde_json::Value = serde_json::from_str(&emitido.body).expect("respuesta JSON");
    let token = v["token"].as_str().expect("token emitido").to_string();

    for (method, path) in TOPOLOGY_GETS {
        // SIN el cambio de F4 esta ruta es AgentRead y el token de agente
        // recibiria 200 aqui: el assert falla, que es lo que queremos demostrar.
        let agent = call(&state, Method::GET, path, Some(&token), "").await;
        assert_eq!(
            agent.status,
            StatusCode::FORBIDDEN,
            "{method} {path} con token de agente: esperaba 403 (clase operador), obtuve {}: {}",
            agent.status,
            agent.body
        );
        // El operador (token maestro) conserva la lectura: 200.
        let op = call(&state, Method::GET, path, Some(MAESTRO), "").await;
        assert_eq!(
            op.status,
            StatusCode::OK,
            "{method} {path} con operador: esperaba 200, obtuve {}: {}",
            op.status,
            op.body
        );
    }
}
