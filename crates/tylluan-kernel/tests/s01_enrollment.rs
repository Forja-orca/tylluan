//! S01: enrolment with operator approval, against the real router with `dev_mode = false`.
//!
//! One test per binary on purpose: the config path override and the pending table are global.
//! Every assertion below is a safeguard; removing the safeguard must make this test fail.
mod support;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::auth::{resolve_agent_id_for_token, resolve_role_for_token};
use tylluan_kernel::transport::http::{build_router, HttpState};

const MASTER: &str = "s01-operator-master";
const HOST: &str = "127.0.0.1:47216";
const LOCAL: &str = "127.0.0.1:50000";
const REMOTE: &str = "192.0.2.10:50000";

fn temp_config() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_s01_{}_{}",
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
port = 47216
dev_mode = false
allow_hf_download = false

[security]
encrypt_at_rest = false

[security.acl]
default_role = "admin"

[security.acl.roles]
admin = ["*"]
reader = ["knowledge"]
writer = ["*"]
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
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let mut request = builder.body(Body::from(body.to_string())).unwrap();
    if let Some(addr) = peer {
        let addr: SocketAddr = addr.parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(addr));
    }
    let response = build_router(state.clone()).oneshot(request).await.expect("router");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap_or_default();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn from_peer(path: &str, origin: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("host", HOST)
        .header("content-type", "application/json");
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    let mut request = builder.body(Body::from(body.to_string())).unwrap();
    request.extensions_mut().insert(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()));
    request
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s01_enrolment_needs_operator_approval_and_delivers_the_token_once() {
    let config = temp_config();
    let dir = config.parent().unwrap().to_path_buf();
    TylluanConfig::set_config_path_override(config.clone());
    let state = support::test_state_custom("s01", Some(MASTER.to_string()), false).await;
    let ask = r#"{"client_name":"Claude Code"}"#;
    let enroll = "/api/v1/acl/enroll";
    let claim = "/api/v1/acl/enroll/claim";
    let list = "/api/v1/acl/enroll/pending";
    let decide = "/api/v1/acl/enroll/decide";

    // Loopback only, and fail closed when the peer address is unknown.
    let (s, _) = call(&state, Method::POST, enroll, None, Some(REMOTE), ask).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a remote peer must not enrol");
    let (s, _) = call(&state, Method::POST, enroll, None, None, ask).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "no ConnectInfo must be refused");

    // Asking grants nothing.
    let (s, first) = call(&state, Method::POST, enroll, None, Some(LOCAL), ask).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{first}");
    assert!(first.get("token").is_none());
    let (id, secret) = (text(&first, "request_id"), text(&first, "claim_secret"));
    let claim_body = format!(r#"{{"request_id":"{id}","claim_secret":"{secret}"}}"#);
    let (s, _) = call(&state, Method::POST, claim, None, Some(LOCAL), &claim_body).await;
    assert_eq!(s, StatusCode::ACCEPTED, "not approved yet: no token");

    // Listing and deciding are operator only.
    let approve = |agent: &str, role: &str| {
        format!(r#"{{"request_id":"{id}","approve":true,"agent_id":"{agent}","role":"{role}"}}"#)
    };
    let (s, _) = call(&state, Method::GET, list, None, Some(LOCAL), "").await;
    assert!(s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN, "list without credential: {s}");
    let (s, _) = call(&state, Method::POST, decide, None, Some(LOCAL), &approve("claude-code", "reader")).await;
    assert!(s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN, "self approval: {s}");
    let (s, listed) = call(&state, Method::GET, list, Some(MASTER), Some(LOCAL), "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(listed["requests"][0]["code"], first["code"], "the operator can match the code");
    assert!(!listed.to_string().contains(&secret), "the claim secret is never listed");

    // Never admin, never a reserved or malformed identity.
    // "writer" is configured here with a wildcard: a grantable name is not enough.
    for (agent, role) in [("claude-code", "admin"), ("claude-code", "writer"), ("operator", "reader"), ("  ", "reader"), ("a/b", "reader")] {
        let (s, r) = call(&state, Method::POST, decide, Some(MASTER), Some(LOCAL), &approve(agent, role)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{agent}/{role} must be refused: {r}");
    }

    let before = std::fs::read_to_string(&config).expect("config");
    let (s, done) = call(&state, Method::POST, decide, Some(MASTER), Some(LOCAL), &approve("claude-code", "reader")).await;
    assert_eq!(s, StatusCode::OK, "{done}");
    assert!(done.get("token").is_none(), "the operator never sees the token");
    assert_eq!(std::fs::read_to_string(&config).expect("config"), before, "approving writes nothing");

    // A web page (it always sends Origin) can neither ask nor collect.
    for (path, body) in [(enroll, ask.to_string()), (claim, claim_body.clone())] {
        let request = from_peer(path, Some("http://127.0.0.1:5173"), &body);
        let response = build_router(state.clone()).oneshot(request).await.expect("router");
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "browser on {path}");
    }

    // Only the requester can collect it, from this machine, once.
    let wrong = format!(r#"{{"request_id":"{id}","claim_secret":"00"}}"#);
    let (s, _) = call(&state, Method::POST, claim, None, Some(LOCAL), &wrong).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "wrong secret");
    let (s, _) = call(&state, Method::POST, claim, None, Some(REMOTE), &claim_body).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "remote claim");
    let request = from_peer(claim, None, &claim_body);
    let response = build_router(state.clone()).oneshot(request).await.expect("router");
    assert_eq!(response.status(), StatusCode::OK);
    let cache = response.headers().get("cache-control").and_then(|v| v.to_str().ok());
    assert_eq!(cache, Some("no-store"));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let got: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let token = text(&got, "token");
    assert!(token.starts_with("tyll-agent-"));
    let (s, _) = call(&state, Method::POST, claim, None, Some(LOCAL), &claim_body).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "a token is delivered once");

    // It authenticates at once, with the granted identity and role.
    let acl = state.config.read().await.security.acl.clone();
    assert_eq!(resolve_agent_id_for_token(&token, &acl), "claude-code");
    assert_eq!(resolve_role_for_token(&token, &acl), "reader");
    // ...and an agent token cannot approve others.
    let (s, _) = call(&state, Method::GET, list, Some(&token), Some(LOCAL), "").await;
    assert_eq!(s, StatusCode::FORBIDDEN, "agent tokens are not operators");

    // The clear token is nowhere on disk (config, backups, audit).
    for entry in std::fs::read_dir(&dir).expect("config dir") {
        let p = entry.expect("entry").path();
        if p.is_file() {
            let content = std::fs::read_to_string(&p).unwrap_or_default();
            assert!(!content.contains(&token), "clear token found in {}", p.display());
        }
    }

    // An identity that already has a token cannot be taken again.
    let (_, second) = call(&state, Method::POST, enroll, None, Some(LOCAL), ask).await;
    let id2 = text(&second, "request_id");
    // An enrolled agent must not approve (or reject) anyone: that would let one token mint more.
    let by_agent = format!(r#"{{"request_id":"{id2}","approve":true,"agent_id":"intruder","role":"reader"}}"#);
    let (s, r) = call(&state, Method::POST, decide, Some(&token), Some(LOCAL), &by_agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an agent token must not decide: {r}");
    let again = format!(r#"{{"request_id":"{id2}","approve":true,"agent_id":"Claude-Code","role":"reader"}}"#);
    let (s, _) = call(&state, Method::POST, decide, Some(MASTER), Some(LOCAL), &again).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // A rejected request yields no token.
    let reject = format!(r#"{{"request_id":"{id2}","approve":false}}"#);
    let (s, _) = call(&state, Method::POST, decide, Some(MASTER), Some(LOCAL), &reject).await;
    assert_eq!(s, StatusCode::OK);
    let body2 = format!(r#"{{"request_id":"{id2}","claim_secret":"{}"}}"#, text(&second, "claim_secret"));
    let (s, r) = call(&state, Method::POST, claim, None, Some(LOCAL), &body2).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(r.get("token").is_none());

    // The queue is capped.
    let mut last = StatusCode::ACCEPTED;
    for _ in 0..8 {
        last = call(&state, Method::POST, enroll, None, Some(LOCAL), ask).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}
