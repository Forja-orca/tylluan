//! M04/F9-2 primer incremento (ADR-026): tests de la REST de solo lectura
//! /api/v1/workspace/* sobre el WorkspaceStore de F9-0. Kernel de prueba en
//! memoria; DATA_DIR propio temporal (TYLLUAN_DATA_DIR); NUNCA el puerto 47004.

mod support;

use std::sync::Arc;
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::middleware;
use serde_json::{json, Value};
use tower::ServiceExt;

use tylluan_kernel::transport::http::HttpState;
use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use tylluan_kernel::transport::http::auth;
use tylluan_kernel::workspace::{ClaimOutcome, TaskSpec, WorkspaceStore};

const MASTER: &str = "test-master-token-f9";

fn test_data_dir() -> &'static std::path::PathBuf {
    static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("tylluan_f9_test_data_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &d) };
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", d.join("guild_audit_test.db")) };
        d
    })
}

/// El config es global al proceso; serializo los tests que lo mutan.
static CFG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn state_with_workspace(enabled: bool) -> (Arc<HttpState>, tokio::sync::MutexGuard<'static, ()>) {
    test_data_dir();
    let guard = CFG_LOCK.lock().await;
    let st = support::test_state_custom("f9", Some(MASTER.to_string()), false).await;
    {
        st.config.write().await.workspace.enabled = enabled;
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

fn get(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-agent-id", "deep-test")
        .body(Body::empty())
        .unwrap()
}

async fn call(app: axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

/// Con [workspace] enabled=false (default) todas las rutas responden 404.
/// Mutacion: quitar el gate `disabled()` en api_workspace.rs pone este test en rojo.
#[tokio::test(flavor = "multi_thread")]
async fn workspace_rest_404_cuando_esta_apagada() {
    let (state, _g) = state_with_workspace(false).await;
    let app = build_app(state);
    for p in [
        "/api/v1/workspace/status".to_string(),
        "/api/v1/workspace/tasks".to_string(),
        "/api/v1/workspace/claims".to_string(),
        "/api/v1/workspace/agents".to_string(),
        "/api/v1/workspace/events".to_string(),
    ] {
        let (status, body) = call(app.clone(), get(&p, MASTER)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{p} apagada debe ser 404, body={body}");
        assert!(body["error"].as_str().unwrap().contains("disabled"), "{p}: {body}");
    }
}

/// Encendida, la REST devuelve tareas, reclamos y eventos reales del store.
#[tokio::test(flavor = "multi_thread")]
async fn workspace_rest_devuelve_tasks_claims_y_eventos() {
    let (state, _g) = state_with_workspace(true).await;
    // Datos de ejemplo via el store (mismo DATA_DIR que el handler).
    let store = WorkspaceStore::open_default().unwrap();
    let now = 1_700_000_000_000i64;
    store.create_task(now, &TaskSpec::new("f9-t1", "entregas/F9-*/**")).unwrap();
    let outcome = store.claim("deep-test", "f9-t1", "entregas/F9-*/**", now).unwrap();
    assert!(matches!(outcome, ClaimOutcome::Claimed(_)), "{outcome:?}");
    store.heartbeat("deep-test", "f9-t1", now + 1).unwrap();
    let app = build_app(state);

    let (status, body) = call(app.clone(), get("/api/v1/workspace/status", MASTER)).await;
    assert_eq!(status, StatusCode::OK, "status body={body}");
    assert_eq!(body["enabled"], true);
    assert!(body["event_count"].as_i64().unwrap() >= 3, "created+claimed+heartbeat: {body}");

    let (status, body) = call(app.clone(), get("/api/v1/workspace/tasks", MASTER)).await;
    assert_eq!(status, StatusCode::OK, "tasks body={body}");
    let tasks = body["tasks"].as_array().unwrap();
    assert!(tasks.iter().any(|t| t["id"] == "f9-t1"), "tasks={body}");

    let (status, body) = call(app.clone(), get("/api/v1/workspace/tasks?status=queued", MASTER)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["tasks"].as_array().unwrap().iter().all(|t| t["status"] == "queued"), "filtro status: {body}");

    let (status, body) = call(app.clone(), get("/api/v1/workspace/claims", MASTER)).await;
    assert_eq!(status, StatusCode::OK, "claims body={body}");
    assert!(body["claims"].as_array().unwrap().iter().any(|c| c["task_id"] == "f9-t1"), "claims={body}");

    let (status, body) = call(app.clone(), get("/api/v1/workspace/agents", MASTER)).await;
    assert_eq!(status, StatusCode::OK, "agents body={body}");
    assert!(body["agents"].as_array().unwrap().iter().any(|a| a["id"] == "deep-test"), "agents={body}");

    let (status, body) = call(app.clone(), get("/api/v1/workspace/events?limit=10", MASTER)).await;
    assert_eq!(status, StatusCode::OK, "events body={body}");
    assert!(body["events"].as_array().unwrap().len() >= 3, "events={body}");
}

/// La REST es agent-class (GET con JWT de agente -> 200) y de SOLO lectura:
/// POST sobre /api/v1/workspace/tasks no tiene ruta en F9-2 v1 -> 405.
#[tokio::test(flavor = "multi_thread")]
async fn workspace_rest_es_agent_class_y_sin_escritura() {
    let (state, _g) = state_with_workspace(true).await;
    let jwt = state.oauth.sign_jwt("f9-jti", 60);
    let app = build_app(state);

    let (status, body) = call(app.clone(), get("/api/v1/workspace/tasks", &jwt)).await;
    assert_eq!(status, StatusCode::OK, "JWT de agente lee (GET agent-class), body={body}");

    let post = Request::builder()
        .method("POST")
        .uri("/api/v1/workspace/tasks")
        .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&json!({ "id": "x" })).unwrap()))
        .unwrap();
    let (status, _b) = call(app.clone(), post).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "F9-2 v1 es solo lectura: POST debe ser 405, dio {status}");
}
/// F9-2-NITS nit 1: `init_schema` se ejecuta UNA vez al abrir el store cacheado,
/// no en cada GET. Antes del fix (open por peticion) suma +1 por GET -> falla.
#[tokio::test(flavor = "multi_thread")]
async fn nit1_init_schema_no_se_reejecuta_en_cada_get() {
    let (state, _g) = state_with_workspace(true).await;
    let app = build_app(state);
    let (s, _) = call(app.clone(), get("/api/v1/workspace/status", MASTER)).await;
    assert_eq!(s, StatusCode::OK);
    let base = tylluan_kernel::workspace::INIT_SCHEMA_CALLS.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..5 {
        let (s, _) = call(app.clone(), get("/api/v1/workspace/tasks", MASTER)).await;
        assert_eq!(s, StatusCode::OK);
    }
    let after = tylluan_kernel::workspace::INIT_SCHEMA_CALLS.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        after.saturating_sub(base) <= 1,
        "nit1: init_schema se re-ejecuta por GET ({base} -> {after})"
    );
}
