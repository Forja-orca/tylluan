//! Oleada 2 bloque 1: sesion del panel con cookie HttpOnly, contra el
//! router real de produccion (`build_router`).
//!
//! Aceptacion: XSS no lee el token (cookie HttpOnly, el maestro no
//! vuelve en ninguna respuesta), sesion revocable al instante, CSRF
//! en mutantes por cookie, Origin ajeno rechazado, bearer de agentes
//! intacto sin CSRF, e interruptores del operador que funcionan sin
//! bloquear el uso normal.

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;
use tylluan_kernel::transport::http::HttpState;

const MASTER: &str = "token-maestro-de-prueba-oleada2";

async fn app_with(
    enabled: bool,
    csrf_protection: bool,
) -> (axum::Router, Arc<HttpState>) {
    let mut state = support::test_state_custom(
        "panel-session",
        Some(MASTER.to_string()),
        false,
    )
    .await;
    // Config propia por test: el harness comparte la cacheada global y
    // los tests corren en paralelo mutando interruptores.
    {
        let mut config = tylluan_kernel::config::TylluanConfig::default();
        config.security.panel_session.enabled = enabled;
        config.security.panel_session.csrf_protection = csrf_protection;
        config.security.panel_session.ttl_hours = 12;
        config.security.panel_session.cookie_secure = false;
        let owned = Arc::get_mut(&mut state).expect("estado recien creado");
        owned.config = Arc::new(tokio::sync::RwLock::new(config));
    }
    let app = tylluan_kernel::transport::http::build_router(state.clone());
    (app, state)
}

struct Resp {
    status: StatusCode,
    body: String,
    set_cookie: Option<String>,
    cache_control: Option<String>,
}

async fn send(app: &axum::Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.expect("router no panica");
    let status = res.status();
    let set_cookie = res
        .headers()
        .get(axum::http::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let cache_control = res
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap_or_default();
    Resp { status, body: String::from_utf8_lossy(&bytes).to_string(), set_cookie, cache_control }
}

fn req(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder().method(method).uri(uri)
}

fn json_body(value: serde_json::Value) -> Body {
    Body::from(value.to_string())
}

/// Login correcto -> (cookie_pair, csrf). Comprueba HttpOnly/Strict y
/// que el token maestro no aparece en la respuesta.
async fn login(app: &axum::Router) -> (String, String) {
    let resp = send(
        app,
        req("POST", "/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .header("origin", "http://127.0.0.1:47004")
            .body(json_body(serde_json::json!({ "token": MASTER })))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "login: {}", resp.body);
    assert!(!resp.body.contains(MASTER), "el maestro no vuelve al navegador");
    let set_cookie = resp.set_cookie.expect("login emite cookie");
    assert!(set_cookie.contains("HttpOnly"), "cookie HttpOnly: {set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "SameSite=Strict: {set_cookie}");
    assert!(set_cookie.contains("Path=/"), "Path=/: {set_cookie}");
    assert!(!set_cookie.contains(MASTER), "la cookie no lleva el maestro");
    let cookie_pair = set_cookie.split(';').next().unwrap().trim().to_string();
    assert!(cookie_pair.starts_with("tylluan_panel_session="));
    let parsed: serde_json::Value = serde_json::from_str(&resp.body).unwrap();
    let csrf = parsed["csrf_token"].as_str().expect("csrf en login").to_string();
    assert!(!csrf.is_empty());
    (cookie_pair, csrf)
}

#[tokio::test(flavor = "multi_thread")]
async fn panel_session_flujo_completo_y_revocable() {
    let (app, _state) = app_with(true, true).await;

    // Sin credencial: 401. Token malo en login: 401 sin cookie util.
    let resp = send(&app, req("GET", "/api/v1/panel/session/me").body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .body(json_body(serde_json::json!({ "token": "malo" })))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);

    let (cookie, csrf) = login(&app).await;

    // Lectura por cookie: ok, y /me devuelve el CSRF (recuperacion tras
    // recargar sin guardar nada en el navegador).
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me").header("cookie", &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "me: {}", resp.body);
    assert!(resp.body.contains("panel_session"));
    assert!(resp.body.contains(&csrf));

    // Ruta de operador por cookie (doctor): la sesion es clase operador.
    let resp = send(
        &app,
        req("GET", "/api/v1/doctor").header("cookie", &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "doctor por cookie: {}", resp.body);

    // Mutante por cookie SIN CSRF: 403 csrf_required (friccion solo aqui).
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/logout")
            .header("cookie", &cookie)
            .header("origin", "http://127.0.0.1:47004")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::FORBIDDEN, "sin CSRF: {}", resp.body);
    assert!(resp.body.contains("csrf_required"));

    // Mutante por cookie con Origin ajeno (CSRF clasico cross-site):
    // el guard Origin lo corta aunque llevara CSRF robado de otro sitio.
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/logout")
            .header("cookie", &cookie)
            .header("origin", "https://evil.example")
            .header("x-csrf-token", &csrf)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::FORBIDDEN, "origin ajeno: {}", resp.body);

    // La sesion sigue viva tras los intentos: logout legitimo con CSRF.
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/logout")
            .header("cookie", &cookie)
            .header("origin", "http://127.0.0.1:47004")
            .header("x-csrf-token", &csrf)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "logout: {}", resp.body);

    // Revocada en servidor: la misma cookie ya no autentica nada.
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me").header("cookie", &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED, "cookie revocada no vale");
}

#[tokio::test(flavor = "multi_thread")]
async fn bearer_de_agentes_intacto_sin_csrf_y_revoke_all() {
    let (app, _state) = app_with(true, true).await;
    let (cookie, _csrf) = login(&app).await;

    // Uso normal de agente: bearer mutante sin CSRF ni cookie, como siempre.
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/revoke-all")
            .header("authorization", format!("Bearer {MASTER}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "revoke-all por bearer: {}", resp.body);
    assert!(resp.body.contains("\"revoked\":1"), "una sesion revocada: {}", resp.body);

    // La cookie del panel murio con el revoke-all; el bearer sigue vivo.
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me").header("cookie", &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me")
            .header("authorization", format!("Bearer {MASTER}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(resp.body.contains("master_token"));
}

/// Interruptores del operador: enabled=false apaga el login por cookie
/// sin bloquear el bearer; csrf_protection=false deja mutar por cookie
/// sin cabecera CSRF (decision del operador, SameSite sigue).
#[tokio::test(flavor = "multi_thread")]
async fn interruptores_del_operador() {
    // enabled = false
    let (app, _state) = app_with(false, true).await;
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .body(json_body(serde_json::json!({ "token": MASTER })))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::FORBIDDEN);
    assert!(resp.body.contains("panel_session"), "nombra el interruptor: {}", resp.body);
    // Uso normal no bloqueado: bearer sigue entrando.
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me")
            .header("authorization", format!("Bearer {MASTER}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK);

    // csrf_protection = false
    let (app, _state) = app_with(true, false).await;
    let (cookie, _csrf) = login(&app).await;
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/logout")
            .header("cookie", &cookie)
            .header("origin", "http://127.0.0.1:47004")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "sin CSRF por decision del operador: {}", resp.body);
}

/// Ronda6-21: las respuestas con token CSRF (login/emision de sesion y
/// /me por cookie) llevan Cache-Control: no-store; sin el, un
/// navegador o proxy compartido podria cachear el token.
/// MUTACION: quitar la cabecera en start_operator_session o en
/// me_handler (cada sitio por separado) pone este test en rojo.
#[tokio::test(flavor = "multi_thread")]
async fn login_y_me_con_csrf_no_se_cachean() {
    let (app, _state) = app_with(true, true).await;
    let resp = send(
        &app,
        req("POST", "/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .header("origin", "http://127.0.0.1:47004")
            .body(json_body(serde_json::json!({ "token": MASTER })))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "login: {}", resp.body);
    assert!(resp.body.contains("csrf_token"), "el login lleva CSRF: {}", resp.body);
    // Hallazgo de deep2 (mutacion 2b del lote 101): el techo absoluto de la sesion
    // viaja en la respuesta (por defecto 168 h) y ningun test lo exigia.
    assert!(resp.body.contains("\"absolute_ttl_hours\""),
        "el login declara el techo absoluto: {}", resp.body);
    assert_eq!(resp.cache_control.as_deref(), Some("no-store"),
        "login con CSRF no cacheable");
    let cookie = resp.set_cookie.expect("login emite cookie")
        .split(';').next().unwrap().trim().to_string();
    let resp = send(
        &app,
        req("GET", "/api/v1/panel/session/me").header("cookie", &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "me: {}", resp.body);
    assert!(resp.body.contains("csrf_token"), "/me lleva CSRF: {}", resp.body);
    assert_eq!(resp.cache_control.as_deref(), Some("no-store"),
        "/me con CSRF no cacheable");
}
