//! U-KERNEL-COLGADO (TL T7421 opcion 1): device_status NO arranca la guild vision.
//! Test de integracion de GET /api/v1/config/device/status: la entrada de la guild
//! vision es null honesto (no se consulta) + el estado configurado. Kernel de prueba
//! (support::test_state_custom); NUNCA el puerto 47004.

mod support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::middleware;
use serde_json::Value;
use tower::ServiceExt;

use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use tylluan_kernel::transport::http::auth;
use tylluan_kernel::transport::http::HttpState;

const MASTER: &str = "test-master-token-device";

fn test_data_dir() -> &'static std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("tylluan_device_test_data_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &d) };
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", d.join("guild_audit_test.db")) };
        d
    })
}

static CFG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn state_enabled() -> (Arc<HttpState>, tokio::sync::MutexGuard<'static, ()>) {
    test_data_dir();
    let guard = CFG_LOCK.lock().await;
    let st = support::test_state_custom("device", Some(MASTER.to_string()), false).await;
    (st, guard)
}

fn build_app(state: Arc<HttpState>) -> axum::Router {
    axum::Router::new()
        .merge(api_v1_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth_middleware,
        ))
        .with_state(state)
}

fn authed_as(token: &str, req: Request<Body>, body: &Value) -> Request<Body> {
    let mut req = req;
    req.headers_mut().insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    req.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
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

#[tokio::test(flavor = "multi_thread")]
async fn device_status_no_arranca_la_guild_vision() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    let req = authed_as(
        MASTER,
        Request::builder().method("GET").uri("/api/v1/config/device/status").body(Body::empty()).unwrap(),
        &Value::Null,
    );
    let (status, body) = call(app, req).await;
    assert_eq!(status, StatusCode::OK);
    // El estado configurado esta presente (el estado configurado del dispositivo).
    assert!(body["configured_device"].is_string(), "el estado configurado esta presente");
    // La entrada de la guild vision es null honesto (no se consulta, no se arranca la guild).
    assert!(body["guilds"]["vision"].is_null(), "la entrada de la guild vision es null honesto (no se consulta)");
}
