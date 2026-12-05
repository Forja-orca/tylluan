//! U67f — query-string credentials are rejected by default on every route
//! except the documented SSE fallback (`/sse`, `/sse/download` and the
//! `/messages` endpoint of a live SSE session).
//!
//! Runs on the REAL production router (`build_router`) so the rejection is
//! exercised where it lives (bearer middleware), not as a pure function.
//! The header path and the operator opt-in (`security.allow_query_token`)
//! are positive controls: without them a blanket 401 would pass the suite.

mod support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use tokio::sync::RwLock;
use tower::ServiceExt;
use tylluan_kernel::transport::http::build_router;

const MASTER: &str = "master-test-token";

async fn app_with_master(tag: &str) -> axum::Router {
    let state = support::test_state_custom(tag, Some(MASTER.to_string()), false).await;
    build_router(state)
}

/// Same state, but with a PRIVATE config Arc where `allow_query_token` is on.
///
/// `TylluanConfig::load_cached()` is a process-wide `OnceLock`: every state
/// built here shares the SAME `Arc<RwLock<TylluanConfig>>`. The harness runs
/// the tests of one binary in parallel, so flipping the flag on that shared
/// object in the opt-in test would also authorize the rejection tests (it did:
/// they failed with the handler's answer, not the middleware 401). Swapping in
/// a private Arc keeps each test self-contained.
async fn app_with_allow_query_token(tag: &str) -> axum::Router {
    let mut state = support::test_state_custom(tag, Some(MASTER.to_string()), false).await;
    let mut config = state.config.read().await.clone();
    config.security.allow_query_token = true;
    Arc::get_mut(&mut state)
        .expect("test state must have a single owner")
        .config = Arc::new(RwLock::new(config));
    build_router(state)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::from("{}")).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8192).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Default policy: both `?token=` and `?Authorization=` are rejected with 401
/// `query_token_rejected` on the MCP routes (never reaches the handler).
#[tokio::test(flavor = "multi_thread")]
async fn u67f_query_token_is_rejected_on_mcp_routes_by_default() {
    let app = app_with_master("u67f_query_reject").await;
    for path in ["/mcp", "/messages", "/api/v1/mcp"] {
        for param in ["token", "Authorization"] {
            let uri = format!("{path}?{param}={MASTER}");
            let (status, body) = send(&app, "POST", &uri, None).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{uri} must reject the query token, body: {body}"
            );
            assert!(
                body.contains("\"query_token_rejected\""),
                "{uri} must answer query_token_rejected, body: {body}"
            );
        }
    }
}

/// The fix is not a blanket rejection: the same token in the header still
/// authenticates (handler-level answer, no 401 from the middleware).
#[tokio::test(flavor = "multi_thread")]
async fn u67f_header_bearer_still_authenticates() {
    let app = app_with_master("u67f_header_ok").await;
    let (status, body) = send(&app, "POST", "/mcp", Some(MASTER)).await;
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "Authorization header must still authenticate, body: {body}"
    );
    assert!(
        !body.contains("query_token_rejected"),
        "header path must not hit query_token_rejected, body: {body}"
    );
}

/// Guard: the documented SSE fallback keeps accepting the query token because
/// EventSource clients cannot set a custom header.
#[tokio::test(flavor = "multi_thread")]
async fn u67f_sse_fallback_keeps_the_query_token() {
    let app = app_with_master("u67f_sse_fallback").await;

    // T6069: `/sse?token=` must keep answering 200 with no header.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/sse?token={MASTER}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "/sse?token= must keep authenticating (SSE fallback)"
    );

    // `/sse/download` is exempt too; without download params the handler may
    // answer a 4xx, but it must never be the middleware's 401.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/sse/download?token={MASTER}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !matches!(resp.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "/sse/download?token= must keep authenticating, got {}",
        resp.status()
    );
}

/// The SSE fallback has two legs: the GET that authenticates and the POST to
/// the endpoint it advertises (`/messages?sessionId=..&token=..`, sse.rs).
/// Both must keep working for clients that cannot set a header; the exemption
/// is tied to the live session, so a bare `POST /messages?token=..` (first
/// test) is still rejected.
#[tokio::test(flavor = "multi_thread")]
async fn u67f_live_sse_session_keeps_its_messages_endpoint() {
    let app = app_with_master("u67f_sse_messages").await;
    let session = "u67f-live-sse-session";

    // Leg 1: the documented SSE fallback creates the session.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/sse?token={MASTER}&sessionId={session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "/sse?token= must answer 200");
    // The body is an endless event stream; the session is already registered.
    drop(resp);

    // Leg 2: the advertised endpoint accepts the session's query token.
    let uri = format!("/messages?sessionId={session}&token={MASTER}");
    let (status, body) = send(&app, "POST", &uri, None).await;
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "{uri} must keep working for the live SSE session, body: {body}"
    );
    assert!(
        !body.contains("query_token_rejected"),
        "{uri} must not hit query_token_rejected, body: {body}"
    );

    // Same shape with a session that does not exist: rejected.
    let uri = format!("/messages?sessionId=no-such-session&token={MASTER}");
    let (status, body) = send(&app, "POST", &uri, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "{uri} (no live session) must reject the query token, body: {body}"
    );
    assert!(
        body.contains("\"query_token_rejected\""),
        "{uri} must answer query_token_rejected, body: {body}"
    );
}

/// Positive control for the operator opt-in: `allow_query_token = true`
/// restores the pre-U67f fallback on non-SSE routes.
#[tokio::test(flavor = "multi_thread")]
async fn u67f_allow_query_token_opt_in_restores_the_fallback() {
    let app = app_with_allow_query_token("u67f_query_allow").await;

    let (status, body) = send(&app, "POST", &format!("/mcp?token={MASTER}"), None).await;
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "allow_query_token=true must restore the legacy fallback, body: {body}"
    );
    assert!(
        !body.contains("query_token_rejected"),
        "opt-in must not hit query_token_rejected, body: {body}"
    );
}
