//! S04 (P-1): the `dev_mode` bypass is only for a loopback TCP peer.
//!
//! Written before the fix on purpose. On `764274b6` `bearer_auth_middleware`
//! hands every non-public path to `AclAuthKind::DevBypass` as soon as
//! `dev_mode` is true (auth.rs:668-669) without ever looking at the peer
//! address, and that kind resolves to role `admin` (auth.rs:36) and also
//! satisfies the operator-class gate (auth.rs:497). The first two assertions
//! below are therefore red until the guard exists, and removing the guard's
//! loopback condition makes them red again.
mod support;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::{HttpState, build_router};

const MASTER: &str = "s04-operator-master";
const HOST: &str = "127.0.0.1:47217";
const LOCAL: &str = "127.0.0.1:50217";
const REMOTE: &str = "192.0.2.11:50217";

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"s04-peer","version":"0"}}}"#;

fn temp_config() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_s04_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("tylluan.toml");
    std::fs::write(
        &path,
        r#"[nexus]
host = "127.0.0.1"
port = 47217
dev_mode = true
allow_hf_download = false

[security]
encrypt_at_rest = false

[security.acl]
default_role = "admin"

[security.acl.roles]
admin = ["*"]
reader = ["knowledge"]
"#,
    )
    .expect("temp config");
    path
}

async fn call(
    state: &Arc<HttpState>,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    peer: Option<&str>,
    body: &str,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let mut request = builder.body(Body::from(body.to_string())).unwrap();
    if let Some(addr) = peer {
        let addr: SocketAddr = addr.parse().unwrap();
        request.extensions_mut()
            .insert(ConnectInfo(addr));
    }
    let response = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("router");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s04_dev_bypass_is_loopback_only() {
    TylluanConfig::set_config_path_override(temp_config());
    let state = support::test_state_custom("s04_open", None, true).await;

    // T1: dev_mode is on, the peer is not loopback, and there is no credential.
    let (s, body) = call(&state, Method::POST, "/mcp", None, Some(REMOTE), INIT).await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "dev_mode must not serve a remote peer: {body}"
    );

    // T2: the peer is unknown (no ConnectInfo), so the bypass must fail closed --
    // the same rule `/api/v1/acl/enroll` applies in api_enroll.rs:85-91.
    let (s, body) = call(&state, Method::POST, "/mcp", None, None, INIT).await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "an unknown peer must not get the bypass: {body}"
    );

    // T3: the developer on loopback keeps the bypass, dashboard and CLI intact.
    let (s, body) = call(&state, Method::POST, "/mcp", None, Some(LOCAL), INIT).await;
    assert_ne!(
        s,
        StatusCode::UNAUTHORIZED,
        "loopback dev lost the bypass: {s} {body}"
    );
    assert_ne!(
        s,
        StatusCode::FORBIDDEN,
        "loopback dev was gated: {s} {body}"
    );

    // Only the bypass is scoped. A remote peer carrying the master token is still
    // a legitimate operator: the guard must not turn into an IP allow-list.
    let master_state =
        support::test_state_custom("s04_master", Some(MASTER.to_string()), true).await;
    let (s, body) = call(
        &master_state,
        Method::POST,
        "/mcp",
        Some(MASTER),
        Some(REMOTE),
        INIT,
    )
    .await;
    assert_ne!(
        s,
        StatusCode::UNAUTHORIZED,
        "master token from a remote peer must authenticate: {s} {body}"
    );
    assert_ne!(
        s,
        StatusCode::FORBIDDEN,
        "master token from a remote peer was gated: {s} {body}"
    );
}
