//! F5 (decision TL T7990, 2026-12-19): GET /api/v1/federation/nodes pasa
//! de AgentRead a Operator. Esta ruta devuelve el `content` (contenido de
//! memoria) de cada nodo del grafo y el parametro `source={peer}` permite a
//! un token de agente leer datos originados en peers de federacion
//! (T01-NIT-1 de la auditoria T-01, avisado en T7963 y T7989).
//!
//! Este test FALLA SIN el cambio de ROUTE_CLASSES: con AgentRead, un token
//! de agente writer lee la ruta con 200; con el cambio, el token de agente
//! recibe 403 (clase operador) y el maestro (operador) sigue con 200.
//!
//! GET /api/v1/federation/identity NO cambia de clase a proposito: solo
//! devuelve node_id propio, clave publica propia, version y external_address
//! propia (api_federation.rs:1359-1373), sin peers ni tokens ni topologia, y
//! lo consume el auto-fetch de pares con el token del par (api_federation.rs
//! :409-411). Evidencia completa en INFORME_F5.md.
//!
//! Patron copiado de f4_topology_operator_gate.rs: config temporal con
//! dev_mode=false + emision real del token de agente via /api/v1/acl/tokens
//! con ETag. Un solo test por binario a proposito: el override de config es
//! un OnceLock por proceso.

mod support;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::{build_router, HttpState};

const MAESTRO: &str = "f5-fednodes-maestro";
const HOST: &str = "127.0.0.1:47217";

fn config_temporal() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_f5fed_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir f5fed");
    let path = dir.join("tylluan.toml");
    std::fs::write(
        &path,
        r#"[nexus]
host = "127.0.0.1"
port = 47217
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
    .expect("config temporal f5fed");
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
async fn f5_federation_nodes_require_operator_not_agent() {
    let cfg_path = config_temporal();
    TylluanConfig::set_config_path_override(cfg_path);
    let state = support::test_state_custom("f5fed", Some(MAESTRO.to_string()), false).await;

    // Emision real de un token de agente (writer / read-only), mismo flujo
    // que d5032 prueba de principio a fin.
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

    // SIN el cambio de F5 esta ruta es AgentRead y el token de agente
    // recibiria 200 aqui: el assert falla, que es lo que queremos demostrar.
    let agent = call(&state, Method::GET, "/api/v1/federation/nodes", Some(&token), "").await;
    assert_eq!(
        agent.status,
        StatusCode::FORBIDDEN,
        "GET /api/v1/federation/nodes con token de agente: esperaba 403 (clase operador), obtuve {}: {}",
        agent.status,
        agent.body
    );
    // El operador (token maestro) conserva la lectura: 200.
    let op = call(&state, Method::GET, "/api/v1/federation/nodes", Some(MAESTRO), "").await;
    assert_eq!(
        op.status,
        StatusCode::OK,
        "GET /api/v1/federation/nodes con operador: esperaba 200, obtuve {}: {}",
        op.status,
        op.body
    );
}
