//! Agent enrolment with explicit operator approval (S01).
//!
//! A client asks to join, the request waits, the operator approves or rejects it, and the client
//! collects its token exactly once. Nobody types or pastes a token. Approving only records the
//! decision: the token is created and written when the client collects it, so an unclaimed approval
//! leaves no credential and no taken identity behind.
//!
//! Safeguards:
//! * `request` and `claim` only answer to a loopback TCP peer (no `ConnectInfo`, no answer);
//! * `pending` and `decide` are operator class (`auth::operator_class_required`);
//! * they refuse any request carrying `Origin`: a web page cannot fill the queue;
//! * claiming needs the secret returned to whoever made the request (only its hash is kept);
//! * an approved agent gets full agent access (`pleno`, never the operator class) unless the
//!   operator picks `reader`/`writer`, or `invitado` (its own guest channel and nothing else);
//!   reserved and already-bound identities are refused;
//! * pending requests expire and are capped; tokens never reach logs or the audit trail.
//!
//! What it does not protect against: a program already running as the same OS user can read the
//! client configuration files where tokens are stored.

use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::api_admin::{commit_config_write, new_agent_token, upsert_acl_token_toml};
use crate::transport::http::auth::acl_token_sha256;
use crate::transport::http::{HttpState, Utf8Json};

/// How long a request (or an unclaimed approval) stays alive.
const TTL: Duration = Duration::from_secs(600);
/// Maximum number of requests waiting for the operator at the same time.
const MAX_PENDING: usize = 5;
/// Identities that can never be handed out by enrolment.
const RESERVED_IDS: [&str; 6] = ["admin", "anonymous", "dashboard", "jose", "operator", "agent"];
/// Limited roles enrolment may grant; they must be narrow in the config.
const GRANTABLE_ROLES: [&str; 2] = ["reader", "writer"];
/// 4.2: what an approved agent gets by default: every guild and memory. Stored as the
/// `admin` ACL role, which is still agent class: operator routes need the master token.
const FULL_ROLE: &str = "pleno";
/// 5.4: a guest from another Tylluan; only its own Coloquio channel.
const GUEST_ROLE: &str = "invitado";

/// Turns the role the operator chose into the one written to the config.
fn stored_role(choice: &str, agent_id: &str, acl: &crate::config::AclConfig) -> Option<String> {
    use crate::transport::http::auth::{GUEST_CHANNEL_PREFIX, GUEST_ROLE_PREFIX};
    match choice {
        FULL_ROLE => Some("admin".to_string()),
        GUEST_ROLE => {
            let channel = format!("{GUEST_CHANNEL_PREFIX}{agent_id}");
            (channel.len() <= 64).then(|| format!("{GUEST_ROLE_PREFIX}{channel}"))
        }
        role => (GRANTABLE_ROLES.contains(&role)
            && acl.roles.get(role).is_some_and(|tools| !tools.iter().any(|t| t == "*")))
        .then(|| role.to_string()),
    }
}

enum Outcome {
    Waiting,
    Approved { agent_id: String, role: String },
    /// A-16 (pentest): un claim está emitiendo el token AHORA. La
    /// transición Approved -> Claiming ocurre bajo el mismo lock que
    /// lee el pendiente, así dos claims concurrentes con el mismo
    /// secreto no pueden emitir dos tokens: el segundo ve `Claiming`
    /// (409) en vez de otra aprobación. Si la emisión falla, se
    /// restaura `Approved` para poder reintentar.
    Claiming { agent_id: String, role: String },
    Rejected,
}

/// Resultado de intentar reclamar un pendiente (A-16).
enum ClaimAttempt {
    Unknown,
    Waiting,
    Rejected,
    /// Otro claim concurrente ya está emitiendo.
    InProgress,
    /// Este claim ganó la carrera: emitir exactamente una vez.
    Granted { agent_id: String, role: String, client_name: String, card_name: Option<String> },
}

/// A-16: reclama atómicamente: verifica el secreto (comparación en
/// tiempo constante) y, si está aprobado, lo marca `Claiming` en la
/// misma sección crítica. Antes se leía el pendiente, se emitía el
/// token con un `await` y DESPUÉS se borraba: dos claims en paralelo
/// emitían dos credenciales para la misma identidad.
fn try_claim(map: &mut HashMap<String, Pending>, request_id: &str, claim_hash: &str) -> ClaimAttempt {
    let Some(p) = map.get_mut(request_id) else {
        return ClaimAttempt::Unknown;
    };
    if !crate::security::guard::ExecutionGuard::secure_compare(&p.claim_hash, claim_hash) {
        return ClaimAttempt::Unknown;
    }
    match &p.outcome {
        Outcome::Waiting => ClaimAttempt::Waiting,
        Outcome::Rejected => ClaimAttempt::Rejected,
        Outcome::Claiming { .. } => ClaimAttempt::InProgress,
        Outcome::Approved { agent_id, role } => {
            let granted = ClaimAttempt::Granted {
                agent_id: agent_id.clone(),
                role: role.clone(),
                client_name: p.client_name.clone(),
                card_name: p.card_name.clone(),
            };
            p.outcome = Outcome::Claiming { agent_id: agent_id.clone(), role: role.clone() };
            granted
        }
    }
}

/// A-16: si la emisión falló, el pendiente vuelve a `Approved`
/// (reintentable); si el proceso muere a mitad, caduca por TTL.
fn restore_claim(map: &mut HashMap<String, Pending>, request_id: &str) {
    if let Some(p) = map.get_mut(request_id)
        && let Outcome::Claiming { agent_id, role } = &p.outcome
    {
        let (agent_id, role) = (agent_id.clone(), role.clone());
        p.outcome = Outcome::Approved { agent_id, role };
    }
}

struct Pending {
    client_name: String,
    /// U-RT-ALTA: nombre pedido para la card (lo ve el operador al aprobar).
    card_name: Option<String>,
    code: String,
    claim_hash: String,
    created: Instant,
    outcome: Outcome,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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

/// The two routes without credential are for local programs, never for web pages.
fn refuse_caller(peer: &Peer, headers: &HeaderMap) -> Option<Reply> {
    if !is_loopback_peer(peer) {
        return Some(error(
            StatusCode::FORBIDDEN,
            "loopback_only",
            "enrolment is only available from this machine",
        ));
    }
    headers
        .contains_key(header::ORIGIN)
        .then(|| error(StatusCode::FORBIDDEN, "browser_refused", "web pages cannot enrol"))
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
    /// U-RT-ALTA: nombre pedido para la card (si no, se usa el agent_id).
    #[serde(default)]
    pub card_name: Option<String>,
}

/// `POST /api/v1/acl/enroll` — ask to join. Grants nothing by itself.
pub async fn enroll_request_handler(
    peer: Peer,
    headers: HeaderMap,
    axum::Json(body): axum::Json<EnrollRequestBody>,
) -> impl IntoResponse {
    if let Some(refusal) = refuse_caller(&peer, &headers) {
        return refusal;
    }
    // U-RT-ALTA: el nombre de la card, si se pide, con la misma higiene que client_name.
    let card_name = match &body.card_name {
        None => None,
        Some(raw) => match clean_client_name(raw) {
            Some(n) => Some(n),
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_card_name",
                    "card_name: 1-40 letters, digits, spaces, '.', '_' or '-'",
                );
            }
        },
    };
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
            card_name,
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

/// `POST /api/v1/acl/enroll/claim` — collect the token, once. This is where it is born.
pub async fn enroll_claim_handler(
    State(state): State<Arc<HttpState>>,
    peer: Peer,
    headers: HeaderMap,
    axum::Json(body): axum::Json<EnrollClaimBody>,
) -> Response {
    if let Some(refusal) = refuse_caller(&peer, &headers) {
        return refusal.into_response();
    }
    let hash = acl_token_sha256(&body.claim_secret);
    // A-16: reclamación atómica (ver try_claim): exactamente un claim
    // concurrente obtiene Granted; el resto ve InProgress/Unknown.
    // El guard de pending() debe morir antes del match: el brazo Rejected
    // vuelve a bloquear el mismo Mutex (std, no reentrante) y colgaba el claim.
    let attempt = try_claim(&mut pending(), &body.request_id, &hash);
    let (agent_id, role, client_name, card_name) = match attempt {
        ClaimAttempt::Unknown => {
            return error(StatusCode::NOT_FOUND, "unknown_request", "unknown or expired request")
                .into_response();
        }
        ClaimAttempt::Waiting => {
            return reply(StatusCode::ACCEPTED, serde_json::json!({ "ok": true, "status": "pending" }))
                .into_response();
        }
        ClaimAttempt::Rejected => {
            pending().remove(&body.request_id);
            return error(StatusCode::FORBIDDEN, "rejected", "the operator rejected this request")
                .into_response();
        }
        ClaimAttempt::InProgress => {
            return error(StatusCode::CONFLICT, "claim_in_progress", "this approval is already being claimed")
                .into_response();
        }
        ClaimAttempt::Granted { agent_id, role, client_name, card_name } => {
            (agent_id, role, client_name, card_name)
        }
    };
    let (token, fingerprint) = match issue(&state, &agent_id, &role).await {
        Ok(issued) => issued,
        Err(refusal) => {
            restore_claim(&mut pending(), &body.request_id);
            return refusal.into_response();
        }
    };
    pending().remove(&body.request_id);

    // 5.4: el canal del invitado nace en el almacen de invitados.
    if let Some(channel) = crate::transport::http::auth::guest_channel_of(&role)
        && let Err(e) = super::api_coloquio::create_guest_channel(channel).await
    {
        tracing::warn!("alta de invitado: no se pudo crear el canal {channel}: {e}");
    }

    // U-RT-ALTA: al completarse el claim, el kernel crea o reutiliza la card del
    // reclamante (arnes = client_name declarado, nombre = card_name o agent_id).
    // Un fallo aqui NO rompe el claim: el token ya se emitio; queda en el log.
    // T3: y el fallo del ENLACE tampoco puede ser mudo (ver el Ok(out) abajo).
    let mut attach_error = false;
    {
        let card_name = card_name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| agent_id.clone());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        match state.agent_cards.enroll(crate::agent_cards::EnrollParams {
                harness: &client_name,
                name: &card_name,
                context_where: "",
                context_intent: "",
                owner_agent_id: &agent_id,
                is_operator: false,
                now_unix: now,
            }) {
            Ok(out) => {
                // T3 (U-AUD-ADV-PARCHE v2, TL T7900): el fallo de attach_agent no
                // puede ser MUDO (`let _ =`), pero tampoco se aborta: el token ya
                // se emitio y el claim se consumio (abortar daria un fallo FALSO y
                // el reintento del alta choca con identity_taken). Se registra
                // (warn con contexto) Y se senala en la respuesta
                // (attach_agent_error) para que el alta no parezca un exito
                // completo. Sin reintento automatico: el modo de fallo es
                // persistencia del store (el test T3 dropea agent_card_agents), un
                // reintento immediato fallaria igual; el enlace es idempotente
                // (ON CONFLICT DO UPDATE) y un re-enrol posterior lo repara.
                if let Err(e) = state.agent_cards.attach_agent(&out.card_id, &agent_id, now) {
                    tracing::warn!(
                        "U-RT-ALTA: fallo el enlace agente->card (agent {agent_id}, card {}): {e:?}",
                        out.card_id
                    );
                    attach_error = true;
                }
            }
            Err(e) => {
                tracing::warn!("U-RT-ALTA: no se pudo crear/reutilizar la card del enrolado: {e:?}");
            }
        }
    }

    let mut body = serde_json::json!({
        "ok": true,
        "status": "approved",
        "agent_id": agent_id,
        "role": role,
        "fingerprint": fingerprint,
        "token": token,
    });
    // T3: senal explicita del fallo de enlace. El alta sigue entregando el token
    // (no es un fallo falso), pero deja de ser un exito completo silencioso.
    if attach_error {
        body["attach_agent_error"] = serde_json::json!(true);
    }
    ([(header::CACHE_CONTROL, "no-store")], reply(StatusCode::OK, body)).into_response()
}

/// Writes the new credential (hash only) and reloads. Returns the clear token and its fingerprint.
async fn issue(state: &HttpState, agent_id: &str, role: &str) -> Result<(String, String), Reply> {
    let fail = |code: &str, message: &str| error(StatusCode::INTERNAL_SERVER_ERROR, code, message);
    if identity_taken(state, agent_id).await {
        return Err(taken());
    }
    let path = super::config_safe::config_path();
    // S02 (H-DEEP-AP-12): el candado del config sustituye al mutex `ISSUE` que se
    // creo para el enrolamiento: es el MISMO que usan las demas escrituras del
    // `tylluan.toml` (proceso y, via `.toml.lock`, dos procesos) y cubre de verdad
    // leer + modificar + escribir. Muere antes del `reload().await` de abajo, porque
    // un `MutexGuard` no es `Send` y el handler de axum tiene que seguir siendolo.
    let _candado_config = crate::config::begin_config_write(&path);
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| fail("config_read_failed", "cannot read config"))?;
    let token = new_agent_token();
    let (new_raw, diff, fingerprint) = upsert_acl_token_toml(&raw, &token, agent_id, role, None)
        .map_err(|(status, message)| error(status, "acl_update_failed", &message))?;
    let backup = super::config_safe::backup_and_prune_if_exists(&path)
        .map_err(|_| fail("backup_failed", "cannot back up config"))?;
    commit_config_write(&path, true, &new_raw)
        .map_err(|_| fail("write_failed", "cannot write config"))?;
    let keys = super::config_safe::file_change_keys(Some(&raw), &new_raw).unwrap_or_default();
    super::config_safe::audit_change_with_backup(
        &diff,
        backup.as_deref(),
        &keys,
        "POST /api/v1/acl/enroll/claim",
        "acl_enroll",
    );
    drop(_candado_config);
    crate::config::TylluanConfig::reload()
        .await
        .map_err(|_| fail("saved_reload_failed", "saved, reload failed"))?;
    Ok((token, fingerprint))
}

async fn identity_taken(state: &HttpState, agent_id: &str) -> bool {
    let config = state.config.read().await;
    config
        .security
        .acl
        .token_agent_bindings
        .values()
        .any(|bound| bound.eq_ignore_ascii_case(agent_id))
}

fn taken() -> Reply {
    error(StatusCode::CONFLICT, "agent_id_taken", "that identity already has a token; revoke it first")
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
                "card_name": p.card_name,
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

/// `POST /api/v1/acl/enroll/decide` — operator class. Records the decision, writes nothing.
pub async fn enroll_decide_handler(
    State(state): State<Arc<HttpState>>,
    axum::Json(body): axum::Json<EnrollDecideBody>,
) -> impl IntoResponse {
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
    let choice = body.role.as_deref().unwrap_or(FULL_ROLE).trim();
    let role = stored_role(choice, &agent_id, &state.config.read().await.security.acl);
    let Some(role) = role else {
        return error(
            StatusCode::BAD_REQUEST,
            "role_not_grantable",
            "enrolment grants 'pleno', 'invitado', or 'reader'/'writer' when defined without '*' \
             under [security.acl.roles] in tylluan.toml",
        );
    };
    let reserved_by_approval = pending()
        .values()
        .any(|p| matches!(&p.outcome, Outcome::Approved { agent_id: a, .. } | Outcome::Claiming { agent_id: a, .. } if *a == agent_id));
    if reserved_by_approval || identity_taken(&state, &agent_id).await {
        return taken();
    }
    set_outcome(
        &body.request_id,
        Outcome::Approved { agent_id: agent_id.clone(), role: role.clone() },
    );
    reply(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "status": "approved", "agent_id": agent_id, "role": role }),
    )
}

#[cfg(test)]
mod a16_claim_tests {
    use super::*;

    fn approved_map() -> HashMap<String, Pending> {
        let mut map = HashMap::new();
        map.insert("req-1".to_string(), Pending {
            client_name: "cliente".to_string(),
            card_name: None,
            code: "abc123".to_string(),
            claim_hash: acl_token_sha256("secreto-de-claim"),
            created: Instant::now(),
            outcome: Outcome::Approved { agent_id: "agente-1".to_string(), role: "reader".to_string() },
        });
        map
    }

    /// A-16: dos claims con el mismo secreto — solo el primero emite.
    #[test]
    fn a16_second_concurrent_claim_cannot_issue() {
        let mut map = approved_map();
        let hash = acl_token_sha256("secreto-de-claim");
        assert!(matches!(try_claim(&mut map, "req-1", &hash), ClaimAttempt::Granted { .. }));
        assert!(matches!(try_claim(&mut map, "req-1", &hash), ClaimAttempt::InProgress));
        // Secreto incorrecto: indistinguible de desconocido.
        assert!(matches!(
            try_claim(&mut map, "req-1", &acl_token_sha256("otro")),
            ClaimAttempt::Unknown
        ));
    }

    /// A-16: si la emisión falla, restaurar permite reintentar una vez.
    #[test]
    fn a16_failed_issue_restores_approval() {
        let mut map = approved_map();
        let hash = acl_token_sha256("secreto-de-claim");
        assert!(matches!(try_claim(&mut map, "req-1", &hash), ClaimAttempt::Granted { .. }));
        restore_claim(&mut map, "req-1");
        assert!(matches!(try_claim(&mut map, "req-1", &hash), ClaimAttempt::Granted { .. }));
        assert!(matches!(try_claim(&mut map, "req-1", &hash), ClaimAttempt::InProgress));
    }
}
