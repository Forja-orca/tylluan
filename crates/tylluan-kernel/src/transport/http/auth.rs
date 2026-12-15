use axum::{
    Json,
    extract::{Request, State},
    http::{StatusCode, HeaderMap, header::{HOST, ORIGIN, WWW_AUTHENTICATE}},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::task_local;
use tracing::{info, warn};
use std::sync::Arc;
use std::time::{Duration, Instant};
use crate::transport::http::HttpState;
use crate::transport::http::oauth::{OAuthState, SCOPE_MCP, SCOPE_OPERATOR};
use crate::security::guard::ExecutionGuard;
use crate::config::AclConfig;

/// Explicit authorization context for a request or internal invocation.
/// The absence of a context is deliberately not equivalent to `admin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AclContext {
    /// HTTP/SSE passed bearer authentication and has a resolved ACL role.
    HttpAuthenticated { role: String },
    /// The kernel's local MCP stdio channel.
    StdioLocalTrusted,
    /// A trusted in-process or CLI invocation.
    InternalTrusted,
    /// An explicit operator-selected development bypass.
    DevBypass,
}

impl AclContext {
    /// Resolve the role represented by this explicit context.
    pub fn role(&self) -> Option<&str> {
        match self {
            Self::HttpAuthenticated { role } => Some(role.as_str()),
            Self::StdioLocalTrusted | Self::InternalTrusted | Self::DevBypass => Some("admin"),
        }
    }
}

task_local! {
    /// Current ACL role for the request, set by bearer_auth_middleware.
    /// Absence is not a role and is handled fail-closed.
    pub static ACL_ROLE: String;
    /// Explicit transport/invocation context. Trusted contexts must be
    /// installed by their boundary; it has no implicit default.
    pub static ACL_CONTEXT: AclContext;
    /// M31-P1: Bound agent_id for the request, resolved from the bearer token.
    /// Empty if no binding is configured (backwards compatible — any agent_id allowed).
    pub static ACL_AGENT_ID: String;
    /// ADR-019/OAuth Fase 1(b): HOW the request was authenticated. The
    /// operator-class gate requires this to be MasterToken/DevBypass;
    /// absence is fail-closed.
    pub static ACL_AUTH_KIND: AclAuthKind;
}

/// How an HTTP request was authenticated (ADR-019/OAuth Fase 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclAuthKind {
    /// The static master token (env/`.tylluan-token`) — the operator credential.
    MasterToken,
    /// The master token presented via `?token=` query-string. It authenticates
    /// only on the documented SSE fallback (`/sse`, `/sse/download`, and the
    /// `/messages` endpoint of a live SSE session) or when
    /// `security.allow_query_token=true`; every other query-token request is
    /// rejected with 401 `query_token_rejected` (U67f). It never satisfies the
    /// operator class: operator routes require the token in the Authorization
    /// header (E1, Jose via TL turno 1237).
    MasterTokenQuery,
    /// A JWT issued by the local OAuth server.
    OAuthJwt,
    /// D-34: per-process credential the kernel issues to ONE stdio guild.
    /// It authenticates agent-class routes and NEVER satisfies the operator
    /// class (`operator_gate_allows`); the single audited exception is
    /// `POST /api/v1/silva/edge` (`guild_operator_exception`).
    GuildToken,
    /// D225 (opcion (a) del TL): bearer que aparece en `[security.acl.tokens]`,
    /// por hash (`sha256:<hex>`, lo que emite `operator/tokens`) o en claro (así
    /// siguen valiendo las instalaciones antiguas). Autentica la clase agente y
    /// **nunca** la clase operador (`operator_gate_allows`); el rol lo gobierna
    /// el mapeo del propio token, no un rol fijo de la clase.
    AgentToken,
    /// dev_mode=true local bypass.
    DevBypass,
    /// Endpoint with internal verification (federation peers, mcp probe…).
    PublicBypass,
}

/// Current request's auth kind. Missing context is fail-closed (None).
pub fn current_auth_kind() -> Option<AclAuthKind> {
    ACL_AUTH_KIND.try_with(|k| *k).ok()
}

/// Get the explicit current ACL context. The middleware's ACL_ROLE task-local
/// is accepted as the authenticated HTTP context for existing protected
/// routes; local and internal transports must install ACL_CONTEXT explicitly.
pub fn current_acl_context() -> Option<AclContext> {
    ACL_CONTEXT.try_with(|ctx| ctx.clone()).ok().or_else(|| {
        ACL_ROLE.try_with(|role| AclContext::HttpAuthenticated { role: role.clone() }).ok()
    })
}

/// Get the current request's ACL role. Missing context is fail-closed.
pub fn current_acl_role() -> Option<String> {
    current_acl_context().and_then(|ctx| ctx.role().map(str::to_owned))
}

/// Derive the explicit ACL context required at a transport boundary.
pub fn context_for_channel(channel: &tylluan_common::types::Channel) -> Option<AclContext> {
    use tylluan_common::types::Channel;

    match channel {
        Channel::Stdio => Some(AclContext::StdioLocalTrusted),
        Channel::Cli | Channel::Local => Some(AclContext::InternalTrusted),
        Channel::Http { authenticated: true } | Channel::Sse { authenticated: true } => {
            current_acl_role().map(|role| AclContext::HttpAuthenticated { role })
        }
        Channel::Http { authenticated: false }
        | Channel::Sse { authenticated: false }
        | Channel::Unknown(_) => None,
    }
}

/// Get the bound agent_id for the current request.
/// Returns None if no token-agent binding is configured (any agent_id allowed).
pub fn current_bound_agent_id() -> Option<String> {
    ACL_AGENT_ID.try_with(|a| {
        let s = a.as_str();
        if s.is_empty() { None } else { Some(s.to_string()) }
    }).ok().flatten()
}

/// Check if a role has access to a guild based on ACL config.
/// admin role always has access. Unknown roles are denied.
pub fn acl_can_access(role: &str, guild: &str, acl: &AclConfig) -> bool {
    if role == "admin" { return true; }
    if let Some(allowed) = acl.roles.get(role) {
        allowed.iter().any(|g| g == "*" || g == guild)
    } else {
        false
    }
}

/// D225: forma canonica del hash de un token de agente (`sha256:<hex>`), la
/// misma que `operator/tokens` escribe en `[security.acl.tokens]` (D213d).
pub fn acl_token_sha256(token: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(token.as_bytes()))
}

/// D225: clave con la que un token aparece en un mapa de la ACL. Acepta la forma
/// hasheada (la actual) y la clave en claro (compatibilidad).
///
/// Si el bearer **ya empieza por `sha256:`** devuelve `None`: presentar el valor
/// guardado en la config no puede autenticar a nadie — si autenticara, quien
/// pueda leer `tylluan.toml` entraria sin conocer el token.
fn lookup_acl_entry<'a, V>(token: &str, map: &'a std::collections::HashMap<String, V>) -> Option<&'a V> {
    if token.trim().starts_with("sha256:") {
        return None;
    }
    let hashed = acl_token_sha256(token.trim());
    map.get(&hashed).or_else(|| map.get(token.trim()))
}

/// D225 (opcion (a) del TL): que medio de autenticacion es este bearer.
///
/// Funcion **pura** (no toca estado ni marca uso de nada):
/// 1. vacio → `None`;
/// 2. empieza por `sha256:` → `None` (ver `lookup_acl_entry`);
/// 3. mapeado por hash o en claro en `[security.acl.tokens]` → `Some(AgentToken)`;
/// 4. cualquier otra cosa → `None`.
pub fn agent_token_kind(bearer: &str, acl: &AclConfig) -> Option<AclAuthKind> {
    lookup_acl_entry(bearer, &acl.tokens).map(|_| AclAuthKind::AgentToken)
}

/// Resolve the ACL role for a token based on ACL config.
/// Acepta tokens en claro (compatibilidad) y hasheados (`sha256:<hex>`, D225;
/// es la misma semantica que `lookup_ac_token` de D213d paso1c: si los dos
/// llegan a main, este cuerpo se sustituye por una llamada a ese).
/// If the token is not listed, returns the default_role.
pub fn resolve_role_for_token(token: &str, acl: &AclConfig) -> String {
    lookup_acl_entry(token, &acl.tokens)
        .cloned()
        .unwrap_or_else(|| acl.default_role.clone())
}

/// M31-P1: Resolve the bound agent_id for a token from ACL config.
/// Returns empty string if no binding exists (backwards compatible).
pub fn resolve_agent_id_for_token(token: &str, acl: &AclConfig) -> String {
    lookup_acl_entry(token, &acl.token_agent_bindings)
        .cloned()
        .unwrap_or_default()
}

/// M31-P1: Check if an agent_id is allowed to call a specific tool.
/// Returns None if allowed, Some(error_message) if denied.
pub fn check_agent_id_tool_allowed(agent_id: &str, tool_name: &str, acl: &AclConfig) -> Option<String> {
    if let Some(perm) = acl.agent_permissions.get(agent_id) {
        if perm.denied_tools.iter().any(|t| t == tool_name) {
            return Some(format!("ACCESS_DENIED: agent '{agent_id}' is not allowed to use tool '{tool_name}'"));
        }
        if perm.scope == "read-only" && matches!(tool_name, "tylluan_remember" | "tylluan_do" | "tylluan_graph") {
            return Some(format!("ACCESS_DENIED: agent '{agent_id}' has read-only scope, cannot use tool '{tool_name}'"));
        }
    }
    None
}

/// M31-P1: Check if an agent's memory is isolated (only sees its own episodes).
pub fn agent_has_memory_isolation(agent_id: &str, acl: &AclConfig) -> bool {
    acl.agent_permissions.get(agent_id).map(|p| p.memory_isolation).unwrap_or(false)
}

/// Pure resolution logic: resolve ACL role from token, config, contract, and agent_id.
/// Extracted as a pure function for testability (M19-P5 / ADR-009).
///
/// Resolution order (H-01: la identidad y el rol salen de la CREDENCIAL,
/// nunca de una cabecera controlada por el cliente):
/// 1. Explicit token mapping in `acl.tokens` (hashed `sha256:<hex>` or plain)
///    → use that role (always wins, and the contract is never consulted:
///    un token mapeado a `guest` es guest aunque se nombre como un admin).
/// 2. Credential bound to an agent (`token_agent_bindings`) → the contract
///    role of THAT agent (the binding is operator configuration, so it may
///    be `admin`); a client-supplied `X-Agent-Id` naming another agent is
///    ignored (D5033).
/// 3. Unbound credential → `default_role`, UNLESS the operator explicitly
///    opted into `acl.trust_agent_id_header` (default off; internal fleet
///    sharing one generic credential, D-71). Even then the header path can
///    never grant `admin` nor a role whose guild list contains `*`.
/// 4. No credential → `default_role`; the contract is not consulted.
pub fn resolve_acl_role_inner(
    token: Option<&str>,
    agent_id: Option<&str>,
    acl: &AclConfig,
    contract: &crate::security::agents_contract::AgentsContract,
) -> String {
    let base_role = match token {
        Some(tok) => resolve_role_for_token(tok, acl),
        None => acl.default_role.clone(),
    };

    // Step 1: explicit token mapping always wins. `lookup_acl_entry` (not a
    // plain `contains_key`) so a token mapped by hash to `guest` also cuts
    // here: before H-01 it fell through to the contract and the header
    // could escalate it to `admin`.
    if let Some(tok) = token
        && lookup_acl_entry(tok, &acl.tokens).is_some() {
            return base_role;
        }

    // Steps 2-3 only apply to a credential that resolves to `default_role`
    // (an unmapped token or an OAuth JWT) and only with a credential present.
    if base_role != acl.default_role || token.is_none() {
        return base_role;
    }
    let bound: Option<String> = token
        .map(|tok| resolve_agent_id_for_token(tok, acl))
        .filter(|s| !s.is_empty());
    if let Some(bound_agent) = bound.as_deref() {
        // Step 2: identity fixed by the credential binding.
        if let Some(declared_role) = contract.get_role(bound_agent)
            && (acl.roles.contains_key(declared_role) || declared_role == "admin") {
                return declared_role.to_string();
            }
        return base_role;
    }
    // Step 3: unbound credential. The client-supplied header is identity
    // only under the explicit operator opt-in, and never for `admin`/`*`.
    if acl.trust_agent_id_header
        && let Some(aid) = agent_id
        && let Some(declared_role) = contract.get_role(aid)
        && declared_role != "admin"
        && acl.roles.get(declared_role).is_some_and(|guilds| {
            !guilds.iter().any(|g| g == "*")
        }) {
            return declared_role.to_string();
        }
    base_role
}

/// Resolve ACL role from the current request state, bearer token, and optional agent_id.
async fn resolve_acl_role(
    state: &Arc<HttpState>,
    bearer_token: Option<&str>,
    agent_id: Option<&str>,
) -> String {
    let config = state.config.read().await;
    resolve_acl_role_inner(
        bearer_token,
        agent_id,
        &config.security.acl,
        &state.agents_contract,
    )
}

/// Paths that bypass bearer auth entirely, regardless of dev_mode. Kept as a
/// pure, testable function rather than inline in the middleware so a
/// regression like exempting an endpoint with no internal verification of its
/// own (found 2026-07-12: `/api/v1/gossip` was briefly exempted despite
/// `gossip_handler` having zero signature/identity check) gets caught by a
/// test instead of only by manual audit.
pub fn is_public_bypass_path(uri: &str) -> bool {
    // Fail-closed for /api/ routes: only explicitly designated endpoints with internal verification qualify
    if uri.starts_with("/api/") {
        return uri == "/api/v1/federation/sync/receive"
            || uri == "/api/v1/federation/sync/export"
            || uri == "/api/v1/federation/ping"
            || uri == "/api/v1/mcp/probe"
            // S01: asking to join and collecting an approved token. Both handlers refuse any
            // non-loopback peer, and neither grants anything without operator approval.
            || uri == "/api/v1/acl/enroll"
            || uri == "/api/v1/acl/enroll/claim";
    }

    uri == "/health"
        || uri == "/discovery"
        || uri == "/ui"
        || uri == "/"
        || uri == "/dashboard"
        || uri == "/index.html"
        || uri == "/favicon.ico"
        || uri == "/favicon.svg"
        || uri.starts_with("/assets/")
        || uri.starts_with("/js/")
        || uri.starts_with("/css/")
        || uri.starts_with("/img/")
        || uri.starts_with("/fonts/")
}

// ── ADR-019/OAuth Fase 1(b): operator-class gate ────────────────────────────
//
// The class-“Operador” surfaces (management/execution) require the MASTER
// token (or the local dev bypass). An OAuth JWT — obtainable by any process
// in dev_mode — and peer bypasses never satisfy them. ONE table, unit-tested;
// see docs/internal/DESIGN_oauth_operator_2026-10.md §2/§3.

/// Paths/methods whose class is “Operador” (management + direct execution).
/// Pure and exhaustive: the single source of truth for the gate.
pub fn operator_class_required(method: &str, path: &str) -> bool {
    let m = method.to_ascii_uppercase();
    // Whole management areas
    if path.starts_with("/api/v1/admin/")
        || path.starts_with("/api/v1/maintenance/")
        || path == "/api/v1/config"
        || path.starts_with("/api/v1/config/")
        || path.starts_with("/api/v1/mcp/external")
        || path == "/api/v1/mcp/import"
        || path.starts_with("/api/v1/security/sentinel")
        || path == "/api/v1/inference/llama/start"
        || path == "/api/v1/inference/llama/stop"
        || (m == "POST" && path.starts_with("/api/v1/inference/points/"))
        || path.starts_with("/api/v1/autoresearch/")
        || path.starts_with("/api/v1/a2a/agents")
        || path.starts_with("/api/v1/dispatches/")
        // U03 fase 1: crear misiones de importacion es clase Operador.
        // U03 fase guild (2026-12-07, alt. A de DISENO_U03_GUILD.md): la LECTURA
        // (GET list/get) pasa a agent-class para que el guild `repo_import`
        // (token agent-class, D-34) pueda consultar misiones; POST sigue Operador.
        || (m != "GET" && path.starts_with("/api/v1/repo-import"))
        // RUNTIME-CARDS F4: escribir un puesto del flujo (PUT /runtime/posts/{id}) es solo operador;
        // el handler lo repite (defensa en profundidad).
        || (m == "PUT" && path.starts_with("/api/v1/runtime/posts/"))
    {
        return true;
    }
    // Exact endpoints
    if path == "/api/v1/bash"
        || path == "/api/v1/doctor/repair"
        || path == "/api/v1/guild-start"
        || path == "/api/v1/setup-hint/apply"
        || path == "/api/v1/guilds/register"
        || path == "/api/v1/guilds/request"
        || path == "/api/v1/guilds/dispatch/execute"
        || path == "/api/v1/guilds/dispatch/remote"
        // T1253: operator-class diagnostic reads (audit + conflict views)
        || path == "/api/v1/decide/shadow"
        || path == "/api/v1/silva/conflicted"
        || path == "/api/v1/runtime/tasks"
        // D228: absolute local paths + which inference points go to the cloud
        || path == "/api/v1/setup/status"
        // D5032 (F1 de D5014): emitir un token de agente es dar credencial. Si
        // esto faltara, cualquier token de agente podria mintirse otro a si mismo
        // y escalar de rol con el paso siguiente.
        || path == "/api/v1/acl/tokens"
        // S01: seeing and deciding enrolment requests hands out credentials.
        || path == "/api/v1/acl/enroll/pending"
        || path == "/api/v1/acl/enroll/decide"
    {
        return true;
    }
    // Guild lifecycle mutations (NOT tool calls — those stay agent-class)
    if m == "POST"
        && path.starts_with("/api/v1/guilds/")
        && (path.ends_with("/start")
            || path.ends_with("/stop")
            || path.ends_with("/reset-backoff")
            || path.ends_with("/test"))
    {
        return true;
    }
    // Federation MANAGEMENT mutations only (sync/receive/export keep their own auth)
    if path.starts_with("/api/v1/federation/peers") && m != "GET" {
        return true;
    }
    if path.starts_with("/api/v1/federation/sharing/") {
        return true;
    }
    // Operator-initiated federation sync runs (mutations on OUR state);
    // /sync/receive stays peer-class with its own bypass auth.
    if path == "/api/v1/federation/sync"
        || path == "/api/v1/federation/sync/pull"
        || path == "/api/v1/federation/sync/both"
    {
        return true;
    }
    // Config-like writes surfaced by the route inventory (TL 1210):
    // provider management, security scopes and project skills.
    if m == "POST"
        && (path == "/api/v1/inference/providers"
            || path == "/api/v1/security/scopes"
            || path == "/api/v1/skills")
    {
        return true;
    }
    // D-157: crear/borrar un proveedor externo es escritura de configuracion
    // (campos no secretos a tylluan.toml, clave al SecretStore). El POST de
    // /external-providers/{name}/test NO cambia estado y sigue como estaba.
    if (m == "POST" && path == "/api/v1/external-providers")
        || (m == "DELETE" && path.starts_with("/api/v1/external-providers/"))
    {
        return true;
    }
    // Silva destructive writes (adopted from the adversarial review of the design)
    if m == "DELETE" && path.starts_with("/api/v1/silva/nodes/") {
        return true;
    }
    // D-12: ASI06 quarantine. The GET exposes text the write gate judged
    // hostile and the POST undoes a security decision — both operator class.
    if path.starts_with("/api/v1/memory/quarantine") {
        return true;
    }
    if m == "POST" && (path == "/api/v1/silva/edge" || path == "/api/v1/silva/consolidate") {
        return true;
    }
    // D-13/D193: aprobar, rechazar, retener o retirar un plan pendiente ES la
    // decisión (can_approve). Sin esto las 4 rutas POST nuevas quedaban fuera
    // del gate y un JWT de dev_mode podía aprobar. La lectura
    // (GET /api/v1/approvals) sigue siendo agent-class: ver el estado no
    // autoriza nada.
    if m != "GET" && (path == "/api/v1/approvals" || path.starts_with("/api/v1/approvals/")) {
        return true;
    }
    false
}

#[cfg(test)]
mod approvals_operator_class_tests {
    use super::*;

    /// D193: las cuatro acciones sobre un plan pendiente son de operador; el
    /// listado no. Mutación: quitar el bloque de `/api/v1/approvals` deja las
    /// cuatro en `false` y cae este test (el inventario también caería).
    #[test]
    fn d193_las_acciones_sobre_un_plan_son_de_operador() {
        for action in ["approve", "reject", "hold", "withdraw"] {
            let path = format!("/api/v1/approvals/abc-123/{action}");
            assert!(
                operator_class_required("POST", &path),
                "POST {path} debe ser clase Operador (can_approve)"
            );
        }
        // El listado/lectura NO: ver estado no autoriza la decisión.
        assert!(!operator_class_required("GET", "/api/v1/approvals"));
        assert!(!operator_class_required("GET", "/api/v1/approvals/abc-123"));
        // Y una ruta con prefijo parecido no se cuela por el `starts_with`.
        assert!(!operator_class_required("POST", "/api/v1/approvalsXYZ"));
    }

    /// U03 fase guild (alt. A): GET de repo-import es agent-class (el guild
    /// `repo_import` lee misiones con su token agent-class); POST (crear) sigue
    /// siendo Operador. Mutación: volver a incluir GET en el gate pone este
    /// test en rojo.
    #[test]
    fn u03_guild_repo_import_get_es_agente_post_es_operador() {
        assert!(!operator_class_required("GET", "/api/v1/repo-import"));
        assert!(!operator_class_required("GET", "/api/v1/repo-import/import-x-00000000"));
        assert!(operator_class_required("POST", "/api/v1/repo-import"));
        assert!(operator_class_required("POST", "/api/v1/repo-import/import-x-00000000/state"));
        assert!(operator_class_required("DELETE", "/api/v1/repo-import/import-x-00000000"));
    }
}

#[cfg(test)]
mod d5032_acl_token_operator_tests {
    use super::*;

    /// D5032 (F1 de D5014): emitir un token de agente es dar credencial, asi que
    /// es clase Operador. Mutacion: quitar `path == "/api/v1/acl/tokens"` de la
    /// tabla deja la ruta nacida sin proteger y cae este test; el inventario
    /// empirico `tests/b20_auth_route_matrix.rs` tambien (sondea todas las rutas
    /// de `routes.rs` contra el router real).
    #[test]
    fn d5032_emitir_un_token_es_clase_operador() {
        assert!(
            operator_class_required("POST", "/api/v1/acl/tokens"),
            "POST /api/v1/acl/tokens debe ser clase Operador"
        );
        // No se cuela nada por prefijo: solo la ruta exacta registrada.
        assert!(!operator_class_required("POST", "/api/v1/acl/tokensXYZ"));
        // Y el gate solo lo satisface el maestro por cabecera (o el bypass local
        // de dev_mode): un token de agente, jamas.
        assert!(!operator_gate_allows(Some(AclAuthKind::AgentToken)));
        assert!(!operator_gate_allows(Some(AclAuthKind::MasterTokenQuery)));
        assert!(!operator_gate_allows(None));
        assert!(operator_gate_allows(Some(AclAuthKind::MasterToken)));
    }
}

/// Which auth kinds satisfy the operator class. Fail-closed on absence.
/// E1 (turno 1237): el token maestro por query-string
/// (`AclAuthKind::MasterTokenQuery`) NO satisface la clase operador — las
/// rutas de `operator_class_required` exigen el token por CABECERA (403).
pub fn operator_gate_allows(kind: Option<AclAuthKind>) -> bool {
    matches!(
        kind,
        Some(AclAuthKind::MasterToken) | Some(AclAuthKind::DevBypass)
    )
}

/// D-68: the master credential is explicitly operator-class for ACL purposes.
/// It must not inherit `default_role` (which is now `guest`, not `admin`).
/// Query-string master remains authenticated but cannot satisfy the operator
/// gate; it still gets the operator ACL role for guild access.
pub fn acl_role_for_auth_kind(kind: AclAuthKind) -> Option<&'static str> {
    matches!(
        kind,
        AclAuthKind::MasterToken | AclAuthKind::MasterTokenQuery | AclAuthKind::DevBypass
    )
    .then_some("admin")
}

/// D-34: the ONE audited exception where a guild credential may cross into the
/// operator class (Jose/TL 2026-10-23, option A). `guilds/core/silva_utils.py`
/// writes knowledge triples through this route and no non-operator path exists
/// yet; every use is recorded in `guild_audit_log` by the handler. Any other
/// operator-class route keeps returning 403 to a guild (see
/// `d34_guild_credential_has_exactly_one_operator_exception` and the live sweep
/// in `tests/cola_d34_acceptance.rs`).
///
/// Retirement: when `write_edge` has a non-operator route, delete this function
/// and its use in `operator_gate_middleware`; the guild-side helper must stop
/// writing triples through `/api/v1/silva/edge` at the same time.
pub fn guild_operator_exception(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("POST") && path == "/api/v1/silva/edge"
}

/// Resolve the guild that issued a bearer, if it is a guild credential.
fn guild_authenticated_guild(token: Option<&str>) -> Option<String> {
    token.and_then(crate::security::guild_credential::authenticate)
}

/// Fase 2 (D-3): desafío de un 401 (RFC 6750 + RFC 9728). Apunta al documento
/// del recurso protegido para que el cliente descubra el AS sin configuración
/// previa, y pide el único scope que un cliente MCP necesita.
///
/// El origen del `resource_metadata` es el de la petición cuando llegó por un
/// alias de loopback (`127.0.0.1`, `[::1]`): si anunciáramos `localhost`, un
/// cliente que se configuró con `127.0.0.1` seguiría el enlace a `localhost`,
/// que en Windows resuelve primero a `::1` mientras el kernel solo escucha en
/// IPv4, y no podría reconectar tras un reinicio (se invalidan los JWT).
pub fn bearer_challenge(oauth: &OAuthState, headers: &HeaderMap) -> String {
    format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\", scope=\"{SCOPE_MCP}\"",
        crate::transport::http::oauth::request_origin(oauth, headers)
    )
}

/// Fase 2 (D-3): desafío de scope insuficiente. MCP exige
/// `error="insufficient_scope"` y `scope=...` con TODOS los scopes necesarios
/// en un único desafío (no una respuesta por scope).
pub fn insufficient_scope_challenge(
    oauth: &OAuthState,
    headers: &HeaderMap,
    scopes: &[&str],
) -> String {
    format!(
        "Bearer error=\"insufficient_scope\", scope=\"{}\", resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
        scopes.join(" "),
        crate::transport::http::oauth::request_origin(oauth, headers)
    )
}

/// Layer applied INSIDE the bearer middleware (which installs ACL_AUTH_KIND):
/// refuses non-master auth on operator-class paths with 403.
pub async fn operator_gate_middleware(
    State(state): State<Arc<HttpState>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let guild_exception = matches!(current_auth_kind(), Some(AclAuthKind::GuildToken))
        && guild_operator_exception(&method, &path);
    if operator_class_required(&method, &path)
        && !operator_gate_allows(current_auth_kind())
        && !guild_exception
    {
        warn!(
            "🚫 OPERATOR_REQUIRED: refusing {:?} auth on {} {}",
            current_auth_kind(),
            method,
            path
        );
        // Fase 2 (D-3): un JWT OAuth válido pero de clase `mcp` recibe el
        // desafío de scope (MCP: 403 + WWW-Authenticate insufficient_scope).
        // Otros medios (token por query-string, ausencia) no se arreglan
        // pidiendo un scope, así que conservan el 403 genérico.
        if matches!(current_auth_kind(), Some(AclAuthKind::OAuthJwt)) {
            return (
                StatusCode::FORBIDDEN,
                [(
                    WWW_AUTHENTICATE,
                    insufficient_scope_challenge(&state.oauth, request.headers(), &[SCOPE_OPERATOR]),
                )],
                Json(serde_json::json!({
                    "error": "insufficient_scope",
                    "scope": SCOPE_OPERATOR,
                    "message": "This endpoint requires the operator class. The OAuth token presented has scope=mcp only."
                })),
            )
                .into_response();
        }
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "operator_required",
                "message": "This endpoint requires the master operator token in the Authorization header. \
                    OAuth tokens, query-string tokens and peer bypasses are not accepted."
            })),
        )
            .into_response();
    }
    next.run(request).await
}

/// S04 (P-1): does the actual TCP peer of this request live on loopback?
///
/// `ConnectInfo` is filled by `into_make_service_with_connect_info` in
/// production (`transport/http/mod.rs:510`) and injected directly by the
/// middleware tests. A missing extension means the peer is unknown, and
/// unknown is treated as **not** loopback: the same fail-closed rule
/// `/api/v1/acl/enroll` applies in `api_enroll.rs:85-91`.
///
/// This is the socket, not the `Host` or `Origin` header. A container bridge
/// or a reverse proxy changes what the kernel sees as the peer, which is
/// exactly why a header can never stand in for it.
pub fn peer_is_loopback(request: &Request) -> bool {
    request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback())
}

/// U67f: does this request carry the query-string credential of a *live* SSE
/// session? The classic SSE transport advertises its POST endpoint as
/// `/messages?sessionId=<id>&token=<t>` (`sse.rs`). A client that cannot set an
/// `Authorization` header on the handshake cannot set it on the follow-up
/// POST either, so that one endpoint keeps accepting the query token for the
/// session it names -- the same compatibility reason as `/sse`. Anything else
/// (a bare `POST /messages?token=..`, a guessed/expired session id) stays
/// rejected.
async fn live_sse_session_allows_query_token(
    state: &Arc<HttpState>,
    path: &str,
    query: &str,
) -> bool {
    if path != "/messages" {
        return false;
    }
    let session_id = query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key != "sessionId" && key != "session_id" {
            return None;
        }
        Some(
            urlencoding::decode(value)
                .map(|decoded| decoded.into_owned())
                .unwrap_or_else(|_| value.to_string()),
        )
    });
    let Some(session_id) = session_id else {
        return false;
    };
    state.sessions.read().await.contains_key(&session_id)
}

/// Bearer token authentication middleware.
pub async fn bearer_auth_middleware(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    // SECURITY: Allow SSE with token in query param for dashboard compatibility
    // Format: /sse?token=<bearer_token>
    let uri = request.uri().path();
    let method = request.method().to_string();
    let query = request.uri().query().unwrap_or("");
    
    let sanitized_query = sanitize_query(query);

    // DEBUG: Log all incoming requests to help diagnose 405
    info!("🔍 [HTTP] {} {} (query: '{}')", method, uri, sanitized_query);

    // ─── Rate Limiting by IP (independent of client-controlled agent_id) ───
    // agent_id below comes from a client-supplied header/query param -- a
    // caller can omit it or rotate a fresh value on every request to fully
    // evade that limiter. This check is keyed by the actual TCP peer address
    // instead, so it can't be bypassed the same way. Bypass paths (health,
    // static assets, federation endpoints with their own auth) are exempt,
    // same as bearer auth itself.
    if !is_public_bypass_path(uri)
        && let Some(axum::extract::ConnectInfo(addr)) =
            request.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        let ip_key = addr.ip().to_string();
        if let Err(reason) = state.ip_rate_limiter.check_and_record(&ip_key) {
            warn!("🚫 RATE_LIMIT: IP '{}' exceeded limit: {}", ip_key, reason);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "rate_limit",
                    "scope": "ip",
                    "retry_after_secs": 10
                })),
            ).into_response();
        }
    }

    // Determine if request is authorized, HOW it was authenticated (Fase 1),
    // and resolve ACL role
    let (is_authorized, auth_kind) = {
        // 1. Explicit Public Bypass
        if is_public_bypass_path(uri) {
            (true, AclAuthKind::PublicBypass)
        }
        // 2. Dev Mode Bypass (S04 P-1): only for a loopback TCP peer. A remote peer
        // still authenticates through the token branches below, so this scopes the
        // bypass instead of turning it into an IP allow-list.
        else if state.dev_mode.unwrap_or(false) && peer_is_loopback(&request) {
            (true, AclAuthKind::DevBypass)
        }
        // 3. Token Authentication (Header or Query)
        else if let Some(expected) = &state.auth_token {
            // A. Check Bearer Token in Authorization Header
            let auth_header = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");

            // D-34: a guild credential authenticates as its own class. It is
            // resolved from the header only (never the query string) so a guild
            // can never ride the master token or the OAuth `mcp` scope.
            let mut guild_identity: Option<String> = None;
            // D225: un token de `[security.acl.tokens]` es una credencial de
            // agente que el operador emite (principio abuela: el cliente no pega
            // nada a mano). Se resuelve aqui, del bearer, y **nunca** satisface
            // la clase operador: solo autentica.
            let mut agent_bearer_kind: Option<AclAuthKind> = None;
            let (has_master_bearer, has_oauth_bearer) = if let Some(bearer) = auth_header.strip_prefix("Bearer ") {
                guild_identity = crate::security::guild_credential::authenticate(bearer);
                agent_bearer_kind = {
                    let config = state.config.read().await;
                    agent_token_kind(bearer, &config.security.acl)
                };
                (
                    ExecutionGuard::secure_compare(bearer, expected),
                    state.oauth.validate_bearer(bearer),
                )
            } else {
                (false, false)
            };

            // B. Check Token in Query String (with URL decoding to support / and +)
            let has_valid_query = query.split('&').any(|pair| {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" || k == "Authorization" {
                        if let Ok(decoded) = urlencoding::decode(v) {
                            ExecutionGuard::secure_compare(&decoded, expected)
                        } else {
                            ExecutionGuard::secure_compare(v, expected)
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            });

            if has_master_bearer {
                (true, AclAuthKind::MasterToken)
            } else if has_valid_query {
                // E1 (turno 1237): el token por query-string autentica, pero
                // el MEDIO no satisface la clase operador (solo cabecera).
                (true, AclAuthKind::MasterTokenQuery)
            } else if let Some(kind) = agent_bearer_kind {
                // D225: despues del maestro y de la query, antes de guild/OAuth.
                (true, kind)
            } else if guild_identity.is_some() {
                (true, AclAuthKind::GuildToken)
            } else if has_oauth_bearer {
                (true, AclAuthKind::OAuthJwt)
            } else {
                // Irrelevant when denied; kept for type completeness.
                (false, AclAuthKind::MasterToken)
            }
        }
        else {
            warn!(
                "🚫 AUTH_FAILURE: no Master Token configured, and the dev_mode bypass only covers a loopback peer."
            );
            (false, AclAuthKind::MasterToken)
        }
    };

    if !is_authorized {
        warn!("🚫 Unauthorized request to {}", request.uri());
        let no_credentials = headers.get("authorization").is_none()
            && !query.split('&').any(|pair| {
                pair.starts_with("token=") || pair.starts_with("Authorization=")
            });
        return (
            StatusCode::UNAUTHORIZED,
            [(WWW_AUTHENTICATE, bearer_challenge(&state.oauth, request.headers()))],
            Json(serde_json::json!({
                "error": "unauthorized",
                "code": if no_credentials { "missing_token" } else { "invalid_token" },
                "message": "Valid Bearer token required. Check your .tylluan-token file."
            })),
        ).into_response();
    }

    // ─── Rate Limiting by agent_id ──────────────────────────────────
    let mut agent_id = headers.get("X-Agent-Id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    if agent_id.is_none()
        && let Some(query) = request.uri().query() {
            for pair in query.split('&') {
                let mut parts = pair.splitn(2, '=');
                if let (Some("agent_id"), Some(v)) = (parts.next(), parts.next()) {
                    agent_id = Some(v.to_string());
                    break;
                }
            }
        }

    if let Some(aid) = &agent_id {
        let max_req = {
            let config = state.config.read().await;
            config.limits.max_requests_per_agent_per_min
        };
        
        let now = Instant::now();
        let mut limiter_entry = state.agent_rate_limiter.entry(aid.clone()).or_insert((0, now));
        let (count, last_reset) = limiter_entry.value_mut();
        
        if now.duration_since(*last_reset) > Duration::from_secs(60) {
            *count = 1;
            *last_reset = now;
        } else {
            *count += 1;
            if *count > max_req {
                warn!("🚫 RATE_LIMIT: Agent '{}' exceeded {} req/min", aid, max_req);
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "error": "rate_limit",
                        "agent_id": aid,
                        "retry_after_secs": 10
                    })),
                ).into_response();
            }
        }
    }

    // Resolve ACL role + bound agent_id for this request
    let query_str = request.uri().query().unwrap_or("");
    let bearer_token = extract_token(&headers, query_str);

    // U67f: a token in the URL leaks into reverse-proxy access logs and
    // browser history. Reject it with 401 unless the operator opted into the
    // legacy fallback. `/sse` and `/sse/download` are exempt because
    // EventSource clients (dashboard, some MCP clients) cannot set a header;
    // that fallback is documented and stays working. The classic SSE transport
    // has a second leg -- it advertises `/messages?sessionId=..&token=..` as the
    // client's POST endpoint (sse.rs) -- so that endpoint accepts the query
    // token too, but only while the session it names is live; a bare
    // `POST /messages?token=..` is still rejected.
    let has_query_credential = query_carries_credential(query);
    let is_sse_fallback = uri == "/sse"
        || uri == "/sse/download"
        || (has_query_credential && live_sse_session_allows_query_token(&state, uri, query).await);
    if has_query_credential && !is_sse_fallback {
        let allow_query_token = {
            state.config.read().await.security.allow_query_token
        };
        if !allow_query_token {
            warn!(
                "🚫 U67f: rejected auth token in query string for {} -- use 'Authorization: Bearer <token>'",
                uri
            );
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "error": "query_token_rejected",
                    "message": "Query-string auth tokens are rejected. Use 'Authorization: Bearer <token>'. To allow the legacy ?token= fallback, set security.allow_query_token = true in tylluan.toml (not recommended)."
                })),
            )
                .into_response();
        }
    }

    // D-34: a guild credential is identified by the guild that minted it, not
    // by the ACL token tables (it is created at spawn and lives in memory).
    // Its ACL role is `default_role` -- identical to what the guild had with
    // the master token -- because the privilege reduction happens at the
    // operator gate, not in the per-guild ACL maps. `agent_id` is stamped as
    // `guild:<name>` so rate limits, audit rows and memory attribution stay
    // per guild.
    let guild_identity = if auth_kind == AclAuthKind::GuildToken {
        guild_authenticated_guild(bearer_token.as_deref())
    } else {
        None
    };
    let acl_role = if let Some(role) = acl_role_for_auth_kind(auth_kind) {
        role.to_string()
    } else if guild_identity.is_some() {
        let config = state.config.read().await;
        config.security.acl.default_role.clone()
    } else {
        resolve_acl_role(&state, bearer_token.as_deref(), agent_id.as_deref()).await
    };
    let acl_agent_id = if let Some(ref guild) = guild_identity {
        format!("guild:{guild}")
    } else {
        let config = state.config.read().await;
        let acl = &config.security.acl;
        match bearer_token {
            Some(ref token) => resolve_agent_id_for_token(token, acl),
            None => String::new(),
        }
    };

    ACL_AUTH_KIND.scope(auth_kind, async move {
        ACL_ROLE.scope(acl_role, async move {
            ACL_AGENT_ID.scope(acl_agent_id, async move {
                next.run(request).await
            }).await
        }).await
    }).await
}

// ── T-DSH-86: DNS-rebinding defense for the MCP/SSE HTTP endpoints ──────────
//
// The MCP spec (2025-06-18) requires servers to validate the `Origin` header on
// incoming connections. Only `/messages`, `/mcp`, `/api/v1/mcp`, `/sse` and
// `/sse/download` are guarded; federation/p2p and the rest of the API keep
// their existing behavior. This runs before the CORS layer and before auth.

/// Endpoints covered by [`validate_mcp_origin_host_middleware`].
pub const MCP_ORIGIN_GUARD_PATHS: [&str; 5] =
    ["/messages", "/mcp", "/api/v1/mcp", "/sse", "/sse/download"];

/// Host part of an `Origin`/`Host` authority (`[::1]:3030` → `::1`,
/// `127.0.0.1:47004` → `127.0.0.1`).
fn hostname_from_authority(authority: &str) -> &str {
    if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    }
}

/// `127.0.0.1`, `localhost` or `::1` (case-insensitive).
pub(crate) fn is_loopback_hostname(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// `http(s)://<loopback>[:port][/...]` — any port is accepted.
fn is_loopback_origin(origin: &str) -> bool {
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    !authority.is_empty() && is_loopback_hostname(hostname_from_authority(authority))
}

/// Loopback origins are always accepted; `allowed_origins` entries are an
/// explicit escape hatch for non-loopback callers (default: empty). `null`
/// (sandboxed page / opaque origin) is never accepted, not even if listed.
fn origin_is_allowed(origin: &str, allowed: &[String]) -> bool {
    let origin = origin.trim();
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return false;
    }
    is_loopback_origin(origin)
        || allowed
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case(origin))
}

/// Loopback hosts and the configured host are accepted, plus `allowed_hosts`
/// entries (hostname or authority form).
///
/// Called for every guarded path, in both bindings: in loopback the caller turns
/// a rejection into 403; outside loopback it goes through the D-147 staged mode
/// (observe by default, 403 only with `enforce_host_guard_nonloopback`).
fn host_is_allowed(host_header: &str, configured_host: &str, allowed: &[String]) -> bool {
    let host = hostname_from_authority(host_header);
    is_loopback_hostname(host)
        || host.eq_ignore_ascii_case(configured_host.trim())
        || allowed.iter().any(|entry| {
            let entry = entry.trim();
            entry.eq_ignore_ascii_case(host_header)
                || hostname_from_authority(entry).eq_ignore_ascii_case(host)
        })
}

/// D-147: peticiones con un `Host` no permitido a las que se dejó pasar porque el
/// kernel escucha fuera de loopback y `enforce_host_guard_nonloopback` está a
/// `false`. Si crece, o hay un cliente legítimo con un `Host` que no es el suyo
/// (se arregla añadiéndolo a `[nexus] allowed_hosts`) o hay un rebinding real.
static HOST_GUARD_NONLOOPBACK_OBSERVED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// D-147: expuesto en `GET /api/v1/metrics` como `host_guard.nonloopback_observed`.
pub(crate) fn host_guard_nonloopback_observed_count() -> u64 {
    HOST_GUARD_NONLOOPBACK_OBSERVED.load(std::sync::atomic::Ordering::Relaxed)
}

fn note_host_guard_nonloopback_observed() {
    HOST_GUARD_NONLOOPBACK_OBSERVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// D-147: el aviso se escribe como mucho una vez por minuto: un dashboard que
/// sondea `/api/v1` cada pocos segundos llenaría el log con la misma línea.
static HOST_GUARD_LAST_WARN_UNIX: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn should_warn_host_guard() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = HOST_GUARD_LAST_WARN_UNIX.load(std::sync::atomic::Ordering::Relaxed);
    if now.saturating_sub(last) >= 60 {
        HOST_GUARD_LAST_WARN_UNIX.store(now, std::sync::atomic::Ordering::Relaxed);
        true
    } else {
        false
    }
}

fn forbidden_origin_host(code: &str, message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// T-DSH-86: rejects DNS-rebinding attempts against the MCP/SSE endpoints.
///
/// - `Origin` present and not loopback → 403 (also covers `OPTIONS` preflight
///   and `Origin: null`).
/// - `Host` present and not loopback/configured/allowed while the kernel is
///   bound to loopback → 403. Bound elsewhere, D-147: observe (log + counter)
///   unless `enforce_host_guard_nonloopback` is `true`, which makes it 403 too.
/// - No `Origin` (Claude Code, mcp-remote, agents, curl) → passes untouched.
///
/// No exemption for authenticated callers: a valid bearer token does not make
/// an arbitrary web origin safe.
/// BUF-D4: ¿esta petición necesita validación de `Origin`? (CSRF)
///
/// MCP/SSE y la REST **mutante** (`/api/v1/*` con método distinto de GET/HEAD). Un GET no
/// cambia estado, así que no se le exige Origin: exigirlo rompería clientes legítimos que
/// sólo leen.
fn needs_origin_guard(path: &str, method: &axum::http::Method) -> bool {
    MCP_ORIGIN_GUARD_PATHS.contains(&path)
        || (path.starts_with("/api/v1/")
            && !matches!(
                *method,
                axum::http::Method::GET | axum::http::Method::HEAD
            ))
}

/// BUF-D4: ¿esta petición necesita validación de `Host`? (DNS rebinding)
///
/// Toda la API REST, **también los GET/HEAD**: un rebinding no necesita escribir nada para
/// leer la memoria del operador. Más MCP/SSE, como antes.
fn needs_host_guard(path: &str) -> bool {
    path.starts_with("/api/v1/") || MCP_ORIGIN_GUARD_PATHS.contains(&path)
}

pub async fn validate_mcp_origin_host_middleware(
    State(state): State<Arc<HttpState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    // T-DSH-87: the mutating REST surface (`/api/v1/*`, any method but GET/HEAD)
    // gets the same guard. A browser "simple" POST (no body or text/plain) needs
    // no preflight, so CORS alone does not stop it from purging memory or
    // reloading guilds. Non-browser clients send no Origin and pass untouched.
    //
    // BUF-D4: el **Host** se valida en TODA la API REST, GET/HEAD incluidos (los 141 GET
    // de lectura): un DNS rebinding no necesita escribir para leer. El Origin se queda
    // donde estaba (mutante + MCP/SSE), porque un GET no cambia estado y exigirlo rompería
    // clientes que sólo leen.
    let guard_origin = needs_origin_guard(&path, request.method());
    let guard_host = needs_host_guard(&path);
    if !guard_origin && !guard_host {
        return next.run(request).await;
    }
    let (configured_host, allowed_origins, allowed_hosts, enforce_nonloopback) = {
        let config = state.config.read().await;
        (
            config.nexus.host.clone(),
            config.nexus.allowed_origins.clone(),
            config.nexus.allowed_hosts.clone(),
            config.nexus.enforce_host_guard_nonloopback,
        )
    };
    if guard_origin
        && let Some(origin) = request.headers().get(ORIGIN) {
        let origin = origin.to_str().unwrap_or("");
        if !origin_is_allowed(origin, &allowed_origins) {
            warn!("MCP origin guard: rejected Origin '{origin}' on {path}");
            return forbidden_origin_host(
                "forbidden_origin",
                "Origin not allowed for MCP/SSE endpoints",
            );
        }
    }
    if guard_host
        && let Some(host) = request.headers().get(HOST)
    {
        let host = host.to_str().unwrap_or("");
        if !host_is_allowed(host, &configured_host, &allowed_hosts) {
            let bound_to_loopback = is_loopback_hostname(&configured_host);
            // D-147: en loopback el 403 es el de siempre. Fuera de loopback el
            // endurecimiento es escalonado: se avisa y se cuenta, y solo se
            // rechaza si el operador puso `enforce_host_guard_nonloopback`.
            if bound_to_loopback || enforce_nonloopback {
                warn!("MCP origin guard: rejected Host '{host}' on {path}");
                return forbidden_origin_host(
                    "forbidden_host",
                    if bound_to_loopback {
                        "Host not allowed for loopback-bound MCP/SSE endpoints"
                    } else {
                        "Host not allowed (enforce_host_guard_nonloopback)"
                    },
                );
            }
            note_host_guard_nonloopback_observed();
            if should_warn_host_guard() {
                warn!(
                    "MCP origin guard (modo aviso, D-147): Host '{host}' no permitido en {path} con \
                     binding fuera de loopback; se deja pasar y se cuenta en \
                     /api/v1/metrics host_guard.nonloopback_observed. Anadelo a [nexus] \
                     allowed_hosts si es tuyo, o pon enforce_host_guard_nonloopback = true."
                );
            }
        }
    }
    next.run(request).await
}

/// Sanitizes query string to prevent token leakage in logs.
pub fn sanitize_query(query: &str) -> String {
    if query.contains("token=") || query.contains("Authorization=") {
        query.split('&').map(|param| {
            if param.starts_with("token=") {
                "token=[REDACTED]"
            } else if param.starts_with("Authorization=") {
                "Authorization=[REDACTED]"
            } else {
                param
            }
        }).collect::<Vec<_>>().join("&")
    } else {
        query.to_string()
    }
}

/// U67f: does the request present credential material in the query string
/// (`?token=` / `?Authorization=`)? The middleware rejects it unless
/// `security.allow_query_token` is true. It is checked on the raw query, not
/// on whichever credential `extract_token()` would pick: otherwise a caller
/// could authorize with `?token=<válido>` while sending a bogus
/// `Authorization` header and dodge the rejection.
pub fn query_carries_credential(query: &str) -> bool {
    query.split('&').any(|pair| {
        let Some((key, value)) = pair.split_once('=') else {
            return false;
        };
        matches!(key, "token" | "Authorization") && !value.is_empty()
    })
}

/// Extracts the auth token from the `Authorization` header or, as a legacy
/// fallback, from the query string (`?token=` / `?Authorization=`). The
/// middleware decides whether the query form is acceptable (U67f); this
/// function only resolves which credential the request presented.
pub fn extract_token(headers: &HeaderMap, query: &str) -> Option<String> {
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(token.to_string());
    }

    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key != "token" && key != "Authorization" {
            return None;
        }
        Some(
            urlencoding::decode(value)
                .map(|decoded| decoded.into_owned())
                .unwrap_or_else(|_| value.to_string()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s04_peer_is_loopback_fails_closed_without_the_socket() {
        // S04 P-1: the dev bypass is scoped by the real TCP peer. No ConnectInfo
        // means the peer is unknown, and unknown must never be trusted.
        let unknown = axum::extract::Request::new(axum::body::Body::empty());
        assert!(
            !peer_is_loopback(&unknown),
            "no ConnectInfo must not read as loopback"
        );

        let peer = |addr: &str| {
            let mut request = axum::extract::Request::new(axum::body::Body::empty());
            request.extensions_mut().insert(axum::extract::ConnectInfo(
                addr.parse::<std::net::SocketAddr>().unwrap(),
            ));
            request
        };
        assert!(
            !peer_is_loopback(&peer("192.0.2.12:50505")),
            "a remote peer is not loopback"
        );
        assert!(
            !peer_is_loopback(&peer("10.0.0.7:50505")),
            "a LAN peer is not loopback"
        );
        assert!(
            peer_is_loopback(&peer("127.0.0.1:50505")),
            "IPv4 loopback is loopback"
        );
        assert!(
            peer_is_loopback(&peer("[::1]:50505")),
            "IPv6 loopback is loopback"
        );
    }

    #[test]
    fn test_gossip_endpoint_never_bypasses_auth() {
        // Regression test for the 2026-07-12 audit finding: /api/v1/gossip was
        // briefly exempted from bearer auth even though gossip_handler performs
        // zero verification of its own on incoming entries. This must stay
        // authenticated unless gossip_handler gains its own signature check.
        assert!(!is_public_bypass_path("/api/v1/gossip"));
    }

    #[test]
    fn test_federation_sync_endpoints_bypass_auth() {
        // These legitimately bypass the general middleware because they run
        // their own bearer-token check against the approved-peers list.
        assert!(is_public_bypass_path("/api/v1/federation/sync/receive"));
        assert!(is_public_bypass_path("/api/v1/federation/sync/export"));
        assert!(is_public_bypass_path("/api/v1/federation/ping"));
    }

    #[test]
    fn test_static_assets_and_prefixes_bypass_auth() {
        assert!(is_public_bypass_path("/assets/index-D7b39a.js"));
        assert!(is_public_bypass_path("/assets/vendor.css"));
        assert!(is_public_bypass_path("/js/main.js"));
        assert!(is_public_bypass_path("/css/app.css"));
        assert!(is_public_bypass_path("/index.html"));
        assert!(is_public_bypass_path("/favicon.ico"));
        assert!(is_public_bypass_path("/favicon.svg"));
        assert!(is_public_bypass_path("/health"));
        assert!(is_public_bypass_path("/ui"));
        assert!(is_public_bypass_path("/dashboard"));
        assert!(is_public_bypass_path("/"));
    }

    #[test]
    fn test_api_routes_never_bypass_by_file_extension() {
        // Anti-regression: arbitrary API routes ending in .js/.html/.css must never bypass auth
        assert!(!is_public_bypass_path("/api/v1/bash.html"));
        assert!(!is_public_bypass_path("/api/v1/export.js"));
        assert!(!is_public_bypass_path("/api/v1/user.css"));
        assert!(!is_public_bypass_path("/api/v1/image.png"));
        assert!(!is_public_bypass_path("/api/v1/data.svg"));
    }

    #[test]
    fn test_sanitize_query() {
        assert_eq!(sanitize_query(""), "");
        assert_eq!(sanitize_query("foo=bar"), "foo=bar");
        assert_eq!(sanitize_query("token=xyz"), "token=[REDACTED]");
        assert_eq!(sanitize_query("Authorization=abc"), "Authorization=[REDACTED]");
        assert_eq!(sanitize_query("foo=bar&token=xyz&baz=123"), "foo=bar&token=[REDACTED]&baz=123");
        assert_eq!(sanitize_query("Authorization=123&foo=bar"), "Authorization=[REDACTED]&foo=bar");
    }

    #[test]
    fn test_extract_token() {
        // 1. From header
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer my-secret-token".parse().unwrap());
        assert_eq!(extract_token(&headers, ""), Some("my-secret-token".to_string()));

        // 2. From query param
        let headers_empty = HeaderMap::new();
        assert_eq!(extract_token(&headers_empty, "token=my-secret-token"), Some("my-secret-token".to_string()));
        assert_eq!(extract_token(&headers_empty, "Authorization=my-secret-token-2"), Some("my-secret-token-2".to_string()));
        assert_eq!(extract_token(&headers_empty, "token=encoded%20token"), Some("encoded token".to_string()));
        assert_eq!(extract_token(&headers_empty, "foo=bar&token=xyz&baz=123"), Some("xyz".to_string()));

        // 3. Header takes priority
        assert_eq!(extract_token(&headers, "token=query-token"), Some("my-secret-token".to_string()));

        // 4. No token
        assert_eq!(extract_token(&headers_empty, "foo=bar&baz=123"), None);
    }

    #[test]
    fn u67f_query_carries_credential_detects_the_url_forms() {
        assert!(query_carries_credential("token=abc"));
        assert!(query_carries_credential("x=1&Authorization=abc&y=2"));
        assert!(!query_carries_credential(""));
        assert!(!query_carries_credential("x=1&y=2"));
        assert!(!query_carries_credential("token="));
        assert!(!query_carries_credential("mytoken=abc"));
    }

    #[test]
    fn u67f_query_token_rejected_by_default() {
        assert!(
            !crate::config::SecurityConfig::default().allow_query_token,
            "query-string auth tokens must be rejected unless the operator opts in"
        );
    }

    // M31-P1 (2026-07-25): these functions were implemented and wired weeks
    // ago (commit 53b7fac) but had zero direct unit coverage — only exercised
    // indirectly through handler-level integration paths. Added here as the
    // real remaining gap, not a new feature.

    use crate::config::AgentPermission;

    fn acl_with_permission(agent_id: &str, perm: AgentPermission) -> AclConfig {
        let mut acl = AclConfig::default();
        acl.agent_permissions.insert(agent_id.to_string(), perm);
        acl
    }

    #[test]
    fn test_agent_has_memory_isolation_true_when_configured() {
        let acl = acl_with_permission("alice", AgentPermission {
            scope: "read-write".to_string(),
            denied_tools: vec![],
            memory_isolation: true,
        });
        assert!(agent_has_memory_isolation("alice", &acl));
    }

    #[test]
    fn test_agent_has_memory_isolation_false_by_default() {
        let acl = AclConfig::default();
        assert!(!agent_has_memory_isolation("alice", &acl), "unconfigured agent must not be isolated");

        let acl_no_isolation = acl_with_permission("alice", AgentPermission {
            scope: "read-write".to_string(),
            denied_tools: vec![],
            memory_isolation: false,
        });
        assert!(!agent_has_memory_isolation("alice", &acl_no_isolation));
    }

    #[test]
    fn test_check_agent_id_tool_allowed_denies_listed_tool() {
        let acl = acl_with_permission("bob", AgentPermission {
            scope: "read-write".to_string(),
            denied_tools: vec!["tylluan_graph".to_string()],
            memory_isolation: false,
        });
        assert!(check_agent_id_tool_allowed("bob", "tylluan_graph", &acl).is_some());
        assert!(check_agent_id_tool_allowed("bob", "tylluan_recall", &acl).is_none());
    }

    #[test]
    fn test_check_agent_id_tool_allowed_denies_write_tools_for_readonly_scope() {
        let acl = acl_with_permission("readonly-bot", AgentPermission {
            scope: "read-only".to_string(),
            denied_tools: vec![],
            memory_isolation: false,
        });
        assert!(check_agent_id_tool_allowed("readonly-bot", "tylluan_remember", &acl).is_some());
        assert!(check_agent_id_tool_allowed("readonly-bot", "tylluan_do", &acl).is_some());
        assert!(check_agent_id_tool_allowed("readonly-bot", "tylluan_graph", &acl).is_some());
        assert!(check_agent_id_tool_allowed("readonly-bot", "tylluan_recall", &acl).is_none(), "read-only scope must still allow recall");
    }

    #[test]
    fn test_check_agent_id_tool_allowed_allows_unconfigured_agent() {
        let acl = AclConfig::default();
        assert!(check_agent_id_tool_allowed("nobody", "tylluan_remember", &acl).is_none(), "backward compat: no config means no restriction");
    }

    #[test]
    fn test_resolve_agent_id_for_token_returns_empty_when_unbound() {
        let acl = AclConfig::default();
        assert_eq!(resolve_agent_id_for_token("some-token", &acl), "");
    }

    #[test]
    fn test_resolve_agent_id_for_token_returns_bound_agent() {
        let mut acl = AclConfig::default();
        acl.token_agent_bindings.insert("tok-123".to_string(), "alice".to_string());
        assert_eq!(resolve_agent_id_for_token("tok-123", &acl), "alice");
    }

    // ── M19-P5: AgentsContract resolution tests ──────────────────────────

    use crate::security::agents_contract::{AgentsContract, AgentContractEntry};

    fn contract_with_entry(agent_id: &str, role: &str) -> AgentsContract {
        let mut agents = std::collections::HashMap::new();
        agents.insert(agent_id.to_string(), AgentContractEntry {
            role: role.to_string(),
            description: String::new(),
            wake: None,
        });
        AgentsContract { agents }
    }

    fn acl_with_role(role_name: &str, guilds: Vec<&str>) -> AclConfig {
        let mut roles = std::collections::HashMap::new();
        roles.insert(role_name.to_string(), guilds.iter().map(|s| s.to_string()).collect());
        AclConfig { default_role: "viewer".to_string(), roles, ..Default::default() }
    }

    #[test]
    fn test_resolve_acl_role_inner_explicit_token_wins() {
        // Explicitly-mapped token must always take precedence over any contract role.
        let contract = contract_with_entry("deep", "admin");
        let mut acl = acl_with_role("contributor", vec!["bash", "git"]);
        acl.tokens.insert("tok-admin".to_string(), "admin".to_string());
        acl.default_role = "viewer".to_string();

        let role = resolve_acl_role_inner(Some("tok-admin"), Some("deep"), &acl, &contract);
        assert_eq!(role, "admin", "explicit token mapping must win over contract");
    }

    #[test]
    fn test_resolve_acl_role_inner_contract_applied_when_default_token() {
        // H-01: unmapped token + contract entry for the X-Agent-Id header
        // only applies under the explicit operator opt-in
        // (`trust_agent_id_header`, default off).
        let contract = contract_with_entry("deep", "contributor");
        let mut acl = acl_with_role("contributor", vec!["bash", "git"]);
        acl.trust_agent_id_header = true;

        let role = resolve_acl_role_inner(Some("some-generic-token"), Some("deep"), &acl, &contract);
        assert_eq!(role, "contributor", "contract role must apply when token is not explicitly mapped");
    }

    #[test]
    fn test_resolve_acl_role_inner_no_contract_no_agent_falls_back() {
        let contract = AgentsContract::empty();
        let acl = acl_with_role("contributor", vec!["bash"]);

        let role = resolve_acl_role_inner(Some("unknown-token"), None, &acl, &contract);
        assert_eq!(role, "viewer", "must fall back to default_role when no contract match");
    }

    #[test]
    fn d5033_sin_credencial_no_aplica_el_contrato() {
        // (c) de la DoD. Antes se llamaba
        // `test_resolve_acl_role_inner_contract_applied_with_no_token` y afirmaba
        // lo contrario (era el agujero escrito como expectativa).
        // El nombre empieza por `d5033_` a proposito: la mutacion que pide el TL
        // (quitar `&& token.is_some()` del paso 2) se comprueba corriendo
        // `cargo test -p tylluan-kernel --lib d5033`, y este test tiene que entrar
        // en esa corrida para que el rojo sea visible.
        let contract = contract_with_entry("ci-bot", "contributor");
        let acl = acl_with_role("contributor", vec!["bash"]);
        assert!(acl.token_agent_bindings.is_empty());

        let role = resolve_acl_role_inner(None, Some("ci-bot"), &acl, &contract);
        assert_eq!(role, "viewer", "sin credencial el contrato no otorga rol (D5033)");
    }

    #[test]
    fn d5033_sin_credencial_un_admin_del_contrato_no_otorga_rol() {
        // Pedido explicito del TL (T5361): `resolve_acl_role_inner(None, Some(<agente
        // con rol admin en el contrato>), acl con bindings vacios, contrato)` y
        // exigir `default_role`. El rol `admin` si esta declarado en `acl.roles`
        // (como en el tylluan.toml real, linea 184 `admin = ["*"]`), asi que la
        // unica barrera que queda es que no hay credencial.
        // Con la mutacion 2 (quitar `&& token.is_some()`) esto queda en ROJO:
        // identity pasa a ser la cabecera y el contrato contesta "admin".
        let contract = contract_with_entry("claude-code", "admin");
        let mut acl = acl_with_role("writer", vec!["bash"]);
        acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
        assert!(acl.token_agent_bindings.is_empty());

        let role = resolve_acl_role_inner(None, Some("claude-code"), &acl, &contract);
        assert_eq!(role, acl.default_role.clone(), "sin credencial el contrato no puede dar admin");
    }

    // ── D5033: la identidad la pone la credencial, no la cabecera ────────────

    #[test]
    fn d5033_el_vinculo_de_la_credencial_manda_sobre_la_cabecera() {
        // (b) Token vinculado a `deep` + cabecera `X-Agent-Id: claude-code`.
        // El vinculo de la credencial es la identidad; la cabecera se ignora.
        // ANTES de D5033 esto devolvia "admin" (el rol de agents.toml del agente
        // que la cabecera nombra).
        let mut contract = contract_with_entry("deep", "writer");
        contract.agents.insert(
            "claude-code".to_string(),
            AgentContractEntry { role: "admin".to_string(), description: String::new(), wake: None },
        );
        let mut acl = acl_with_role("writer", vec!["bash"]);
        acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
        acl.default_role = "guest".to_string();
        acl.token_agent_bindings.insert("tok-deep".to_string(), "deep".to_string());

        let role = resolve_acl_role_inner(Some("tok-deep"), Some("claude-code"), &acl, &contract);
        assert_eq!(role, "writer", "la cabecera no puede subir de rol a un token vinculado");
    }

    #[test]
    fn h01_sin_vinculo_ni_opt_in_la_cabecera_no_otorga_admin() {
        // H-01 CONFIRMADO en vivo: credencial sin binding + `X-Agent-Id` de
        // un agente `admin` del contrato escalaba a admin de guilds. Antes
        // este test afirmaba ese comportamiento
        // (`d5033_sin_vinculos_la_cabecera_sigue_decidiendo...`); codificaba
        // el agujero, asi que se invierte: sin opt-in, la cabecera no es
        // identidad y el rol es `default_role`.
        let mut contract = contract_with_entry("claude-code", "admin");
        contract.agents.insert(
            "deep".to_string(),
            AgentContractEntry { role: "writer".to_string(), description: String::new(), wake: None },
        );
        let mut acl = acl_with_role("writer", vec!["bash"]);
        acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
        acl.default_role = "guest".to_string();
        assert!(acl.token_agent_bindings.is_empty());
        assert!(!acl.trust_agent_id_header, "el opt-in nace apagado");

        let role = resolve_acl_role_inner(Some("token-sin-vincular"), Some("claude-code"), &acl, &contract);
        assert_eq!(role, "guest", "sin binding ni opt-in la cabecera no otorga admin");
        let role = resolve_acl_role_inner(Some("token-sin-vincular"), Some("deep"), &acl, &contract);
        assert_eq!(role, "guest", "sin opt-in la cabecera tampoco otorga writer");
    }

    #[test]
    fn h01_con_opt_in_reader_si_pero_admin_y_comodin_no() {
        // Flota interna (D-71): con el opt-in explicito la cabecera puede
        // dar un rol de agente (reader), pero JAMAS admin ni un rol con `*`.
        let mut contract = contract_with_entry("oauth-reader", "reader");
        contract.agents.insert(
            "claude-code".to_string(),
            AgentContractEntry { role: "admin".to_string(), description: String::new(), wake: None },
        );
        contract.agents.insert(
            "super".to_string(),
            AgentContractEntry { role: "superuser".to_string(), description: String::new(), wake: None },
        );
        let mut acl = acl_with_role("reader", vec!["knowledge", "coloquio"]);
        acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
        acl.roles.insert("superuser".to_string(), vec!["*".to_string()]);
        acl.default_role = "guest".to_string();
        acl.trust_agent_id_header = true;

        assert_eq!(
            resolve_acl_role_inner(Some("jwt-oauth"), Some("oauth-reader"), &acl, &contract),
            "reader",
            "opt-in + reader del contrato = reader (D-71 sigue posible)"
        );
        assert_eq!(
            resolve_acl_role_inner(Some("jwt-oauth"), Some("claude-code"), &acl, &contract),
            "guest",
            "ni con opt-in la cabecera concede admin"
        );
        assert_eq!(
            resolve_acl_role_inner(Some("jwt-oauth"), Some("super"), &acl, &contract),
            "guest",
            "ni con opt-in la cabecera concede un rol con `*`"
        );
    }

    #[test]
    fn h01_token_mapeado_a_guest_no_escala_ni_con_opt_in() {
        // Asimetria pre-H-01: el token guest mapeado por HASH no coincidia
        // con `contains_key` en claro, caia a default y llegaba al contrato.
        // Mapeado (hash o claro) corta en el paso 1 siempre.
        let contract = contract_with_entry("claude-code", "admin");
        for clave in [acl_token_sha256("tok-guest"), "tok-guest".to_string()] {
            let mut acl = acl_with_role("writer", vec!["bash"]);
            acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
            acl.roles.insert("guest".to_string(), vec![]);
            acl.default_role = "guest".to_string();
            acl.tokens.insert(clave, "guest".to_string());
            acl.trust_agent_id_header = true;
            let role = resolve_acl_role_inner(Some("tok-guest"), Some("claude-code"), &acl, &contract);
            assert_eq!(role, "guest", "token mapeado a guest no escala por cabecera");
        }
    }

    #[test]
    fn h01_token_vinculado_sigue_funcionando_incluido_admin() {
        // La identidad del binding es configuracion del operador: un token
        // vinculado a un agente admin conserva admin (y la cabecera de otro
        // agente se ignora, D5033).
        let contract = contract_with_entry("claude-code", "admin");
        let mut acl = acl_with_role("writer", vec!["bash"]);
        acl.roles.insert("admin".to_string(), vec!["*".to_string()]);
        acl.default_role = "guest".to_string();
        acl.token_agent_bindings.insert("tok-cc".to_string(), "claude-code".to_string());

        assert_eq!(
            resolve_acl_role_inner(Some("tok-cc"), None, &acl, &contract),
            "admin",
            "token vinculado a agente admin = admin"
        );
        assert_eq!(
            resolve_acl_role_inner(Some("tok-cc"), Some("otro"), &acl, &contract),
            "admin",
            "la cabecera no cambia la identidad vinculada"
        );
    }

    #[test]
    fn d5033_cabecera_forjada_con_rol_inexistente_sigue_a_default() {
        // Un agente no declarado en el contrato, o con rol inexistente, sigue
        // cayendo a default_role tambien despues del cambio.
        let contract = contract_with_entry("deep", "no-existe-ese-rol");
        let mut acl = acl_with_role("writer", vec!["bash"]);
        acl.default_role = "guest".to_string();
        acl.token_agent_bindings.insert("tok-deep".to_string(), "deep".to_string());

        let role = resolve_acl_role_inner(Some("tok-deep"), Some("claude-code"), &acl, &contract);
        assert_eq!(role, "guest", "rol inexistente en el contrato -> default_role");
    }

    #[test]
    fn test_resolve_acl_role_inner_contract_unknown_agent_id_falls_back() {
        let contract = contract_with_entry("known-agent", "admin");
        let acl = acl_with_role("contributor", vec!["bash"]);

        let role = resolve_acl_role_inner(Some("tok"), Some("unknown-agent"), &acl, &contract);
        assert_eq!(role, "viewer", "unlisted agent_id must get default_role");
    }

    #[test]
    fn test_resolve_acl_role_inner_invalid_contract_role_falls_back() {
        // Agent declares a role that doesn't exist in acl.roles → fails safe to default_role.
        let contract = contract_with_entry("deep", "nonexistent-role");
        let acl = acl_with_role("contributor", vec!["bash"]);

        let role = resolve_acl_role_inner(Some("tok"), Some("deep"), &acl, &contract);
        assert_eq!(role, "viewer", "nonexistent contract role must fall back safely");
    }

    #[test]
    fn test_resolve_acl_role_inner_missing_file_is_noop() {
        // Empty contract (equivalent to missing .tylluan/agents.toml) must not change behavior.
        let contract = AgentsContract::empty();
        let acl = acl_with_role("contributor", vec!["bash"]);

        let role = resolve_acl_role_inner(Some("tok"), Some("any-agent"), &acl, &contract);
        assert_eq!(role, "viewer", "empty contract must not apply any role");
    }

    #[test]
    fn test_current_acl_role_fails_closed_outside_scope() {
        assert_eq!(current_acl_role(), None);
        assert_eq!(current_acl_context(), None);
    }

    #[test]
    fn test_context_for_channel_requires_authenticated_http_context() {
        use tylluan_common::types::Channel;

        assert!(context_for_channel(&Channel::Http { authenticated: false }).is_none());
        assert!(context_for_channel(&Channel::Unknown("test".into())).is_none());
        assert_eq!(context_for_channel(&Channel::Stdio), Some(AclContext::StdioLocalTrusted));
        assert_eq!(context_for_channel(&Channel::Local), Some(AclContext::InternalTrusted));
    }

    #[tokio::test]
    async fn test_explicit_trusted_context_is_required_for_admin_role() {
        ACL_CONTEXT
            .scope(AclContext::StdioLocalTrusted, async {
                assert_eq!(current_acl_role().as_deref(), Some("admin"));
            })
            .await;
    }
}

#[cfg(test)]
mod fase1_operator_tests {
    use super::*;

    #[test]
    fn operator_table_covers_management_and_excludes_agent_surfaces() {
        // Operator class (management / execution):
        // T-DSH-114: el interruptor del centinela es clase operador (config).
        assert!(operator_class_required("GET", "/api/v1/security/sentinel"));
        assert!(operator_class_required("POST", "/api/v1/security/sentinel/mode"));
        assert!(operator_class_required("POST", "/api/v1/admin/shutdown"));
        assert!(operator_class_required("POST", "/api/v1/maintenance/purge"));
        assert!(operator_class_required("PUT", "/api/v1/federation/peers/x/permissions"));
        assert!(operator_class_required("POST", "/api/v1/federation/peers/x/approve"));
        assert!(operator_class_required("DELETE", "/api/v1/federation/peers/x"));
        assert!(operator_class_required("POST", "/api/v1/federation/sharing/enable"));
        assert!(operator_class_required("POST", "/api/v1/bash"));
        assert!(operator_class_required("POST", "/api/v1/guilds/foo/start"));
        assert!(operator_class_required("POST", "/api/v1/guilds/foo/stop"));
        assert!(operator_class_required("POST", "/api/v1/mcp/external/discover"));
        assert!(operator_class_required("POST", "/api/v1/mcp/import"));
        assert!(operator_class_required("DELETE", "/api/v1/silva/nodes/n1"));
        assert!(operator_class_required("POST", "/api/v1/silva/edge"));
        assert!(operator_class_required("POST", "/api/v1/silva/consolidate"));
        assert!(operator_class_required("POST", "/api/v1/dispatches/42/approve"));
        // D-12: quarantine list exposes hostile text, release undoes a security
        // decision — both operator-class, GET included.
        assert!(
            operator_class_required("GET", "/api/v1/memory/quarantine"),
            "quarantine list must require the operator class"
        );
        assert!(
            operator_class_required("POST", "/api/v1/memory/quarantine/abc/release"),
            "quarantine release must require the operator class"
        );
        // T1253: operator-class diagnostic reads:
        assert!(
            operator_class_required("GET", "/api/v1/decide/shadow"),
            "shadow audit read is operator-class"
        );
        assert!(
            operator_class_required("GET", "/api/v1/silva/conflicted"),
            "conflicted-nodes read is operator-class"
        );
        // D228: setup/status shows absolute local paths and which inference
        // points go to the cloud, so an agent JWT or guild credential must not read it.
        assert!(
            operator_class_required("GET", "/api/v1/setup/status"),
            "setup/status leaks local paths and cloud points: operator-class"
        );
        // NOT operator (agent-class surfaces):
        assert!(!operator_class_required("GET", "/api/v1/federation/peers"));
        assert!(!operator_class_required("POST", "/api/v1/memory/write"));
        assert!(!operator_class_required("POST", "/api/v1/coloquio/channels/general/post"));
        assert!(!operator_class_required("POST", "/api/v1/guilds/foo/tools/git.status"));
        assert!(!operator_class_required("POST", "/api/v1/guilds/foo/call/git.status"));
        assert!(!operator_class_required("POST", "/api/v1/silva/node"));
        assert!(!operator_class_required("GET", "/api/v1/silva/nodes/n1"));
        // Inventory-forced classifications (TL 1210):
        assert!(operator_class_required("POST", "/api/v1/config"), "bare /api/v1/config save");
        assert!(operator_class_required("POST", "/api/v1/federation/sync"));
        assert!(operator_class_required("POST", "/api/v1/federation/sync/pull"));
        assert!(operator_class_required("POST", "/api/v1/federation/sync/both"));
        assert!(!operator_class_required("POST", "/api/v1/federation/sync/receive"), "peer-class stays");
        assert!(operator_class_required("POST", "/api/v1/inference/providers"));
        assert!(operator_class_required("POST", "/api/v1/security/scopes"));
        assert!(operator_class_required("POST", "/api/v1/skills"));
        assert!(!operator_class_required("POST", "/api/v1/inference/providers/openai/test"));
        assert!(!operator_class_required("GET", "/api/v1/inference/providers"), "reads stay generic");
        // D-157: escrituras de proveedores externos -> operador; lecturas y
        // el test de conexion siguen siendo genericos.
        assert!(operator_class_required("POST", "/api/v1/external-providers"));
        assert!(operator_class_required(
            "DELETE",
            "/api/v1/external-providers/openai"
        ));
        assert!(
            !operator_class_required("GET", "/api/v1/external-providers"),
            "reads stay generic"
        );
        assert!(
            !operator_class_required("POST", "/api/v1/external-providers/openai/test"),
            "el test de conexion no cambia estado"
        );
    }

    #[test]
    fn operator_gate_allows_only_master_and_dev() {
        assert!(operator_gate_allows(Some(AclAuthKind::MasterToken)));
        assert!(operator_gate_allows(Some(AclAuthKind::DevBypass)));
        assert!(!operator_gate_allows(Some(AclAuthKind::OAuthJwt)));
        assert!(!operator_gate_allows(Some(AclAuthKind::PublicBypass)));
        assert!(!operator_gate_allows(None), "absence is fail-closed");
        assert!(
            !operator_gate_allows(Some(AclAuthKind::GuildToken)),
            "D-34: a guild credential never satisfies the operator class"
        );
    }


    // ── D225: tokens de agente de `[security.acl.tokens]` ──────────────────

    fn acl_con_token(clave: &str, rol: &str) -> AclConfig {
        let mut acl = AclConfig::default();
        acl.tokens.insert(clave.to_string(), rol.to_string());
        acl
    }

    #[test]
    fn d225_token_hasheado_mapeado_autentica() {
        let token = "agente-deep-2026";
        let acl = acl_con_token(&acl_token_sha256(token), "contributor");
        assert_eq!(
            agent_token_kind(token, &acl),
            Some(AclAuthKind::AgentToken),
            "un token mapeado por hash es credencial de agente"
        );
        assert_eq!(
            resolve_role_for_token(token, &acl),
            "contributor",
            "el rol lo gobierna el mapeo del token, no la clase"
        );
    }

    #[test]
    fn d225_el_hash_guardado_no_autentica() {
        let token = "agente-deep-2026";
        let guardado = acl_token_sha256(token);
        let acl = acl_con_token(&guardado, "contributor");
        assert_eq!(
            agent_token_kind(&guardado, &acl),
            None,
            "presentar el valor guardado en la config no puede autenticar"
        );
    }

    #[test]
    fn d225_token_en_claro_mapeado_autentica() {
        let acl = acl_con_token("token-viejo-en-claro", "contributor");
        assert_eq!(
            agent_token_kind("token-viejo-en-claro", &acl),
            Some(AclAuthKind::AgentToken),
            "compatibilidad: las instalaciones antiguas mapean el token en claro"
        );
    }

    #[test]
    fn d225_token_desconocido_no_autentica() {
        let acl = acl_con_token("token-de-otro", "contributor");
        assert_eq!(agent_token_kind("token-que-no-existe", &acl), None);
        assert_eq!(agent_token_kind("", &acl), None, "vacio es fail-closed");
        assert_eq!(agent_token_kind("   ", &acl), None, "espacios son fail-closed");
    }

    #[test]
    fn d225_agent_token_no_es_clase_operador() {
        assert!(
            !operator_gate_allows(Some(AclAuthKind::AgentToken)),
            "un token de agente no puede configurar ni emitir tokens"
        );
        assert_eq!(
            acl_role_for_auth_kind(AclAuthKind::AgentToken),
            None,
            "sin rol fijo: gobierna `[security.acl.tokens]`"
        );
    }

    /// D-157: crear/borrar proveedores externos exige la clase operador, y un
    /// agente (credencial de guild o ausencia de credencial) NO la satisface:
    /// el middleware responde 403 antes de llegar al handler.
    #[test]
    fn d157_external_provider_writes_are_operator_class_only() {
        assert!(operator_class_required("POST", "/api/v1/external-providers"));
        assert!(operator_class_required(
            "DELETE",
            "/api/v1/external-providers/openai"
        ));
        assert!(!operator_gate_allows(Some(AclAuthKind::GuildToken)));
        assert!(!operator_gate_allows(None));
        assert!(!operator_gate_allows(Some(AclAuthKind::OAuthJwt)));
        assert!(operator_gate_allows(Some(AclAuthKind::MasterToken)));
    }

    /// D-34: the exception is exactly one route, one method. A list, not a
    /// prefix: `silva/edge/search` (read-only) and `silva/consolidate` stay
    /// operator-only.
    #[test]
    fn d34_guild_credential_has_exactly_one_operator_exception() {
        assert!(guild_operator_exception("POST", "/api/v1/silva/edge"));
        assert!(guild_operator_exception("post", "/api/v1/silva/edge"));
        assert!(!guild_operator_exception("GET", "/api/v1/silva/edge"));
        assert!(!guild_operator_exception("POST", "/api/v1/silva/edge/search"));
        assert!(!guild_operator_exception("POST", "/api/v1/silva/consolidate"));
        assert!(!guild_operator_exception("POST", "/api/v1/silva/node"));
        assert!(!guild_operator_exception("POST", "/api/v1/admin/shutdown"));
        assert!(!guild_operator_exception("POST", "/api/v1/maintenance/purge"));
    }

    /// Structural inventory (TL 1210): EVERY mutating route in the api_v1
    /// routing table must be explicitly classified — Operador through
    /// `operator_class_required`, or Agente/Par through the documented
    /// allowlist below (this test is the single classification record).
    /// A new unclassified mutating route FAILS here, so the blacklist in
    /// `operator_class_required` cannot silently leave new routes reachable
    /// by OAuth JWTs.
    #[test]
    fn route_inventory_every_mutating_route_is_classified() {
        const ROUTES_RS: &str = include_str!("api_v1/routes.rs");
        // Agente / Par / a-decidir — NON-operator mutating surfaces.
        // "a-decidir" marks the few the design (v2 §4) deferred to the TL.
        const AGENT_OR_PEER_CLASS: &[&str] = &[
            // S01: public on purpose (a client has no credential yet). Loopback only, grants
            // nothing without operator approval; covered by tests/s01_enrollment.rs.
            "/api/v1/acl/enroll",
            "/api/v1/acl/enroll/claim",
            // RUNTIME-CARDS: alta/renombrado de card = clase agente; el control de dueno
            // (403 si la card es de otro, owner vacio/operator solo operador) esta en el handler.
            "/api/v1/agent-cards/enroll",
            "/api/v1/agent-cards/{card_id}",
            "/api/v1/do",
            "/api/v1/decide",
            "/api/v1/guilds/{guild_name}/tools/{tool_name}",
            "/api/v1/guilds/{guild_name}/call/{tool_name}",
            "/api/v1/silva/node",
            "/api/v1/silva/node/{id}/shareable",
            "/api/v1/silva/save-cluster-summary",
            "/api/v1/silva/communities",
            "/api/v1/silva/graphrag-trigger", // a-decidir
            "/api/v1/silva/analyze",          // any(): POST accepted, read-only
            "/api/v1/silva/edge/search",      // POST read-only search
            "/api/v1/sessions/resume",
            "/api/v1/sessions/{session_id}",
            "/api/v1/ingest",
            "/api/v1/ingest/upload",
            "/api/v1/memory/reindex",
            "/api/v1/memory/write",
            "/api/v1/memory/search", // any(): read-only
            "/api/v1/inference/providers/{name}/test", // a-decidir (ADR-020)
            "/api/v1/external-providers/{name}/test",  // a-decidir (ADR-020)
            "/api/v1/test-connection",
            "/api/v1/mailbox/send",
            "/api/v1/agent-memories/{agent_id}",
            "/api/v1/session-digest",
            "/api/v1/blackboard/plan",
            "/api/v1/blackboard/tasks/{msg_id}/done",
            "/api/v1/tylluan_graph",
            "/api/v1/federation/sync/receive", // Par (own bypass auth)
            "/api/v1/routing/anchors",
            "/api/v1/routing/anchors/reembed",
            "/api/v1/coloquio/channels",
            "/api/v1/coloquio/channels/{id}",
            "/api/v1/coloquio/channels/{id}/post",
            "/api/v1/coloquio/channels/{id}/read",
            "/api/v1/coloquio/channels/{id}/typing",
            "/api/v1/coloquio/repair-msgids",
            "/api/v1/coloquio/documents",
            "/api/v1/coloquio/documents/{id}",
            "/api/v1/coloquio/documents/{id}/append",
            "/api/v1/canvas/{channel}/nodes",
            "/api/v1/nodes/{agent_id}/register",
            "/api/v1/nodes/{agent_id}/send",
            "/api/v1/nodes/broadcast",
            "/api/v1/nodes/{agent_id}/program",
            "/api/v1/nodes/{agent_id}/unregister",
            "/api/v1/journal/{agent_id}/checkin",
            "/api/v1/agents/session/start",
            "/api/v1/agents/session/stop",
            "/api/v1/agents/heartbeat",
            "/api/v1/work-contracts",
            "/api/v1/work-contracts/{id}/tick",
            "/api/v1/work-contracts/{id}/deliver",
            "/api/v1/work-contracts/{id}/vote",
            "/api/v1/work-contracts/{id}/close",
            "/api/v1/work-contracts/{id}/context/decision",
            "/api/v1/work-contracts/{id}/context/pointer",
            "/api/v1/mesh/refresh", // a-decidir
            "/api/v1/gossip",       // a-decidir
            "/api/v1/eval/run",     // a-decidir
            "/api/v1/embed",        // a-decidir
            "/api/v1/stigmergy/traces",
        ];

        let mut unclassified: Vec<String> = Vec::new();
        let mut mutating_total = 0usize;
        let mut operator_total = 0usize;
        for line in ROUTES_RS.lines() {
            let Some(pos) = line.find(".route(\"") else { continue };
            let rest = &line[pos + 8..];
            let Some(end) = rest.find('"') else { continue };
            let path = &rest[..end];
            let handlers = &rest[end..];
            let mut methods: Vec<&str> = Vec::new();
            if handlers.contains("post(") { methods.push("POST"); }
            if handlers.contains("put(") { methods.push("PUT"); }
            if handlers.contains("delete(") { methods.push("DELETE"); }
            if handlers.contains("patch(") { methods.push("PATCH"); }
            if handlers.contains("any(") {
                methods.extend_from_slice(&["POST", "PUT", "DELETE", "PATCH"]);
            }
            if methods.is_empty() { continue; }
            mutating_total += 1;
            if methods.iter().any(|m| operator_class_required(m, path)) {
                operator_total += 1;
                continue;
            }
            if AGENT_OR_PEER_CLASS.contains(&path) { continue; }
            unclassified.push(path.to_string());
        }
        assert!(
            mutating_total >= 110,
            "parser sanity: expected the full mutating table (~121), saw {mutating_total}"
        );
        assert!(
            unclassified.is_empty(),
            "Unclassified mutating route(s) — classify each as Operador in \
             operator_class_required(), or add it to AGENT_OR_PEER_CLASS in this test:\n{}",
            unclassified.join("\n")
        );
        assert!(
            operator_total >= 50,
            "operator-class surfaces sanity (split too small): {operator_total} of {mutating_total}"
        );
    }
}

/// Fase 2 (D-3): desafios `WWW-Authenticate`. Funciones puras; la respuesta
/// HTTP completa (401/403 sobre el router real) vive en
/// `tests/oauth_f2_scope_challenges.rs`.
#[cfg(test)]
mod fase3_scope_tests {
    use super::*;

    fn oauth() -> OAuthState {
        OAuthState::new("http://localhost:3030/".to_string())
    }

    #[test]
    fn bearer_challenge_points_to_protected_resource_metadata() {
        assert_eq!(
            bearer_challenge(&oauth(), &HeaderMap::new()),
            "Bearer resource_metadata=\"http://localhost:3030/.well-known/oauth-protected-resource\", scope=\"mcp\""
        );
    }

    /// Un cliente que entró por 127.0.0.1 debe recibir un `resource_metadata` en
    /// 127.0.0.1 (no en localhost, que en Windows va primero a ::1 y el kernel
    /// solo escucha en IPv4); un `Host` hostil no cambia lo anunciado.
    #[test]
    fn challenge_reflects_loopback_alias_but_ignores_hostile_host() {
        use axum::http::header::HOST;
        let mut loopback = HeaderMap::new();
        loopback.insert(HOST, "127.0.0.1:3030".parse().unwrap());
        assert!(
            bearer_challenge(&oauth(), &loopback)
                .contains("resource_metadata=\"http://127.0.0.1:3030/.well-known/oauth-protected-resource\""),
            "{}",
            bearer_challenge(&oauth(), &loopback)
        );
        assert!(
            insufficient_scope_challenge(&oauth(), &loopback, &[SCOPE_OPERATOR])
                .contains("resource_metadata=\"http://127.0.0.1:3030/")
        );
        for host in ["evil.example", "evil.example:3030", "127.0.0.1:9999", "localhost.evil.com:3030"] {
            let mut h = HeaderMap::new();
            h.insert(HOST, host.parse().unwrap());
            assert!(
                bearer_challenge(&oauth(), &h).contains("http://localhost:3030/.well-known/"),
                "Host: {host}"
            );
        }
    }

    #[test]
    fn insufficient_scope_challenge_names_error_and_scope() {
        let c = insufficient_scope_challenge(&oauth(), &HeaderMap::new(), &[SCOPE_OPERATOR]);
        assert!(c.starts_with("Bearer error=\"insufficient_scope\""), "{c}");
        assert!(c.contains("scope=\"operator\""), "{c}");
        assert!(
            c.contains("resource_metadata=\"http://localhost:3030/.well-known/oauth-protected-resource\""),
            "{c}"
        );
    }

    /// MCP exige TODOS los scopes necesarios en un unico desafio, no una
    /// respuesta por scope.
    #[test]
    fn insufficient_scope_challenge_lists_every_scope_in_one_header() {
        let c = insufficient_scope_challenge(&oauth(), &HeaderMap::new(), &[SCOPE_OPERATOR, "federation:admin"]);
        assert!(c.contains("scope=\"operator federation:admin\""), "{c}");
        assert_eq!(c.matches("resource_metadata=").count(), 1, "{c}");
    }
}

/// T-DSH-86 tests: Origin/Host rules for the MCP/SSE DNS-rebinding guard.
#[cfg(test)]
mod mcp_origin_guard_tests {
    use super::*;

    #[test]
    fn loopback_origins_are_accepted_any_port() {
        for origin in [
            "http://127.0.0.1:47004",
            "http://localhost",
            "https://[::1]:3030",
            "http://LOCALHOST:5173",
        ] {
            assert!(is_loopback_origin(origin), "{origin}");
            assert!(origin_is_allowed(origin, &[]), "{origin}");
        }
    }

    #[test]
    fn hostile_origins_are_rejected() {
        for origin in [
            "http://evil.example",
            "https://127.0.0.1.evil.example",
            "null",
            "",
            "http://[::2]:3030",
            "file:///tmp/x",
        ] {
            assert!(!is_loopback_origin(origin), "{origin}");
            assert!(!origin_is_allowed(origin, &[]), "{origin}");
        }
    }

    #[test]
    fn allowed_origins_list_is_an_explicit_escape_hatch() {
        let allowed = vec!["http://app.example".to_string()];
        assert!(origin_is_allowed("http://app.example", &allowed));
        assert!(!origin_is_allowed("http://other.example", &allowed));
        assert!(!origin_is_allowed("null", &["null".to_string()]));
    }

    #[test]
    fn host_validation_accepts_loopback_configured_and_allowed() {
        let none: Vec<String> = Vec::new();
        assert!(host_is_allowed("127.0.0.1:47004", "127.0.0.1", &none));
        assert!(host_is_allowed("localhost:3030", "127.0.0.1", &none));
        assert!(host_is_allowed("[::1]:47004", "127.0.0.1", &none));
        assert!(host_is_allowed("127.0.0.1", "localhost", &none));
        assert!(!host_is_allowed("evil.example", "127.0.0.1", &none));
        assert!(!host_is_allowed("127.0.0.1.evil.example", "127.0.0.1", &none));
        let allowed = vec!["tunnel.example".to_string()];
        assert!(host_is_allowed("tunnel.example:47004", "127.0.0.1", &allowed));
    }

    #[test]
    fn authority_hostname_strips_ipv6_brackets_and_port() {
        assert_eq!(hostname_from_authority("[::1]:3030"), "::1");
        assert_eq!(hostname_from_authority("127.0.0.1:47004"), "127.0.0.1");
        assert_eq!(hostname_from_authority("localhost"), "localhost");
    }

    #[test]
    fn guard_covers_exactly_the_mcp_sse_paths() {
        assert_eq!(
            MCP_ORIGIN_GUARD_PATHS,
            ["/messages", "/mcp", "/api/v1/mcp", "/sse", "/sse/download"]
        );
    }
    /// BUF-D4: el **Host** se valida en toda la API REST, GET/HEAD incluidos.
    ///
    /// Antes el guard solo miraba MCP/SSE y `/api/v1/*` mutante, así que un DNS rebinding
    /// sobre un GET de lectura no se comprobaba. El Origin se queda como estaba (CSRF):
    /// un GET no cambia estado y exigirlo rompería a los clientes que sólo leen.
    #[test]
    fn bufd4_el_host_se_valida_en_toda_la_api_rest_y_el_origin_solo_en_lo_mutante() {
        use axum::http::Method;

        // Lectura: Host sí, Origin no.
        assert!(needs_host_guard("/api/v1/memory/nodes"));
        assert!(!needs_origin_guard("/api/v1/memory/nodes", &Method::GET));
        assert!(!needs_origin_guard("/api/v1/memory/nodes", &Method::HEAD));

        // Escritura: las dos, como antes de BUF-D4.
        assert!(needs_host_guard("/api/v1/memory/nodes"));
        assert!(needs_origin_guard("/api/v1/memory/nodes", &Method::POST));
        assert!(needs_origin_guard("/api/v1/memory/nodes", &Method::DELETE));

        // MCP/SSE: las dos, sin cambios.
        assert!(needs_origin_guard("/messages", &Method::GET));
        assert!(needs_host_guard("/messages"));
        assert!(needs_origin_guard("/sse", &Method::GET));
        assert!(needs_host_guard("/sse/download"));

        // Fuera de la API: nada (health y el dashboard no se tocan).
        assert!(!needs_host_guard("/health"));
        assert!(!needs_origin_guard("/health", &Method::GET));
        assert!(!needs_host_guard("/"));
    }

    /// BUF-D4: la cadena completa corta el rebinding en un GET de lectura.
    ///
    /// `needs_host_guard` manda mirar el Host y `host_is_allowed` rechaza el ajeno: junto
    /// con el binding a loopback, eso es el 403 `forbidden_host` de un GET.
    #[test]
    fn bufd4_un_get_con_host_ajeno_se_corta() {
        let ninguno: Vec<String> = Vec::new();
        let path = "/api/v1/memory/quarantine";

        assert!(needs_host_guard(path), "un GET de la API tiene que mirar el Host");
        assert!(
            host_is_allowed("127.0.0.1:47004", "127.0.0.1", &ninguno),
            "el cliente local sigue entrando por loopback"
        );
        assert!(
            host_is_allowed("localhost:47004", "127.0.0.1", &ninguno),
            "y por localhost, que es loopback"
        );
        assert!(
            !host_is_allowed("evil.example:47004", "127.0.0.1", &ninguno),
            "un Host ajeno (rebinding) se rechaza aunque sea un GET"
        );
        assert!(
            !host_is_allowed("127.0.0.1.evil.example", "127.0.0.1", &ninguno),
            "y el truco de prefijo tampoco cuela"
        );
    }
}

#[cfg(test)]
mod d68_acl_tests {
    use super::*;

    #[test]
    fn default_acl_role_is_guest_and_denies_every_guild() {
        let acl = AclConfig::default();
        assert_eq!(acl.default_role, "guest");
        assert!(acl.roles.is_empty(), "default roles must be empty");
        assert!(!acl_can_access("guest", "bash", &acl));
        assert!(!acl_can_access("guest", "knowledge", &acl));
        assert!(acl_can_access("admin", "bash", &acl), "admin remains the explicit operator role");
    }

    #[test]
    fn master_credential_is_explicit_operator_role() {
        assert_eq!(acl_role_for_auth_kind(AclAuthKind::MasterToken), Some("admin"));
        assert_eq!(acl_role_for_auth_kind(AclAuthKind::MasterTokenQuery), Some("admin"));
        assert_eq!(acl_role_for_auth_kind(AclAuthKind::DevBypass), Some("admin"));
        assert_eq!(acl_role_for_auth_kind(AclAuthKind::OAuthJwt), None);
        assert_eq!(acl_role_for_auth_kind(AclAuthKind::GuildToken), None);
    }

    #[test]
    fn unlisted_oauth_identity_gets_guest_not_admin() {
        let acl = AclConfig::default();
        let contract = crate::security::agents_contract::AgentsContract::empty();
        let role = resolve_acl_role_inner(Some("jwt-without-mapping"), Some("agent-x"), &acl, &contract);
        assert_eq!(role, "guest");
        assert!(!acl_can_access(&role, "bash", &acl));
    }
}

#[cfg(test)]
mod d71_oauth_reader_tests {
    use super::*;
    use crate::security::agents_contract::{AgentContractEntry, AgentsContract};

    fn reader_acl_and_contract() -> (AclConfig, AgentsContract) {
        let mut roles = std::collections::HashMap::new();
        roles.insert(
            "reader".to_string(),
            vec!["knowledge".to_string(), "monitor".to_string()],
        );
        let acl = AclConfig {
            default_role: "guest".to_string(),
            roles,
            // H-01: D-71 (reader via X-Agent-Id) exige el opt-in explicito.
            trust_agent_id_header: true,
            ..Default::default()
        };

        let mut agents = std::collections::HashMap::new();
        agents.insert(
            "oauth-reader".to_string(),
            AgentContractEntry {
                role: "reader".to_string(),
                description: "read-only OAuth client".to_string(),
                wake: None,
            },
        );
        (acl, AgentsContract { agents })
    }

    #[test]
    fn mapped_oauth_agent_gets_reader_and_unmapped_stays_guest() {
        let (acl, contract) = reader_acl_and_contract();

        let mapped = resolve_acl_role_inner(
            Some("opaque-oauth-jwt"),
            Some("oauth-reader"),
            &acl,
            &contract,
        );
        assert_eq!(mapped, "reader");
        assert!(acl_can_access(&mapped, "knowledge", &acl));
        assert!(!acl_can_access(&mapped, "bash", &acl));

        let unmapped = resolve_acl_role_inner(
            Some("opaque-oauth-jwt"),
            None,
            &acl,
            &contract,
        );
        assert_eq!(unmapped, "guest");

        // H-01: sin el opt-in, ni siquiera reader sale de la cabecera.
        let mut sin_opt_in = acl.clone();
        sin_opt_in.trust_agent_id_header = false;
        assert_eq!(
            resolve_acl_role_inner(
                Some("opaque-oauth-jwt"),
                Some("oauth-reader"),
                &sin_opt_in,
                &contract,
            ),
            "guest",
            "default off: la cabecera no es identidad"
        );
        assert!(!acl_can_access(&unmapped, "knowledge", &acl));
    }
}
