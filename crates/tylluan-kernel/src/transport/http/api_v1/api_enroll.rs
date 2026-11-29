//! Agent enrolment with explicit operator approval (S01).
//!
//! A client asks to join, the request waits, the operator approves or rejects it, and the client
//! collects its token exactly once. Nobody types or pastes a token.
//!
//! Safeguards:
//! * `request` and `claim` only answer to a loopback TCP peer (no `ConnectInfo`, no answer);
//! * `pending` and `decide` are operator class (`auth::operator_class_required`);
//! * claiming needs the secret returned to whoever made the request (only its hash is kept);
//! * only non-wildcard roles can be granted, reserved and already-bound identities are refused;
//! * pending requests expire and are capped; tokens never reach logs or the audit trail.
//!
//! What it does not protect against: a program already running as the same OS user can read the
//! client configuration files where tokens are stored.

use axum::{extract::ConnectInfo, extract::State, http::StatusCode, response::IntoResponse, Extension};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::api_admin::{commit_config_write, new_agent_token, upsert_acl_token_toml};
use crate::transport::http::auth::acl_token_sha256;
use crate::transport::http::{HttpState, Utf8Json};

/// How long a request (or an approved, unclaimed token) stays alive.
const TTL: Duration = Duration::from_secs(600);
/// Maximum number of requests waiting for the operator at the same time.
const MAX_PENDING: usize = 5;
/// Identities that can never be handed out by enrolment.
const RESERVED_IDS: [&str; 6] = ["admin", "anonymous", "dashboard", "jose", "operator", "agent"];
/// Roles enrolment may grant. `admin` is deliberately absent.
const GRANTABLE_ROLES: [&str; 2] = ["reader", "writer"];

enum Outcome {
    Waiting,
    Approved { token: String, agent_id: String, role: String },
    Rejected,
}

struct Pending {
    client_name: String,
    code: String,
    claim_hash: String,
    created: Instant,
    outcome: Outcome,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Serialises the read-modify-write of `tylluan.toml` between two approvals.
static DECIDE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

type Reply = (StatusCode, Utf8Json<serde_json::Value>);
type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

fn reply(status: StatusCode, body: serde_json::Value) -> Reply {
    (status, Utf8Json(body))
}

fn error(status: StatusCode, code: &str, message: &str) -> Reply {
    reply(status, serde_json::json!({ "ok": false, "error": code, "message": message }))
}

fn pending() -> std::sync::MutexGuard<'static, HashMap<String, Pending>> {
    let mut map = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, p| p.created.elapsed() < TTL);
    map
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut raw = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Fail closed: a request without a socket address is not a local request.
fn is_loopback_peer(peer: &Peer) -> bool {
    matches!(peer, Some(Extension(ConnectInfo(addr))) if addr.ip().is_loopback())
}

fn not_loopback() -> Reply {
    error(StatusCode::FORBIDDEN, "loopback_only", "enrolment is only available from this machine")
}

fn clean_client_name(name: &str) -> Option<String> {
    let name = name.trim();
    let valid = (1..=40).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c));
    valid.then(|| name.to_string())
}

fn clean_agent_id(id: &str) -> Option<String> {
    let id = id.trim().to_ascii_lowercase();
    let valid = (1..=64).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c))
        && !RESERVED_IDS.contains(&id.as_str());
    valid.then_some(id)
}

#[derive(serde::Deserialize)]
pub struct EnrollRequestBody {
    #[serde(default)]
    pub client_name: String,
}

/// `POST /api/v1/acl/enroll` — ask to join. Grants nothing by itself.
pub async fn enroll_request_handler(
    peer: Peer,
    axum::Json(body): axum::Json<EnrollRequestBody>,
) -> impl IntoResponse {
    if !is_loopback_peer(&peer) {
        return not_loopback();
    }
    let Some(client_name) = clean_client_name(&body.client_name) else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_client_name",
            "client_name: 1-40 letters, digits, spaces, '.', '_' or '-'",
        );
    };
    let mut map = pending();
    let waiting = map.values().filter(|p| matches!(p.outcome, Outcome::Waiting)).count();
    if waiting >= MAX_PENDING {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_pending",
            "too many requests are waiting for approval",
        );
    }
    let request_id = random_hex(8);
    let claim_secret = random_hex(32);
    let code = random_hex(3);
    map.insert(
        request_id.clone(),
        Pending {
            client_name,
            code: code.clone(),
            claim_hash: acl_token_sha256(&claim_secret),
            created: Instant::now(),
            outcome: Outcome::Waiting,
        },
    );
    reply(
        StatusCode::ACCEPTED,
        serde_json::json!({
            "ok": true,
            "status": "pending",
            "request_id": request_id,
            "claim_secret": claim_secret,
            "code": code,
            "expires_in_secs": TTL.as_secs(),
        }),
    )
}

#[derive(serde::Deserialize)]
pub struct EnrollClaimBody {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub claim_secret: String,
}

/// `POST /api/v1/acl/enroll/claim` — collect the token, once.
pub async fn enroll_claim_handler(
    peer: Peer,
    axum::Json(body): axum::Json<EnrollClaimBody>,
) -> impl IntoResponse {
    if !is_loopback_peer(&peer) {
        return not_loopback();
    }
    let mut map = pending();
    let hash = acl_token_sha256(&body.claim_secret);
    let waiting = match map.get(&body.request_id) {
        Some(p) if p.claim_hash == hash => matches!(p.outcome, Outcome::Waiting),
        _ => return error(StatusCode::NOT_FOUND, "unknown_request", "unknown or expired request"),
    };
    if waiting {
        return reply(StatusCode::ACCEPTED, serde_json::json!({ "ok": true, "status": "pending" }));
    }
    match map.remove(&body.request_id).map(|p| p.outcome) {
        Some(Outcome::Approved { token, agent_id, role }) => reply(
            StatusCode::OK,
            serde_json::json!({
                "ok": true,
                "status": "approved",
                "agent_id": agent_id,
                "role": role,
                "token": token,
            }),
        ),
        _ => error(StatusCode::FORBIDDEN, "rejected", "the operator rejected this request"),
    }
}

/// `GET /api/v1/acl/enroll/pending` — operator class.
pub async fn enroll_pending_handler() -> impl IntoResponse {
    let map = pending();
    let requests: Vec<serde_json::Value> = map
        .iter()
        .filter(|(_, p)| matches!(p.outcome, Outcome::Waiting))
        .map(|(id, p)| {
            serde_json::json!({
                "request_id": id,
                "client_name": p.client_name,
                "code": p.code,
                "age_secs": p.created.elapsed().as_secs(),
            })
        })
        .collect();
    reply(StatusCode::OK, serde_json::json!({ "ok": true, "requests": requests }))
}

#[derive(serde::Deserialize)]
pub struct EnrollDecideBody {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub role: Option<String>,
}

fn is_waiting(request_id: &str) -> bool {
    matches!(pending().get(request_id).map(|p| &p.outcome), Some(Outcome::Waiting))
}

fn set_outcome(request_id: &str, outcome: Outcome) {
    if let Some(p) = pending().get_mut(request_id) {
        p.created = Instant::now();
        p.outcome = outcome;
    }
}

/// `POST /api/v1/acl/enroll/decide` — operator class. Approving issues the token.
pub async fn enroll_decide_handler(
    State(state): State<Arc<HttpState>>,
    axum::Json(body): axum::Json<EnrollDecideBody>,
) -> impl IntoResponse {
    let _serial = DECIDE.lock().await;
    if !is_waiting(&body.request_id) {
        return error(StatusCode::NOT_FOUND, "unknown_request", "no such request waiting");
    }
    if !body.approve {
        set_outcome(&body.request_id, Outcome::Rejected);
        return reply(StatusCode::OK, serde_json::json!({ "ok": true, "status": "rejected" }));
    }
    let Some(agent_id) = clean_agent_id(&body.agent_id) else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "agent_id: 1-64 of a-z, 0-9, '-', '_' and not a reserved name",
        );
    };
    let role = body.role.as_deref().unwrap_or("reader").trim().to_string();
    let acl = state.config.read().await.security.acl.clone();
    let narrow = acl.roles.get(&role).is_some_and(|tools| !tools.iter().any(|t| t == "*"));
    if !GRANTABLE_ROLES.contains(&role.as_str()) || !narrow {
        return error(
            StatusCode::BAD_REQUEST,
            "role_not_grantable",
            "enrolment grants only the 'reader' or 'writer' role",
        );
    }
    if acl.token_agent_bindings.values().any(|bound| bound.eq_ignore_ascii_case(&agent_id)) {
        return error(
            StatusCode::CONFLICT,
            "agent_id_taken",
            "that identity already has a token; revoke it first",
        );
    }

    let path = super::config_safe::config_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "config_read_failed", "cannot read config");
    };
    let token = new_agent_token();
    let (new_raw, diff, fingerprint) =
        match upsert_acl_token_toml(&raw, &token, &agent_id, &role, None) {
            Ok(result) => result,
            Err((status, message)) => return error(status, "acl_update_failed", &message),
        };
    let Ok(backup) = super::config_safe::backup_and_prune_if_exists(&path) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", "cannot back up config");
    };
    if commit_config_write(&path, true, &new_raw).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "write_failed", "cannot write config");
    }
    let keys = super::config_safe::file_change_keys(Some(&raw), &new_raw).unwrap_or_default();
    super::config_safe::audit_change_with_backup(
        &diff,
        backup.as_deref(),
        &keys,
        "POST /api/v1/acl/enroll/decide",
        "acl_enroll",
    );
    if crate::config::TylluanConfig::reload().await.is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "saved_reload_failed", "saved, reload failed");
    }
    set_outcome(
        &body.request_id,
        Outcome::Approved { token, agent_id: agent_id.clone(), role: role.clone() },
    );
    reply(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "status": "approved",
            "agent_id": agent_id,
            "role": role,
            "fingerprint": fingerprint,
        }),
    )
}
