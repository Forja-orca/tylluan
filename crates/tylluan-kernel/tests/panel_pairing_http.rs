//! Emparejamiento del panel por codigo (U-TOKEN-EMPAREJAMIENTO, clase A),
//! contra el router real de produccion (`build_router`).
//!
//! Aceptacion: canjear el codigo da la MISMA sesion de operador que el login
//! con token maestro; un codigo usado, ajeno o tras 5 fallos no da sesion; el
//! codigo y el token maestro no vuelven en ninguna respuesta; el canje queda
//! cerrado con `dev_mode`, sin token maestro o con `panel_session` apagado, y
//! en esos casos NO gasta el codigo.

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::Arc;
use std::time::Instant;
use tower::ServiceExt;
use tylluan_kernel::transport::http::HttpState;
use tylluan_kernel::transport::http::pairing::{MAX_FAILURES, Phase};

const MASTER: &str = "token-maestro-de-prueba-emparejamiento";

struct Resp {
    status: StatusCode,
    body: String,
    set_cookie: Option<String>,
}

async fn app_with(
    tag: &str,
    token: Option<&str>,
    dev_mode: bool,
    panel_enabled: bool,
) -> (axum::Router, Arc<HttpState>, String) {
    let mut state =
        support::test_state_custom(tag, token.map(str::to_string), dev_mode).await;
    {
        let mut config = tylluan_kernel::config::TylluanConfig::default();
        config.security.panel_session.enabled = panel_enabled;
        config.security.panel_session.csrf_protection = true;
        config.security.panel_session.ttl_hours = 12;
        config.security.panel_session.cookie_secure = false;
        let owned = Arc::get_mut(&mut state).expect("estado recien creado");
        owned.config = Arc::new(tokio::sync::RwLock::new(config));
    }
    // Lo que hace `arm_if_applicable` al arrancar, sin imprimir en el test.
    let code = state.pairing.arm(Instant::now());
    let app = tylluan_kernel::transport::http::build_router(state.clone());
    (app, state, code)
}

async fn closed_app(tag: &str) -> (axum::Router, Arc<HttpState>, String) {
    app_with(tag, Some(MASTER), false, true).await
}

async fn send(app: &axum::Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.expect("router no panica");
    let status = res.status();
    let set_cookie = res
        .headers()
        .get(axum::http::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap_or_default();
    Resp { status, body: String::from_utf8_lossy(&bytes).to_string(), set_cookie }
}

fn pair_req(code: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v1/panel/session/pair")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "code": code }).to_string()))
        .unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap()
}

fn wrong(code: &str) -> String {
    let mut chars: Vec<char> = code.chars().collect();
    chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
    chars.into_iter().collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn canjear_el_codigo_da_la_misma_sesion_de_operador_que_el_login() {
    let (app, _state, code) = closed_app("pair-ok").await;

    let resp = send(&app, pair_req(&code)).await;
    assert_eq!(resp.status, StatusCode::OK, "canje: {}", resp.body);
    let set_cookie = resp.set_cookie.clone().expect("el canje emite cookie");
    assert!(set_cookie.contains("HttpOnly"), "HttpOnly: {set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "SameSite=Strict: {set_cookie}");
    assert!(!resp.body.contains(&code), "el codigo no vuelve en la respuesta");
    assert!(!resp.body.contains(MASTER), "el maestro no vuelve al navegador");
    assert!(!set_cookie.contains(&code) && !set_cookie.contains(MASTER));
    let parsed: serde_json::Value = serde_json::from_str(&resp.body).unwrap();
    assert_eq!(parsed["auth_kind"], "panel_session");
    assert!(parsed["csrf_token"].as_str().is_some_and(|c| !c.is_empty()));

    // La cookie sirve: /me la reconoce como sesion de panel.
    let cookie = set_cookie.split(';').next().unwrap().trim().to_string();
    let me = send(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/v1/panel/session/me")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(me.status, StatusCode::OK, "me: {}", me.body);
    assert!(me.body.contains("panel_session"));
    assert!(!me.body.contains(&code));
}

#[tokio::test(flavor = "multi_thread")]
async fn el_codigo_es_de_un_solo_uso() {
    let (app, state, code) = closed_app("pair-un-uso").await;
    assert_eq!(send(&app, pair_req(&code)).await.status, StatusCode::OK);
    let segundo = send(&app, pair_req(&code)).await;
    assert_eq!(segundo.status, StatusCode::UNAUTHORIZED);
    assert!(segundo.set_cookie.is_none(), "el segundo canje no emite cookie");
    assert_eq!(state.pairing.phase(Instant::now()), Phase::Used);
}

#[tokio::test(flavor = "multi_thread")]
async fn un_codigo_ajeno_da_401_generico_sin_cookie_y_no_gasta_el_bueno() {
    let (app, _state, code) = closed_app("pair-ajeno").await;
    for malo in [wrong(&code), "ZZZZZZZZ".to_string(), String::new(), "x".repeat(4096)] {
        let resp = send(&app, pair_req(&malo)).await;
        assert_eq!(resp.status, StatusCode::UNAUTHORIZED, "codigo {:?}", malo.len());
        assert!(resp.set_cookie.is_none());
        assert!(resp.body.contains("invalid_code"));
        assert!(!resp.body.contains(&code), "la respuesta no filtra el codigo vigente");
    }
    // 3 fallos (< 5): el bueno sigue entrando.
    assert_eq!(send(&app, pair_req(&code)).await.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn el_quinto_fallo_bloquea_con_429_y_ni_el_codigo_bueno_entra() {
    let (app, state, code) = closed_app("pair-fuerza-bruta").await;
    for i in 1..MAX_FAILURES {
        let r = send(&app, pair_req(&wrong(&code))).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "fallo {i}");
    }
    let quinto = send(&app, pair_req(&wrong(&code))).await;
    assert_eq!(quinto.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(quinto.body.contains("too_many_attempts"));

    let bueno = send(&app, pair_req(&code)).await;
    assert_eq!(bueno.status, StatusCode::TOO_MANY_REQUESTS, "bloqueado: ni el bueno entra");
    assert!(bueno.set_cookie.is_none());
    assert_eq!(state.pairing.phase(Instant::now()), Phase::Locked);
}

#[tokio::test(flavor = "multi_thread")]
async fn canjes_simultaneos_del_mismo_codigo_dan_exactamente_una_sesion() {
    let (app, _state, code) = closed_app("pair-carrera").await;
    let mut tasks = Vec::new();
    for _ in 0..24 {
        let (app, code) = (app.clone(), code.clone());
        tasks.push(tokio::spawn(async move { send(&app, pair_req(&code)).await }));
    }
    let mut ok = 0;
    let mut cookies = 0;
    for t in tasks {
        let r = t.await.unwrap();
        if r.status == StatusCode::OK {
            ok += 1;
        }
        if r.set_cookie.is_some() {
            cookies += 1;
        }
    }
    assert_eq!(ok, 1, "solo un canje gana");
    assert_eq!(cookies, 1, "y solo uno recibe cookie");
}

#[tokio::test(flavor = "multi_thread")]
async fn con_dev_mode_el_canje_esta_cerrado_y_no_gasta_el_codigo() {
    let (app, state, code) = app_with("pair-dev", Some(MASTER), true, true).await;
    let r = send(&app, pair_req(&code)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("dev_mode"));
    assert!(r.set_cookie.is_none());
    assert_eq!(state.pairing.phase(Instant::now()), Phase::Pending, "no se gasto");
}

#[tokio::test(flavor = "multi_thread")]
async fn sin_token_maestro_no_hay_emparejamiento() {
    let (app, state, code) = app_with("pair-sin-token", None, false, true).await;
    let r = send(&app, pair_req(&code)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("no_master_token"));
    assert!(r.set_cookie.is_none());
    assert_eq!(state.pairing.phase(Instant::now()), Phase::Pending);
}

#[tokio::test(flavor = "multi_thread")]
async fn con_panel_session_apagado_el_canje_da_403_y_no_gasta_el_codigo() {
    let (app, state, code) = app_with("pair-apagado", Some(MASTER), false, false).await;
    let r = send(&app, pair_req(&code)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("panel_session_disabled"));
    assert!(r.set_cookie.is_none());
    assert_eq!(state.pairing.phase(Instant::now()), Phase::Pending);
}

#[tokio::test(flavor = "multi_thread")]
async fn sin_armar_el_emparejamiento_nada_entra() {
    let mut state =
        support::test_state_custom("pair-sin-armar", Some(MASTER.to_string()), false).await;
    {
        let owned = Arc::get_mut(&mut state).expect("estado recien creado");
        owned.config = Arc::new(tokio::sync::RwLock::new(
            tylluan_kernel::config::TylluanConfig::default(),
        ));
    }
    let app = tylluan_kernel::transport::http::build_router(state);
    let r = send(&app, pair_req("ABCDEFGH")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.set_cookie.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn el_estado_informa_sin_revelar_nada_del_codigo() {
    let (app, _state, code) = closed_app("pair-estado").await;
    let pendiente = send(&app, get("/api/v1/panel/session/pair/status")).await;
    assert_eq!(pendiente.status, StatusCode::OK, "status es publico: {}", pendiente.body);
    let v: serde_json::Value = serde_json::from_str(&pendiente.body).unwrap();
    assert_eq!(v["state"], "pending");
    assert!(v["expires_in_secs"].as_u64().is_some_and(|s| s > 0 && s <= 300));
    assert!(!pendiente.body.contains(&code));

    assert_eq!(send(&app, pair_req(&code)).await.status, StatusCode::OK);
    let usado = send(&app, get("/api/v1/panel/session/pair/status")).await;
    let v: serde_json::Value = serde_json::from_str(&usado.body).unwrap();
    assert_eq!(v["state"], "used");
    assert!(!usado.body.contains(&code));
}

#[tokio::test(flavor = "multi_thread")]
async fn el_estado_distingue_dev_mode_y_deshabilitado() {
    let (app, _s, _c) = app_with("pair-st-dev", Some(MASTER), true, true).await;
    let v: serde_json::Value =
        serde_json::from_str(&send(&app, get("/api/v1/panel/session/pair/status")).await.body)
            .unwrap();
    assert_eq!(v["state"], "dev_mode");

    let (app, _s, _c) = app_with("pair-st-off", Some(MASTER), false, false).await;
    let v: serde_json::Value =
        serde_json::from_str(&send(&app, get("/api/v1/panel/session/pair/status")).await.body)
            .unwrap();
    assert_eq!(v["state"], "disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn el_login_con_token_maestro_sigue_funcionando_tras_emparejar() {
    // El emparejamiento no sustituye ni rompe la entrada clasica.
    let (app, _state, code) = closed_app("pair-convive").await;
    assert_eq!(send(&app, pair_req(&code)).await.status, StatusCode::OK);
    let login = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({ "token": MASTER }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "login: {}", login.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn el_canje_rota_un_id_de_sesion_fijado_por_un_tercero() {
    // Mutacion M5 (U-EMPAREJA-REVISION): quitar session.cycle_id() de
    // start_operator_session compila y pasa las suites anteriores: nadie
    // verificaba la rotacion del id. Aqui se FIJA una cookie con un id de
    // sesion real (de otra app; su store no lo conoce) y el canje debe emitir
    // un id DISTINTO: un id fijado por un tercero nunca se convierte en
    // sesion de operador.
    let (app1, _s1, code1) = closed_app("pair-fix-a").await;
    let resp1 = send(&app1, pair_req(&code1)).await;
    assert_eq!(resp1.status, StatusCode::OK);
    let fija = resp1
        .set_cookie
        .clone()
        .expect("el canje de la app 1 emite cookie")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string();
    assert!(!fija.is_empty());

    let (app2, _s2, code2) = closed_app("pair-fix-b").await;
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/panel/session/pair")
        .header("content-type", "application/json")
        .header("cookie", fija.as_str())
        .body(Body::from(serde_json::json!({ "code": code2 }).to_string()))
        .unwrap();
    let resp2 = send(&app2, req).await;
    assert_eq!(resp2.status, StatusCode::OK, "canje con cookie fijada: {}", resp2.body);
    let emitida = resp2
        .set_cookie
        .clone()
        .expect("el canje emite cookie nueva")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(
        emitida, fija,
        "el id de sesion debe ROTAR al convertir la sesion en operador (session fixation)"
    );

    // Y el id fijado, por si solo, no reconoce sesion de operador.
    let me_req = Request::builder()
        .method("GET")
        .uri("/api/v1/panel/session/me")
        .header("cookie", fija.as_str())
        .body(Body::empty())
        .unwrap();
    let me = send(&app2, me_req).await;
    assert_ne!(me.status, StatusCode::OK, "el id fijado no debe autenticar: {}", me.body);

    // Parte B (mutacion M5): aqui el id fijado EXISTE en el store (es una
    // sesion de operador real de esta misma app). Re-login sobre esa sesion
    // DEBE rotar el id (session.cycle_id()): sin el, la cookie emitida seria
    // la misma y la sesion de operador permanece bajo el id conocido.
    let (app3, _s3, code3) = closed_app("pair-fix-c").await;
    let r1 = send(&app3, pair_req(&code3)).await;
    assert_eq!(r1.status, StatusCode::OK);
    let real = r1
        .set_cookie
        .clone()
        .expect("canje 1 emite cookie")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string();
    let login = send(
        &app3,
        Request::builder()
            .method("POST")
            .uri("/api/v1/panel/session/login")
            .header("content-type", "application/json")
            .header("cookie", real.as_str())
            .body(Body::from(serde_json::json!({ "token": MASTER }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "re-login con sesion real: {}", login.body);
    let rotada = login
        .set_cookie
        .expect("re-login emite cookie")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(rotada, real, "el re-login debe ROTAR el id de sesion (session fixation real)");
}

/// Estado SIN armar el emparejamiento, con la configuracion indicada.
async fn state_sin_armar(
    tag: &str,
    token: Option<&str>,
    dev_mode: bool,
    panel_enabled: bool,
) -> Arc<HttpState> {
    let mut state =
        support::test_state_custom(tag, token.map(str::to_string), dev_mode).await;
    let mut config = tylluan_kernel::config::TylluanConfig::default();
    config.security.panel_session.enabled = panel_enabled;
    let owned = Arc::get_mut(&mut state).expect("estado recien creado");
    owned.config = Arc::new(tokio::sync::RwLock::new(config));
    state
}

/// Hueco que la mutacion `pairing_applicable` ignora `dev_mode` dejo vivo
/// (TL, 23-dic): los demas tests arman el codigo a mano con `arm()` y nunca
/// pasan por `arm_if_applicable`, que es lo que decide si hay emparejamiento.
/// Con dev_mode, sin token maestro o con panel_session apagado NO debe armarse
/// (ni imprimirse un codigo); solo con el kernel cerrado de verdad.
#[tokio::test(flavor = "multi_thread")]
async fn arm_if_applicable_solo_arma_con_el_kernel_cerrado() {
    use tylluan_kernel::transport::http::pairing::arm_if_applicable;
    let casos: [(&str, Option<&str>, bool, bool, Phase); 4] = [
        ("arm-dev", Some(MASTER), true, true, Phase::Inactive),
        ("arm-sin-token", None, false, true, Phase::Inactive),
        ("arm-panel-off", Some(MASTER), false, false, Phase::Inactive),
        ("arm-cerrado", Some(MASTER), false, true, Phase::Pending),
    ];
    for (tag, token, dev_mode, panel, esperado) in casos {
        let state = state_sin_armar(tag, token, dev_mode, panel).await;
        let cancel = tokio_util::sync::CancellationToken::new();
        arm_if_applicable(&state, 0, cancel.clone()).await;
        assert_eq!(
            state.pairing.phase(Instant::now()),
            esperado,
            "caso {tag}: dev_mode={dev_mode} token={token:?} panel={panel}"
        );
        cancel.cancel();
    }
}

