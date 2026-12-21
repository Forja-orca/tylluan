//! U-AUD-P2P-AUTH (P0, TL T8269; auditoria externa T-01): matriz de
//! autenticacion de los caminos P2P/federacion que NO tenian prueba HTTP de
//! integracion (solo la tabla unitaria de clases en auth.rs).
//!
//! Hueco medido (deep2, 21-dic-2026): estas rutas de tl/empareja e8082c89 no
//! aparecen en ningun test de integracion: POST /federation/sync,
//! POST /federation/sync/both, GET /federation/sharing/status, POST /mesh/refresh,
//! POST /federation/sharing/enable, POST /federation/sharing/disable,
//! POST /mesh/refresh, POST /federation/peers (add),
//! POST /federation/peers/{name}/approve, GET /nat/external-address (agente),
//! POST /gossip (integracion). El resto de rutas federation SI estan
//! ejercitadas (f4, f5, federation_audit, regression_d55_d56, cola_d34,
//! untrusted_writers_integration).
//!
//! Que se congela aqui: SIN credencial, toda ruta Operator/AgentRead responde
//! 401/403 (nunca 200); con el token maestro atraviesan la puerta (el resto
//! es codigo de negocio: 400/404/422 valido). GET /federation/ping es Public
//! POR DISENO (T8246: {"status":"pong"} sin credencial) y ese contrato se
//! congela tambien, con su rate limit aparte.
//!
//! Patron copiado de f5_federation_nodes_operator_gate.rs: config temporal
//! dev_mode=false, emision real de token de agente con ETag. UN solo test por
//! binario: el override de config es un OnceLock por proceso.
//!
//! Si alguna ruta Operator responde 200 sin credencial, el assert se pone
//! ROJO: ese seria el hueco real que busca la auditoria T-01.

mod support;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::{build_router, HttpState};

const MAESTRO: &str = "audp2p-maestro";
const HOST: &str = "127.0.0.1:47218";

fn config_temporal() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_audp2p_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir audp2p");
    let path = dir.join("tylluan.toml");
    std::fs::write(
        &path,
        r#"[nexus]
host = "127.0.0.1"
port = 47218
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
    .expect("config temporal audp2p");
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

/// La puerta cierra SIN credencial: 401 o 403, nunca 200/201/204.
fn assert_puerta_cerrada(ruta: &str, status: StatusCode, body: &str) {
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "SIN credencial {ruta} debia cerrar la puerta (401/403) y devolvio {status}: {body}"
    );
}

/// Con el maestro la puerta abre: el resto es codigo de negocio (nunca 401/403).
fn assert_puerta_abierta(ruta: &str, status: StatusCode, body: &str) {
    assert!(
        status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
        "CON maestro {ruta} no debia chocar con la puerta de auth y devolvio {status}: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn matriz_auth_p2p_federacion_cierra_sin_credencial_y_abre_con_maestro() {
    let cfg_path = config_temporal();
    TylluanConfig::set_config_path_override(cfg_path);
    let state = support::test_state_custom("audp2p", Some(MAESTRO.to_string()), false).await;

    // Token de agente real (writer) para la unica ruta AgentRead de la matriz.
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
        r#"{{"agent_id":"deep2-audp2p","role":"writer","scope":"read-only","etag":"{etag}"}}"#
    );
    let emitido = call(&state, Method::POST, "/api/v1/acl/tokens", Some(MAESTRO), &cuerpo).await;
    assert_eq!(emitido.status, StatusCode::CREATED, "emision: {}", emitido.body);
    let token_agente = serde_json::from_str::<serde_json::Value>(&emitido.body)
        .expect("respuesta JSON")
        ["token"]
        .as_str()
        .expect("token emitido")
        .to_string();

    // ---- (metodo, ruta, cuerpo) de las rutas Operator sin cobertura HTTP ----
    let operator_routes: Vec<(Method, &str, &str)> = vec![
        (Method::POST, "/api/v1/federation/sync", "{}"),
        (Method::POST, "/api/v1/federation/sync", "{}"),
        (Method::POST, "/api/v1/federation/sync/pull", "{}"),
        (Method::POST, "/api/v1/mesh/refresh", "{}"),
        (Method::POST, "/api/v1/mesh/refresh", "{}"),
        (Method::POST, "/api/v1/federation/sync/both", "{}"),
        (Method::GET, "/api/v1/federation/sharing/status", ""),
        (Method::POST, "/api/v1/federation/sharing/enable", "{}"),
        (Method::POST, "/api/v1/federation/sharing/disable", "{}"),
        (Method::POST, "/api/v1/mesh/refresh", "{}"),
        (Method::POST, "/api/v1/federation/peers", r#"{"name":"auditoria-ghost","address":"127.0.0.1:47219"}"#),
        (Method::POST, "/api/v1/federation/peers/auditoria-ghost/approve", "{}"),
        (Method::POST, "/api/v1/gossip", "{}"),
    ];
    for (m, ruta, cuerpo) in &operator_routes {
        let sin = call(&state, m.clone(), ruta, None, cuerpo).await;
        assert_puerta_cerrada(ruta, sin.status, &sin.body);
        let con = call(&state, m.clone(), ruta, Some(MAESTRO), cuerpo).await;
        assert_puerta_abierta(ruta, con.status, &con.body);
    }

    // ---- nat/external-address (AgentRead): cierra sin credencial, abre con
    // token de AGENTE (congelar la clase) y con maestro. ----
    let nat_sin = call(&state, Method::GET, "/api/v1/nat/external-address", None, "").await;
    assert_puerta_cerrada("/api/v1/nat/external-address", nat_sin.status, &nat_sin.body);
    let nat_agente = call(&state, Method::GET, "/api/v1/nat/external-address", Some(&token_agente), "").await;
    assert_eq!(
        nat_agente.status,
        StatusCode::OK,
        "AgentRead con token de agente debia abrir: {} {}",
        nat_agente.status,
        nat_agente.body
    );
    let nat_op = call(&state, Method::GET, "/api/v1/nat/external-address", Some(MAESTRO), "").await;
    assert_puerta_abierta("/api/v1/nat/external-address", nat_op.status, &nat_op.body);

    // ---- federation/ping: Public POR DISENO (T8246) sin credencial ----
    let ping = call(&state, Method::GET, "/api/v1/federation/ping", None, "").await;
    assert_eq!(
        ping.status,
        StatusCode::OK,
        "ping Public por diseno debia abrir sin credencial: {} {}",
        ping.status,
        ping.body
    );
    assert!(ping.body.contains("pong"), "ping debe responder pong: {}", ping.body);
}
