//! HERDR-F1: la presencia de Herdr por la puerta HTTP real (router sin
//! middleware de auth, principal instalado como lo instala producción).
//! Credencial de agente denegada aunque el interruptor esté encendido y
//! sin que el socket reciba ni una conexión; operador humano ve
//! presencia separada de disponibilidad.

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;
use tylluan_kernel::transport::http::HttpState;

// La config del harness es el cache global compartido: estos tests se
// serializan para no pisarse el interruptor entre si.
static CONFIG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn get_presence(
    state: Arc<HttpState>,
    principal: tylluan_kernel::transport::http::auth::Principal,
) -> (StatusCode, serde_json::Value) {
    let app = support::build_test_app(state);
    let req = Request::builder()
        .uri("/api/v1/runtime/herdr/presence")
        .body(Body::empty())
        .unwrap();
    let resp = principal.scope(app.oneshot(req)).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    (status, json)
}

#[tokio::test(flavor = "multi_thread")]
async fn herdr_credencial_de_agente_denegada_sin_tocar_socket() {
    let _guard = CONFIG_LOCK.lock().await;
    let state = support::test_state("herdr_agent").await;
    // Interruptor encendido y socket apuntando a un servidor falso que
    // cuenta conexiones: ni así entra un agente, y el socket ni se toca.
    let dir = std::env::temp_dir().join(format!(
        "tylluan_herdr_http_{}_{}",
        std::process::id(),
        support::test_counter_next()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("herdr.sock");
    #[cfg(unix)]
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    #[cfg(unix)]
    listener.set_nonblocking(true).unwrap();
    {
        let mut cfg = state.config.write().await;
        cfg.herdr.enabled = true;
        cfg.herdr.socket_path = sock.to_string_lossy().to_string();
    }
    let (status, json) = get_presence(state.clone(), support::agent_principal("revisor")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{json}");
    assert_eq!(json["error"]["code"], "operator_only");
    #[cfg(unix)]
    assert!(
        listener.accept().is_err(),
        "el socket de Herdr no debe recibir conexiones de un agente"
    );
    // Dev-bypass tampoco es humano real para esta superficie.
    use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};
    let dev = Principal {
        role: Some("admin".to_string()),
        auth_kind: Some(AclAuthKind::DevBypass),
        bound_agent_id: None,
        principal_key: None,
        context: Some(AclContext::DevBypass),
    };
    let (status, _) = get_presence(state, dev).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn herdr_token_maestro_con_agente_asociado_denegado() {
    // Un token maestro con binding de agente no es el operador humano: la
    // condicion `bound_agent_id.is_none()` debe cerrar el paso por si sola.
    use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};
    let _guard = CONFIG_LOCK.lock().await;
    let state = support::test_state("herdr_maestro_ligado").await;
    let ligado = Principal {
        role: Some("admin".to_string()),
        auth_kind: Some(AclAuthKind::MasterToken),
        bound_agent_id: Some("revisor".to_string()),
        principal_key: None,
        context: Some(AclContext::HttpAuthenticated { role: "admin".to_string() }),
    };
    let (status, json) = get_presence(state, ligado).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{json}");
    assert_eq!(json["error"]["code"], "operator_only");
}

#[tokio::test(flavor = "multi_thread")]
async fn herdr_operador_apagado_por_defecto_y_presencia_no_disponibilidad() {
    let _guard = CONFIG_LOCK.lock().await;
    let state = support::test_state("herdr_operator").await;
    {
        let mut cfg = state.config.write().await;
        cfg.herdr.enabled = false;
        cfg.herdr.socket_path = "/no/existe/herdr.sock".to_string();
    }
    let (status, json) = get_presence(state.clone(), support::operator_principal()).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["enabled"], false);
    assert_eq!(json["status"], "disabled");
    assert_eq!(json["panels"].as_array().map(|p| p.len()), Some(0));

    // Encendido con socket falso: presencia idle, disponibilidad unknown.
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let dir = std::env::temp_dir().join(format!(
            "tylluan_herdr_http_op_{}_{}",
            std::process::id(),
            support::test_counter_next()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("herdr.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let servidor = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut lector = BufReader::new(&stream);
            let mut peticion = String::new();
            lector.read_line(&mut peticion).unwrap();
            let mut escritor = &stream;
            escritor
                .write_all(b"{\"id\":\"tylluan-herdr-f1\",\"result\":{\"agents\":[{\"pane_id\":\"w1:p1\",\"agent\":\"claude\",\"name\":\"revisor\",\"agent_status\":\"idle\",\"cwd\":\"/secreto\"}]}}\n")
                .unwrap();
            peticion
        });
        {
            let mut cfg = state.config.write().await;
            cfg.herdr.enabled = true;
            cfg.herdr.socket_path = sock.to_string_lossy().to_string();
        }
        let (status, json) = get_presence(state.clone(), support::operator_principal()).await;
        let peticion = servidor.join().unwrap();
        assert!(peticion.contains("\"method\":\"agent.list\""), "{peticion}");
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["status"], "ok");
        assert_eq!(json["panels"][0]["presence"], "idle");
        assert_eq!(json["panels"][0]["availability"], "unknown");
        assert_eq!(json["panels"][0]["availability_source"], "not_declared");
        assert!(!json.to_string().contains("secreto"), "{json}");
        std::fs::remove_dir_all(&dir).ok();
    }
    let mut cfg = state.config.write().await;
    cfg.herdr.enabled = false;
    cfg.herdr.socket_path = String::new();
}

#[test]
fn herdr_ruta_clasificada_operador() {
    use tylluan_kernel::transport::http::auth::{operator_class_required, route_class, RouteClass};
    assert_eq!(
        route_class("GET", "/api/v1/runtime/herdr/presence"),
        Some(RouteClass::Operator)
    );
    assert!(operator_class_required(
        "GET",
        "/api/v1/runtime/herdr/presence"
    ));
}
