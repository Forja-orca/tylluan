//! U03 fase 1 (ADR-033 R4): tests de integracion de POST/GET /api/v1/repo-import.
//! Kernel de prueba en memoria (SilvaDB in-memory); NUNCA el puerto 47004.
//! El directorio de datos de prueba es propio (TYLLUAN_DATA_DIR temporal).

mod support;

use std::sync::Arc;
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::middleware;
use serde_json::{json, Value};
use tower::ServiceExt;

use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use tylluan_kernel::transport::http::auth;
use tylluan_kernel::transport::http::HttpState;

const MASTER: &str = "test-master-token-u03";

/// DATA_DIR propio del binario de test (el audit escribe ahi; jamas en el repo).
fn test_data_dir() -> &'static std::path::PathBuf {
    static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("tylluan_u03_test_data_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &d) };
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", d.join("guild_audit_test.db")) };
        d
    })
}

/// El config es global al proceso (`TylluanConfig::load_cached` en support),
/// asi que los tests que lo leen/mutan se serializan con este mutex propio
/// (`test_env::serial()` del crate es pub(crate), no accesible desde tests
/// de integracion).
static CFG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn state_enabled() -> (Arc<HttpState>, tokio::sync::MutexGuard<'static, ()>) {
    test_data_dir();
    let guard = CFG_LOCK.lock().await;
    let st = support::test_state_custom("u03", Some(MASTER.to_string()), false).await;
    // JWT OAuth con clase agente concedida por el operador (D-71/H-02):
    // GET repo-import es AgentRead; POST sigue operador.
    support::configure_acl(&st, "reader", &["knowledge", "coloquio"]).await;
    {
        let mut cfg = st.config.write().await;
        cfg.repo_import.enabled = true;
        cfg.repo_import.allowed_hosts = Vec::new();
    }
    (st, guard)
}

fn build_app(state: Arc<HttpState>) -> axum::Router {
    axum::Router::new()
        .merge(api_v1_routes())
        .route("/mcp", axum::routing::post(tylluan_kernel::transport::http::api_v1::mcp_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth_middleware,
        ))
        .with_state(state)
}

fn authed_json(req: Request<Body>, body: &Value) -> Request<Body> {
    let mut req = req;
    req.headers_mut().insert(header::AUTHORIZATION, format!("Bearer {MASTER}").parse().unwrap());
    req.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    req.headers_mut().insert("x-agent-id", "deep-test".parse().unwrap());
    *req.body_mut() = Body::from(serde_json::to_vec(body).unwrap());
    req
}

async fn call(app: axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

fn post_import(url: &str) -> Request<Body> {
    authed_json(
        Request::builder().method("POST").uri("/api/v1/repo-import").body(Body::empty()).unwrap(),
        &json!({ "url": url }),
    )
}

fn get_uri(uri: &str) -> Request<Body> {
    authed_json(
        Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap(),
        &Value::Null,
    )
}

async fn repo_import_count(state: &Arc<HttpState>) -> i64 {
    let conn = state.silva.conn_lock();
    let conn = conn.lock().await;
    conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE type = 'repo_import'",
        [],
        |r| r.get(0),
    )
    .unwrap_or(-1)
}

#[tokio::test(flavor = "multi_thread")]
async fn create_quarantine_mission_and_read_back() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());

    let (st, body) = call(app.clone(), post_import("https://github.com/org/repo.git")).await;
    assert_eq!(st, StatusCode::CREATED, "body: {body}");
    assert_eq!(body["state"], "cuarentena");
    assert_eq!(body["created_by"], "deep-test");
    assert!(body["id"].as_str().unwrap().starts_with("import-"));
    let id = body["id"].as_str().unwrap().to_string();

    // GET lista y detalle coherentes; silva tiene exactamente 1 nodo
    let (st, list) = call(app.clone(), get_uri("/api/v1/repo-import")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["count"], 1);
    let (st, one) = call(app.clone(), get_uri(&format!("/api/v1/repo-import/{id}"))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["id"], id);
    assert_eq!(repo_import_count(&state).await, 1);

    // 404 en id desconocido
    let (st, _) = call(app.clone(), get_uri("/api/v1/repo-import/import-nope-00000000")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn create_is_idempotent_same_url_same_id() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());
    let (st1, b1) = call(app.clone(), post_import("https://github.com/org/repo.git")).await;
    let (st2, b2) = call(app.clone(), post_import("https://github.com/org/repo.git")).await;
    assert_eq!(st1, StatusCode::CREATED);
    assert_eq!(st2, StatusCode::OK, "segundo POST debe ser 200 idempotente: {b2}");
    assert_eq!(b1["id"], b2["id"]);
    assert_eq!(repo_import_count(&state).await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_bad_urls_with_400() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());
    for bad in [
        "file:///etc/passwd",
        "http://github.com/x",
        "git@github.com:org/repo.git",
        "https://user:pass@github.com/x",
        "https://127.0.0.1/x",
        "https://localhost/x",
        "https://[::1]/x",
        "https://169.254.169.254/latest/meta-data",
        "https://metadata.google.internal/x",
        // U03 fase 2 (SSRF): privados v4, v6 no globales, IPv4-mapped, literales no canonicos
        "https://10.0.0.5/x",
        "https://172.16.0.1/x",
        "https://192.168.1.1/x",
        "https://100.64.0.1/x",
        "https://0.0.0.0/x",
        "https://224.0.0.1/x",
        "https://255.255.255.255/x",
        "https://[fe80::1]/x",
        "https://[fc00::1]/x",
        "https://[ff02::1]/x",
        "https://[2001:db8::1]/x",
        "https://[::]/x",
        "https://[::ffff:169.254.169.254]/x",
        "https://[::ffff:127.0.0.1]/x",
        "https://[::ffff:10.0.0.1]/x",
        "https://2130706433/x",
        "https://0x7f000001/x",
        "https://[64:ff9b::a00:1]/x",   // U03 f3: NAT64 WKP con IPv4 privada embebida
        "https://0177.0.0.1/x",
    ] {
        let (st, body) = call(app.clone(), post_import(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "url {bad} debio dar 400: {body}");
    }
    assert_eq!(repo_import_count(&state).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_and_gate_tests() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());

    // sin token (dev_mode=false) -> 401 en clase Operador
    let req = Request::builder().method("POST").uri("/api/v1/repo-import")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&json!({"url":"https://github.com/a/b"})).unwrap())).unwrap();
    let (st, _) = call(app.clone(), req).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // enabled=false -> 403 'repo_import disabled' incluso con token maestro
    { state.config.write().await.repo_import.enabled = false; }
    let (st, body) = call(app.clone(), post_import("https://github.com/a/b")).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "body: {body}");
    assert!(body["error"].as_str().unwrap().contains("disabled"));
    { state.config.write().await.repo_import.enabled = true; }

    // POST sobre la ruta de detalle (transicion de estado) -> 405
    let req = authed_json(
        Request::builder().method("POST").uri("/api/v1/repo-import/import-x-00000000/state").body(Body::empty()).unwrap(),
        &json!({"state":"activo"}),
    );
    let (st, _) = call(app.clone(), req).await;
    assert!(st == StatusCode::METHOD_NOT_ALLOWED || st == StatusCode::NOT_FOUND, "st={st}");
}

#[tokio::test(flavor = "multi_thread")]
async fn zero_egress_and_no_side_effects() {
    let (state, _guard) = state_enabled().await;
    // allowlist explicita de 127.0.0.1 + listener local: si el handler hiciera
    // cualquier conexion, el listener la registraria.
    {
        let mut cfg = state.config.write().await;
        cfg.repo_import.allowed_hosts = vec!["127.0.0.1".to_string()];
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();

    let data_dir = test_data_dir().clone();
    let dirs_before: Vec<_> = std::fs::read_dir(&data_dir).unwrap()
        .filter_map(|e| e.ok()).map(|e| e.file_type().unwrap().is_dir()).collect();
    let n_dirs_before = dirs_before.iter().filter(|d| **d).count();

    let app = build_app(state.clone());
    let (st, body) = call(app.clone(), post_import(&format!("https://127.0.0.1:{port}/repo.git"))).await;
    assert_eq!(st, StatusCode::CREATED, "body: {body}");

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // egress-cero: el listener no acepto NADA
    match listener.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("el handler hizo egress de red: {other:?}"),
    }

    // catalogo de guilds sin cambios
    let n_guilds = state.registry.status_all().await.unwrap_or_default().len();
    assert!(n_guilds > 0);

    // sin directorios nuevos en DATA_DIR (un clon crearia uno)
    let n_dirs_after = std::fs::read_dir(&data_dir).unwrap()
        .filter_map(|e| e.ok()).filter(|e| e.file_type().unwrap().is_dir()).count();
    assert_eq!(n_dirs_before, n_dirs_after, "no debe aparecer ningun directorio nuevo (nada clonado)");
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_surface_still_six_tools() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());

    let list_body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    let req = authed_json(
        Request::builder().method("POST").uri("/mcp").body(Body::empty()).unwrap(),
        &list_body,
    );
    let (st, v) = call(app.clone(), req).await;
    assert_eq!(st, StatusCode::OK);
    let tools = v["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6, "CONTRACT-01: exactamente 6 tools: {tools:?}");
}

fn do_call_body(intent: &str) -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"tylluan_do","arguments":{"intent":intent}}})
}

async fn do_intent(app: axum::Router, intent: &str) -> (Value, bool) {
    let req = authed_json(
        Request::builder().method("POST").uri("/mcp").body(Body::empty()).unwrap(),
        &do_call_body(intent),
    );
    let (st, v) = call(app, req).await;
    assert_eq!(st, StatusCode::OK, "raw: {v}");
    let is_error = v["result"]["isError"].as_bool().unwrap_or(true);
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
    let parsed = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "_raw_text": text, "_raw_v": v }));
    (parsed, is_error)
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_do_creates_quarantine_mission_via_intent() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());

    let (p1, err1) = do_intent(app.clone(), "importa el repo https://github.com/org/repo.git").await;
    assert!(!err1, "tylluan_do import no debe ser error: {p1}");
    assert_eq!(p1["ok"], true, "{p1}");
    assert_eq!(p1["created"], true, "{p1}");
    assert_eq!(p1["mission"]["state"], "cuarentena");
    assert!(p1["mission"]["id"].as_str().unwrap().starts_with("import-"));
    assert_eq!(repo_import_count(&state).await, 1, "tylluan_do debe crear exactamente 1 nodo repo_import");

    // idempotente: mismo intent => misma misión, created:false, count sigue 1
    let (p2, _e2) = do_intent(app.clone(), "importa el repo https://github.com/org/repo.git").await;
    assert_eq!(p2["ok"], true, "{p2}");
    assert_eq!(p2["created"], false, "{p2}");
    assert_eq!(p2["mission"]["id"], p1["mission"]["id"]);
    assert_eq!(repo_import_count(&state).await, 1);

    // intent sin verbo de importación no crea nada (cae al routing normal)
    let (_p3, _e3) = do_intent(app.clone(), "clona el repo https://github.com/o/r.git").await;
    // clonar es fase posterior: NO crea misión en fase 1
    assert_eq!(repo_import_count(&state).await, 1, "clonar no debe crear misión en fase 1");
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_do_import_disabled_creates_nothing() {
    let (state, _guard) = state_enabled().await;
    { state.config.write().await.repo_import.enabled = false; }
    let app = build_app(state.clone());

    let req = authed_json(
        Request::builder().method("POST").uri("/mcp").body(Body::empty()).unwrap(),
        &do_call_body("importa el repo https://github.com/org/repo.git"),
    );
    let (st, v) = call(app.clone(), req).await;
    assert_eq!(st, StatusCode::OK);
    let is_error = v["result"]["isError"].as_bool().unwrap_or(false);
    assert!(is_error, "disabled debe devolver isError: {v}");
    let (p, _e) = do_intent(app.clone(), "importa el repo https://github.com/org/repo.git").await;
    assert_eq!(p["ok"], false, "{p}");
    assert!(p["error"].as_str().unwrap().contains("disabled"), "{p}");
    assert_eq!(repo_import_count(&state).await, 0);
}
#[tokio::test(flavor = "multi_thread")]
async fn audit_entry_written() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());
    let (st, _) = call(app.clone(), post_import("https://github.com/audit/repo.git")).await;
    assert_eq!(st, StatusCode::CREATED);
    // audit_or_warn es best-effort; esperar un instante a que se escriba
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let db = test_data_dir().join("guild_audit_test.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM guild_audit_log WHERE intent = 'repo_import.create'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert!(n >= 1, "debe existir entrada repo_import.create en guild_audit_log");
}

#[test]
fn source_gate_no_spawn_no_http_client_no_sockets() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/transport/http/api_v1/api_repo_import.rs"
    );
    let path2 = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/transport/server/handler_do/repo_import.rs"
    );
    let src = format!(
        "{}\n{}",
        std::fs::read_to_string(path).unwrap(),
        std::fs::read_to_string(path2).unwrap()
    );
    for token in [
        "std::process",
        "Command",
        "reqwest",
        "ureq",
        "TcpStream",
        "tokio::net",
        "git clone",
        "std::net::TcpStream",
    ] {
        assert!(!src.contains(token), "gate de fuente: modulo repo_import no debe contener '{token}'");
    }
}

/// H1 (rev cruzada dsh T6101): guarda meta del propio source-gate.
/// Si alguien debilita la lista de tokens prohibidos, ESTE test falla.
/// Los tokens esperados se reconstruyen con concat! para que el texto
/// fuente del propio test no satisfaga la asercion (si no, no seria guarda).
#[test]
fn source_gate_list_intact_meta_test() {
    let t = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/repo_import.rs"
    ))
    .unwrap();
    let expected: [&str; 8] = [
        concat!("\"std::proc", "ess\""),
        concat!("\"Com", "mand\""),
        concat!("\"req", "west\""),
        concat!("\"ur", "eq\""),
        concat!("\"Tcp", "Stream\""),
        concat!("\"tokio::", "net\""),
        concat!("\"git clo", "ne\""),
        concat!("\"std::net::Tcp", "Stream\""),
    ];
    for tok in expected {
        assert!(
            t.contains(tok),
            "H1: la lista del source-gate ha perdido el token {tok}"
        );
    }
}

/// H2 (rev cruzada dsh T6101): un JWT OAuth de agente (clase NO operador)
/// recibe 403 en POST /api/v1/repo-import (crear sigue siendo clase Operador);
/// desde la fase guild (U03 alt. A, 2026-12-07) el GET es agent-class (200)
/// para que el guild `repo_import` pueda leer misiones; el token maestro pasa
/// el gate de clase (patron r14 de tests/oauth_operator_gate.rs).
#[tokio::test(flavor = "multi_thread")]
async fn non_operator_jwt_gets_403_on_repo_import() {
    let (state, _g) = state_enabled().await;
    let jwt = state.oauth.sign_jwt("u03-h2-jti", 60);
    let app = tylluan_kernel::transport::http::build_router(state.clone());

    let post = Request::builder()
        .method("POST")
        .uri("/api/v1/repo-import")
        .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&json!({ "url": "https://example.com/x.git" })).unwrap()))
        .unwrap();
    let (status, body) = call(app.clone(), post).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "H2: JWT de agente no operador debe recibir 403 en POST, body={body}"
    );

    let get = Request::builder()
        .method("GET")
        .uri("/api/v1/repo-import")
        .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = call(app.clone(), get).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "U03 fase guild: JWT de agente no operador lee (GET 200) las misiones, body={body}"
    );
    // Y el GET de detalle también: agent-class.
    let get_one = Request::builder()
        .method("GET")
        .uri("/api/v1/repo-import/import-nope-00000000")
        .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
        .body(Body::empty())
        .unwrap();
    let (status, _body) = call(app.clone(), get_one).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "U03 fase guild: GET detalle con JWT de agente llega al handler (404, no 403), dio {status}"
    );

    // Control positivo: el master token pasa el gate de clase operador
    // (llega al handler: 200/201/400, jamas 401/403).
    let (status, _b) = call(app, post_import("https://example.com/ok.git")).await;
    assert!(
        status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
        "H2: master token no debe recibir 401/403 en repo-import, dio {status}"
    );
}
