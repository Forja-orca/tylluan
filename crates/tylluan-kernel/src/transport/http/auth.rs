use axum::{
    Json,
    extract::{Request, State},
    http::{StatusCode, HeaderMap, header::{HOST, ORIGIN, WWW_AUTHENTICATE}},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::task_local;
use tracing::warn;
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
    /// Pentest A/K-02: clave estable de la credencial (hash truncado,
    /// nunca el secreto). Distingue tokens y une identidades Sybil que
    /// comparten credencial. Vacío = sin principal instalado.
    pub static ACL_PRINCIPAL: String;
}

pub mod decide;
pub mod principal;
pub use decide::{decide, decide_with_minor, CanonicalRequest, Decision, DenyReason, MinorGate, Surface};
pub use principal::{current_principal_key, MinClass, Principal};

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
    /// Oleada 2 bloque 1: sesion del panel con cookie HttpOnly
    /// (tower-sessions + store rusqlite propio, revocable en servidor).
    /// Es clase operador: nace de presentar el token maestro en el
    /// login. Las peticiones mutantes por cookie exigen CSRF; el
    /// bearer por cabecera no se toca.
    PanelSession,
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
    // B11: permisos por agente en forma canónica en ambos lados; una
    // grafía con espacios/mayúsculas no se salta el denied_tools propio.
    let perm = principal::canonical_agent_id(agent_id).and_then(|want| {
        acl.agent_permissions
            .iter()
            .find(|(k, _)| principal::canonical_agent_id(k).as_deref() == Some(want.as_str()))
            .map(|(_, v)| v)
    });
    if let Some(perm) = perm {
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
    let Some(want) = principal::canonical_agent_id(agent_id) else {
        return false;
    };
    acl.agent_permissions
        .iter()
        .find(|(k, _)| principal::canonical_agent_id(k).as_deref() == Some(want.as_str()))
        .map(|(_, p)| p.memory_isolation)
        .unwrap_or(false)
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
            || uri == "/api/v1/acl/enroll/claim"
            // Oleada 2 bloque 1: login del panel, auth propia (token
            // maestro en el cuerpo + rate limit de superficie publica).
            || uri == "/api/v1/panel/session/login"
            // Emparejamiento por codigo: auth propia (codigo de un solo uso
            // en el cuerpo, 5 fallos lo invalidan, rate limit por IP).
            || uri == "/api/v1/panel/session/pair"
            || uri == "/api/v1/panel/session/pair/status";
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
/// Legacy prefix/exact list kept as a safety net for paths that are not (yet)
/// in the explicit `ROUTE_CLASSES` table: `route_class` maps anything this
/// list flags to `RouteClass::Operator` even without a table entry, so an
/// unregistered management path can never fall to a weaker class. The
/// public `operator_class_required` below delegates to `route_class`.
fn operator_class_required_legacy(method: &str, path: &str) -> bool {
    let m = method.to_ascii_uppercase();
    // Whole management areas
    if path.starts_with("/api/v1/admin/")
        || path.starts_with("/api/v1/maintenance/")
        || path == "/api/v1/config"
        || path.starts_with("/api/v1/config/")
        || path.starts_with("/api/v1/mcp/external")
        || path == "/api/v1/mcp/import"
        || path.starts_with("/api/v1/security/sentinel")
        || path.starts_with("/api/v1/security/guardian-")
        || path == "/api/v1/inference/llama/start"
        || path == "/api/v1/inference/llama/stop"
        || path == "/api/v1/inference/models/download"
        || (m == "POST" && path.starts_with("/api/v1/inference/points/"))
        || path.starts_with("/api/v1/autoresearch/")
        || path.starts_with("/api/v1/a2a/agents")
        || path.starts_with("/api/v1/dispatches/")
        // U03 fase 1: crear misiones de importacion es clase Operador.
        // U03 fase guild (2026-12-07, alt. A de DISENO_U03_GUILD.md): la LECTURA
        // (GET list/get) pasa a agent-class para que el guild `repo_import`
        // (token agent-class, D-34) pueda consultar misiones; POST sigue Operador.
        || (m != "GET" && path.starts_with("/api/v1/repo-import"))
        // RUNTIME-CARDS F4 + E2.2: escribir en el Runtime es solo
        // operador (y solo-humano en el handler); validate en seco es
        // la unica escritura sin efectos abierta a reader+.
        || (m != "GET" && path.starts_with("/api/v1/runtime/")
            && path != "/api/v1/runtime/workflows/validate")
        || (m == "GET" && (path == "/api/v1/runtime/config"
            || path.ends_with("/export") && path.starts_with("/api/v1/runtime/workflows/")
            || path.ends_with("/versions") && path.starts_with("/api/v1/runtime/profiles/")))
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
    // PANEL-27dic: borrar una skill de proyecto es escritura de config.
    if m == "DELETE" && path.starts_with("/api/v1/skills/") {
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
    // Oleada 1.5/1.6: confirmar/revocar/revivir memoria es del operador.
    if path.starts_with("/api/v1/memory/authority") {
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

// ── H-02: autorización REST deny-by-default ─────────────────────────────────
//
// Antes, una ruta no listada en `operator_class_required` solo exigía estar
// autenticado: un token `guest` (sin guilds) o un JWT OAuth `scope=mcp`
// podía leer/publicar/crear y BORRAR canales de Coloquio, escribir memoria,
// etc. (confirmado en vivo). Ahora TODA ruta registrada tiene una clase
// explícita en `ROUTE_CLASSES` (único sitio) y una ruta sin clasificar se
// deniega (403 `route_not_classified`). El test de inventario
// `h02_toda_ruta_registrada_esta_clasificada` parsea las fuentes de rutas y
// falla si una ruta nueva no está en la tabla o si la tabla tiene entradas
// muertas.

/// Clase de autorización de una ruta REST registrada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteClass {
    /// Sin credencial: auth propia del handler (federación, OAuth, enroll
    /// loopback) o superficie pública sin datos (health, discovery).
    Public,
    /// Cualquier credencial válida, incluido `guest`/OAuth-mcp. Solo
    /// transporte MCP (la ACL por tool/guild vive dentro) y whoami.
    Authenticated,
    /// Rol mínimo reader (o credencial interna de guild / maestro).
    AgentRead,
    /// Rol mínimo writer (o credencial interna de guild / maestro).
    AgentWrite,
    /// Solo token maestro por cabecera (o dev bypass loopback).
    Operator,
    /// Solo operador REAL humano (oleada 5-G, residual A-1): token
    /// maestro por cabecera o sesion de panel. El dev-bypass y el
    /// agente stdio del IDE son clase operador para ACL, pero son
    /// agentes: no liberan contenciones, no confirman avisos, no
    /// aplican/rollback autocuracion, no prueban el webhook ni
    /// exportan el guardian. `decide()` lo juzga con
    /// `Principal::is_human_operator()` (contexto incluido).
    HumanOperator,
}

/// Tabla explícita (método, plantilla, clase) de TODAS las rutas registradas
/// en `api_v1/routes.rs`, `transport/http/mod.rs` y `transport/http/sse.rs`.
/// `"*"` = registrada con `any()`. Añadir una ruta sin su fila aquí la deja
/// denegada y pone rojo el test de inventario: clasificar es obligatorio.
pub const ROUTE_CLASSES: &[(&str, &str, RouteClass)] = &[
    ("GET", "/", RouteClass::Public),
    ("GET", "/.well-known/agent-card.json", RouteClass::Public),
    ("GET", "/.well-known/oauth-authorization-server", RouteClass::Public),
    ("GET", "/.well-known/oauth-protected-resource", RouteClass::Public),
    ("POST", "/a2a", RouteClass::AgentWrite),
    ("GET", "/api/v1/a2a/agents", RouteClass::Operator),
    ("POST", "/api/v1/a2a/agents", RouteClass::Operator),
    ("DELETE", "/api/v1/a2a/agents/{id}", RouteClass::Operator),
    ("PUT", "/api/v1/a2a/agents/{id}", RouteClass::Operator),
    ("POST", "/api/v1/a2a/agents/{id}/test", RouteClass::Operator),
    ("POST", "/api/v1/acl/enroll", RouteClass::Public),
    ("POST", "/api/v1/acl/enroll/claim", RouteClass::Public),
    ("POST", "/api/v1/acl/enroll/decide", RouteClass::Operator),
    ("GET", "/api/v1/acl/enroll/pending", RouteClass::Operator),
    ("GET", "/api/v1/acl/tokens", RouteClass::Operator),
    ("POST", "/api/v1/acl/tokens", RouteClass::Operator),
    ("GET", "/api/v1/admin/audit", RouteClass::Operator),
    ("GET", "/api/v1/admin/audit/file", RouteClass::Operator),
    ("POST", "/api/v1/admin/emergency-kill", RouteClass::Operator),
    ("POST", "/api/v1/admin/kill-guild/{name}", RouteClass::Operator),
    ("POST", "/api/v1/admin/meta-prune", RouteClass::Operator),
    ("POST", "/api/v1/admin/reload", RouteClass::Operator),
    ("POST", "/api/v1/admin/shutdown", RouteClass::Operator),
    ("GET", "/api/v1/agent-cards", RouteClass::AgentRead),
    ("POST", "/api/v1/agent-cards/enroll", RouteClass::AgentWrite),
    ("GET", "/api/v1/agent-cards/{card_id}", RouteClass::AgentRead),
    ("PATCH", "/api/v1/agent-cards/{card_id}", RouteClass::AgentWrite),
    ("GET", "/api/v1/agent-cards/{card_id}/nodes", RouteClass::AgentRead),
    ("DELETE", "/api/v1/agent-memories/{agent_id}", RouteClass::Operator),
    ("GET", "/api/v1/agent-memories/{agent_id}", RouteClass::AgentWrite),
    ("GET", "/api/v1/agent-memories/{agent_id}/summary", RouteClass::AgentWrite),
    ("GET", "/api/v1/agent-profiles", RouteClass::AgentRead),
    ("GET", "/api/v1/agents", RouteClass::AgentRead),
    ("POST", "/api/v1/agents/heartbeat", RouteClass::AgentWrite),
    ("GET", "/api/v1/agents/session", RouteClass::AgentRead),
    ("POST", "/api/v1/agents/session/start", RouteClass::AgentWrite),
    ("POST", "/api/v1/agents/session/stop", RouteClass::AgentWrite),
    ("GET", "/api/v1/agents/stats", RouteClass::AgentRead),
    ("GET", "/api/v1/approvals", RouteClass::AgentRead),
    ("POST", "/api/v1/approvals/{id}/approve", RouteClass::Operator),
    ("POST", "/api/v1/approvals/{id}/hold", RouteClass::Operator),
    ("POST", "/api/v1/approvals/{id}/reject", RouteClass::Operator),
    ("POST", "/api/v1/approvals/{id}/withdraw", RouteClass::Operator),
    ("GET", "/api/v1/audit", RouteClass::Operator),
    ("GET", "/api/v1/audit/latency", RouteClass::Operator),
    ("GET", "/api/v1/audit/logs", RouteClass::Operator),
    ("GET", "/api/v1/audit/trail", RouteClass::Operator),
    ("GET", "/api/v1/audit/verify", RouteClass::Operator),
    ("POST", "/api/v1/autoresearch/evaluate", RouteClass::Operator),
    ("POST", "/api/v1/autoresearch/start", RouteClass::Operator),
    ("POST", "/api/v1/autoresearch/stop", RouteClass::Operator),
    ("GET", "/api/v1/autoresearch/summary", RouteClass::Operator),
    ("POST", "/api/v1/bash", RouteClass::Operator),
    ("GET", "/api/v1/blackboard", RouteClass::AgentRead),
    ("POST", "/api/v1/blackboard/plan", RouteClass::AgentWrite),
    ("GET", "/api/v1/blackboard/tasks/{agent}", RouteClass::AgentRead),
    ("POST", "/api/v1/blackboard/tasks/{msg_id}/done", RouteClass::AgentWrite),
    ("GET", "/api/v1/canary", RouteClass::AgentRead),
    ("GET", "/api/v1/canvas/ws", RouteClass::AgentWrite),
    ("POST", "/api/v1/canvas/{channel}/nodes", RouteClass::AgentWrite),
    ("GET", "/api/v1/capabilities", RouteClass::AgentRead),
    ("GET", "/api/v1/capability-registry", RouteClass::AgentRead),
    ("GET", "/api/v1/capability-registry/{guild}", RouteClass::AgentRead),
    ("GET", "/api/v1/collective/heatmap", RouteClass::AgentRead),
    ("GET", "/api/v1/collective/pulse", RouteClass::AgentRead),
    ("GET", "/api/v1/collective/reputation", RouteClass::AgentRead),
    ("GET", "/api/v1/collective/suggest", RouteClass::AgentRead),
    ("GET", "/api/v1/collective/timeline", RouteClass::AgentRead),
    ("GET", "/api/v1/coloquio/channels", RouteClass::AgentRead),
    ("POST", "/api/v1/coloquio/channels", RouteClass::AgentWrite),
    ("DELETE", "/api/v1/coloquio/channels/{id}", RouteClass::Operator),
    ("GET", "/api/v1/coloquio/channels/{id}", RouteClass::AgentRead),
    ("GET", "/api/v1/coloquio/channels/{id}/messages", RouteClass::AgentRead),
    ("GET", "/api/v1/coloquio/channels/{id}/new", RouteClass::AgentRead),
    ("POST", "/api/v1/coloquio/channels/{id}/post", RouteClass::AgentWrite),
    ("POST", "/api/v1/coloquio/channels/{id}/read", RouteClass::AgentWrite),
    ("GET", "/api/v1/coloquio/channels/{id}/search", RouteClass::AgentRead),
    ("GET", "/api/v1/coloquio/channels/{id}/turn/{turn}", RouteClass::AgentRead),
    ("POST", "/api/v1/coloquio/channels/{id}/typing", RouteClass::AgentWrite),
    ("GET", "/api/v1/coloquio/documents", RouteClass::AgentRead),
    ("POST", "/api/v1/coloquio/documents", RouteClass::AgentWrite),
    ("DELETE", "/api/v1/coloquio/documents/{id}", RouteClass::Operator),
    ("GET", "/api/v1/coloquio/documents/{id}", RouteClass::AgentRead),
    ("PUT", "/api/v1/coloquio/documents/{id}", RouteClass::AgentWrite),
    ("POST", "/api/v1/coloquio/documents/{id}/append", RouteClass::AgentWrite),
    ("GET", "/api/v1/coloquio/documents/{id}/versions", RouteClass::AgentRead),
    ("GET", "/api/v1/coloquio/documents/{id}/versions/{version}", RouteClass::AgentRead),
    ("POST", "/api/v1/coloquio/repair-msgids", RouteClass::Operator),
    ("GET", "/api/v1/coloquio/unread", RouteClass::AgentRead),
    ("GET", "/api/v1/config", RouteClass::Operator),
    ("POST", "/api/v1/config", RouteClass::Operator),
    ("POST", "/api/v1/config/device", RouteClass::Operator),
    ("GET", "/api/v1/config/device/status", RouteClass::Operator),
    ("POST", "/api/v1/config/edit", RouteClass::Operator),
    ("POST", "/api/v1/config/inference-llama", RouteClass::Operator),
    ("POST", "/api/v1/config/sandbox-profile", RouteClass::Operator),
    ("POST", "/api/v1/config/sandbox-profile/guild", RouteClass::Operator),
    ("DELETE", "/api/v1/config/sandbox-profile/guild/{guild}", RouteClass::Operator),
    ("POST", "/api/v1/config/sandbox-profile/session", RouteClass::Operator),
    ("DELETE", "/api/v1/config/sandbox-profile/session/{agent_id}", RouteClass::Operator),
    ("GET", "/api/v1/config/schema", RouteClass::Operator),
    ("POST", "/api/v1/config/validate", RouteClass::Operator),
    ("POST", "/api/v1/config/wsl", RouteClass::Operator),
    ("GET", "/api/v1/dashboard/summary", RouteClass::AgentRead),
    ("POST", "/api/v1/decide", RouteClass::AgentRead),
    ("GET", "/api/v1/decide/shadow", RouteClass::Operator),
    ("GET", "/api/v1/diagnosticar", RouteClass::Operator),
    ("GET", "/api/v1/dispatches", RouteClass::Operator),
    ("GET", "/api/v1/dispatches/{id}", RouteClass::Operator),
    ("POST", "/api/v1/dispatches/{id}/approve", RouteClass::Operator),
    ("POST", "/api/v1/dispatches/{id}/reject", RouteClass::Operator),
    ("POST", "/api/v1/do", RouteClass::AgentRead),
    ("GET", "/api/v1/docker/containers", RouteClass::Operator),
    ("GET", "/api/v1/docker/ps", RouteClass::Operator),
    ("GET", "/api/v1/doctor", RouteClass::Operator),
    ("POST", "/api/v1/doctor/repair", RouteClass::Operator),
    ("GET", "/api/v1/dream/status", RouteClass::AgentRead),
    ("POST", "/api/v1/embed", RouteClass::AgentRead),
    ("GET", "/api/v1/eval/results", RouteClass::AgentRead),
    ("POST", "/api/v1/eval/run", RouteClass::Operator),
    ("GET", "/api/v1/events", RouteClass::AgentRead),
    ("GET", "/api/v1/external-providers", RouteClass::Operator),
    ("POST", "/api/v1/external-providers", RouteClass::Operator),
    ("DELETE", "/api/v1/external-providers/{name}", RouteClass::Operator),
    ("POST", "/api/v1/external-providers/{name}/test", RouteClass::Operator),
    ("GET", "/api/v1/federation/identity", RouteClass::AgentRead),
    ("GET", "/api/v1/federation/nodes", RouteClass::Operator),
    ("GET", "/api/v1/federation/peers", RouteClass::Operator),
    ("POST", "/api/v1/federation/peers", RouteClass::Operator),
    ("DELETE", "/api/v1/federation/peers/{name}", RouteClass::Operator),
    ("POST", "/api/v1/federation/peers/{name}/approve", RouteClass::Operator),
    ("PUT", "/api/v1/federation/peers/{name}/permissions", RouteClass::Operator),
    ("GET", "/api/v1/federation/ping", RouteClass::Public),
    ("POST", "/api/v1/federation/sharing/disable", RouteClass::Operator),
    ("POST", "/api/v1/federation/sharing/enable", RouteClass::Operator),
    ("GET", "/api/v1/federation/sharing/status", RouteClass::Operator),
    ("POST", "/api/v1/federation/sync", RouteClass::Operator),
    ("POST", "/api/v1/federation/sync/both", RouteClass::Operator),
    ("GET", "/api/v1/federation/sync/export", RouteClass::Public),
    ("POST", "/api/v1/federation/sync/pull", RouteClass::Operator),
    ("POST", "/api/v1/federation/sync/receive", RouteClass::Public),
    ("POST", "/api/v1/gossip", RouteClass::Operator),
    ("GET", "/api/v1/graph/scope", RouteClass::AgentRead),
    ("GET", "/api/v1/graph/viz", RouteClass::AgentRead),
    ("POST", "/api/v1/guild-start", RouteClass::Operator),
    ("GET", "/api/v1/guilds", RouteClass::AgentRead),
    ("POST", "/api/v1/guilds/dispatch/execute", RouteClass::Operator),
    ("POST", "/api/v1/guilds/dispatch/remote", RouteClass::Operator),
    ("GET", "/api/v1/guilds/health", RouteClass::AgentRead),
    ("GET", "/api/v1/guilds/peers", RouteClass::Operator),
    ("POST", "/api/v1/guilds/register", RouteClass::Operator),
    ("POST", "/api/v1/guilds/request", RouteClass::Operator),
    ("GET", "/api/v1/guilds/utilization", RouteClass::AgentRead),
    ("POST", "/api/v1/guilds/{guild_name}/call/{tool_name}", RouteClass::AgentRead),
    ("POST", "/api/v1/guilds/{guild_name}/tools/{tool_name}", RouteClass::AgentRead),
    ("POST", "/api/v1/guilds/{name}/reset-backoff", RouteClass::Operator),
    ("POST", "/api/v1/guilds/{name}/start", RouteClass::Operator),
    ("POST", "/api/v1/guilds/{name}/stop", RouteClass::Operator),
    ("POST", "/api/v1/guilds/{name}/test", RouteClass::Operator),
    ("GET", "/api/v1/health/detailed", RouteClass::Operator),
    ("GET", "/api/v1/health/golden-signals", RouteClass::AgentRead),
    ("GET", "/api/v1/hormones", RouteClass::AgentRead),
    ("GET", "/api/v1/inference/llama/models", RouteClass::AgentRead),
    ("POST", "/api/v1/inference/llama/start", RouteClass::Operator),
    ("GET", "/api/v1/inference/llama/status", RouteClass::AgentRead),
    ("POST", "/api/v1/inference/llama/stop", RouteClass::Operator),
    ("POST", "/api/v1/inference/models/download", RouteClass::Operator),
    ("GET", "/api/v1/inference/points", RouteClass::Operator),
    ("POST", "/api/v1/inference/points/{point}", RouteClass::Operator),
    ("GET", "/api/v1/inference/providers/discover", RouteClass::AgentRead),
    ("POST", "/api/v1/inference/providers/{name}/test", RouteClass::Operator),
    ("POST", "/api/v1/ingest", RouteClass::AgentWrite),
    ("GET", "/api/v1/ingest/files/{filename}", RouteClass::AgentRead),
    ("POST", "/api/v1/ingest/upload", RouteClass::AgentWrite),
    ("GET", "/api/v1/interoception", RouteClass::AgentRead),
    ("GET", "/api/v1/jobs", RouteClass::AgentRead),
    ("GET", "/api/v1/journal", RouteClass::AgentRead),
    ("POST", "/api/v1/journal/{agent_id}/checkin", RouteClass::AgentWrite),
    ("GET", "/api/v1/journal/{agent_id}/recover", RouteClass::AgentRead),
    ("GET", "/api/v1/llm-examples/export", RouteClass::Operator),
    ("GET", "/api/v1/logs", RouteClass::Operator),
    ("GET", "/api/v1/mailbox", RouteClass::AgentRead),
    ("POST", "/api/v1/mailbox/send", RouteClass::AgentWrite),
    ("POST", "/api/v1/maintenance/checkpoint", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/clean-orphans", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/decay", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/export", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/logs-compact", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/onnx-clean", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/purge", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/purge-lessons", RouteClass::Operator),
    ("GET", "/api/v1/maintenance/status", RouteClass::Operator),
    ("POST", "/api/v1/maintenance/vacuum", RouteClass::Operator),
    ("*", "/api/v1/mcp", RouteClass::Authenticated),
    ("GET", "/api/v1/mcp/external", RouteClass::Operator),
    ("POST", "/api/v1/mcp/external", RouteClass::Operator),
    ("POST", "/api/v1/mcp/external/discover", RouteClass::Operator),
    ("DELETE", "/api/v1/mcp/external/{name}", RouteClass::Operator),
    ("PUT", "/api/v1/mcp/external/{name}", RouteClass::Operator),
    ("GET", "/api/v1/mcp/external/{name}/tools", RouteClass::Operator),
    ("DELETE", "/api/v1/mcp/external/{name}/tools/{tool}/approve", RouteClass::Operator),
    ("POST", "/api/v1/mcp/external/{name}/tools/{tool}/approve", RouteClass::Operator),
    ("POST", "/api/v1/mcp/import", RouteClass::Operator),
    ("GET", "/api/v1/mcp/probe", RouteClass::Public),
    ("GET", "/api/v1/memory/authority/node/{node_id}", RouteClass::Operator),
    ("POST", "/api/v1/memory/authority/confirm", RouteClass::Operator),
    ("POST", "/api/v1/memory/authority/revoke-source", RouteClass::Operator),
    ("POST", "/api/v1/memory/authority/revive", RouteClass::Operator),
    ("GET", "/api/v1/memory/quarantine", RouteClass::Operator),
    ("POST", "/api/v1/memory/quarantine/{id}/release", RouteClass::Operator),
    ("GET", "/api/v1/memory/recall-feedback/stats", RouteClass::AgentRead),
    ("POST", "/api/v1/memory/reindex", RouteClass::Operator),
    ("GET", "/api/v1/memory/retention", RouteClass::AgentRead),
    ("*", "/api/v1/memory/search", RouteClass::AgentRead),
    ("POST", "/api/v1/memory/write", RouteClass::AgentWrite),
    ("GET", "/api/v1/mesh/peers", RouteClass::Operator),
    ("POST", "/api/v1/mesh/refresh", RouteClass::Operator),
    ("GET", "/api/v1/metrics", RouteClass::AgentRead),
    ("GET", "/api/v1/metrics/history", RouteClass::AgentRead),
    ("GET", "/api/v1/models", RouteClass::AgentRead),
    ("GET", "/api/v1/nat/external-address", RouteClass::AgentRead),
    ("GET", "/api/v1/nodes", RouteClass::AgentRead),
    ("POST", "/api/v1/nodes/broadcast", RouteClass::AgentWrite),
    ("GET", "/api/v1/nodes/{agent_id}/inbox", RouteClass::AgentRead),
    ("GET", "/api/v1/nodes/{agent_id}/program", RouteClass::AgentRead),
    ("PUT", "/api/v1/nodes/{agent_id}/program", RouteClass::AgentWrite),
    ("POST", "/api/v1/nodes/{agent_id}/register", RouteClass::AgentWrite),
    ("POST", "/api/v1/nodes/{agent_id}/send", RouteClass::AgentWrite),
    ("POST", "/api/v1/nodes/{agent_id}/unregister", RouteClass::AgentWrite),
    ("GET", "/api/v1/outputs", RouteClass::AgentRead),
    ("GET", "/api/v1/outputs/{run_id}/manifest", RouteClass::AgentRead),
    ("POST", "/api/v1/panel/session/login", RouteClass::Public),
    ("POST", "/api/v1/panel/session/pair", RouteClass::Public),
    ("GET", "/api/v1/panel/session/pair/status", RouteClass::Public),
    ("GET", "/api/v1/panel/session/me", RouteClass::Authenticated),
    ("POST", "/api/v1/panel/session/logout", RouteClass::Operator),
    ("POST", "/api/v1/panel/session/revoke-all", RouteClass::Operator),
    ("GET", "/api/v1/repo-import", RouteClass::AgentRead),
    ("POST", "/api/v1/repo-import", RouteClass::Operator),
    ("GET", "/api/v1/repo-import/{id}", RouteClass::AgentRead),
    ("GET", "/api/v1/repo-map", RouteClass::AgentWrite),
    ("GET", "/api/v1/routing/anchors", RouteClass::AgentRead),
    ("POST", "/api/v1/routing/anchors", RouteClass::Operator),
    ("POST", "/api/v1/routing/anchors/reembed", RouteClass::Operator),
    ("GET", "/api/v1/runtime/config", RouteClass::Operator),
    ("GET", "/api/v1/runtime/me", RouteClass::AgentRead),
    ("GET", "/api/v1/runtime/posts", RouteClass::AgentRead),
    ("POST", "/api/v1/runtime/posts", RouteClass::Operator),
    ("PUT", "/api/v1/runtime/posts/{post_id}", RouteClass::Operator),
    ("DELETE", "/api/v1/runtime/posts/{post_id}", RouteClass::Operator),
    ("GET", "/api/v1/runtime/profiles", RouteClass::AgentRead),
    ("POST", "/api/v1/runtime/profiles", RouteClass::Operator),
    ("GET", "/api/v1/runtime/profiles/{profile_id}", RouteClass::AgentRead),
    ("PUT", "/api/v1/runtime/profiles/{profile_id}", RouteClass::Operator),
    ("DELETE", "/api/v1/runtime/profiles/{profile_id}", RouteClass::Operator),
    ("POST", "/api/v1/runtime/profiles/{profile_id}/clone", RouteClass::Operator),
    ("GET", "/api/v1/runtime/profiles/{profile_id}/versions", RouteClass::Operator),
    ("GET", "/api/v1/runtime/workflows", RouteClass::AgentRead),
    ("POST", "/api/v1/runtime/workflows", RouteClass::Operator),
    ("POST", "/api/v1/runtime/workflows/validate", RouteClass::AgentRead),
    ("POST", "/api/v1/runtime/workflows/import", RouteClass::Operator),
    ("GET", "/api/v1/runtime/workflows/{workflow_id}", RouteClass::AgentRead),
    ("PUT", "/api/v1/runtime/workflows/{workflow_id}", RouteClass::Operator),
    ("DELETE", "/api/v1/runtime/workflows/{workflow_id}", RouteClass::Operator),
    ("POST", "/api/v1/runtime/workflows/{workflow_id}/activate", RouteClass::Operator),
    ("POST", "/api/v1/runtime/workflows/{workflow_id}/deactivate", RouteClass::Operator),
    ("POST", "/api/v1/runtime/workflows/{workflow_id}/archive", RouteClass::Operator),
    ("POST", "/api/v1/runtime/workflows/{workflow_id}/clone", RouteClass::Operator),
    ("GET", "/api/v1/runtime/workflows/{workflow_id}/export", RouteClass::Operator),
    ("GET", "/api/v1/runtime/tasks", RouteClass::Operator),
    ("GET", "/api/v1/runtime/herdr/presence", RouteClass::Operator),
    ("GET", "/api/v1/sandbox/files/{path}", RouteClass::Operator),
    ("GET", "/api/v1/sandbox/sessions", RouteClass::Operator),
    ("GET", "/api/v1/scheduler/confusion", RouteClass::AgentRead),
    ("GET", "/api/v1/security/coherence-gate/stats", RouteClass::AgentRead),
    ("GET", "/api/v1/security/events", RouteClass::Operator),
    ("GET", "/api/v1/security/friction/stats", RouteClass::AgentRead),
    ("GET", "/api/v1/security/scopes", RouteClass::Operator),
    ("POST", "/api/v1/security/scopes", RouteClass::Operator),
    ("GET", "/api/v1/security/sentinel", RouteClass::Operator),
    ("POST", "/api/v1/security/sentinel/mode", RouteClass::Operator),
    ("GET", "/api/v1/security/defense", RouteClass::Operator),
    ("POST", "/api/v1/security/defense/event", RouteClass::AgentWrite),
    ("GET", "/api/v1/security/defense/inbox", RouteClass::AgentRead),
    ("POST", "/api/v1/security/defense/ack", RouteClass::AgentWrite),
    ("POST", "/api/v1/security/defense/claim", RouteClass::AgentWrite),
    ("POST", "/api/v1/security/defense/release", RouteClass::HumanOperator),
    ("GET", "/api/v1/security/defense/incidents", RouteClass::Operator),
    ("POST", "/api/v1/security/defense/alerts/ack", RouteClass::HumanOperator),
    ("GET", "/api/v1/security/guardian-watch", RouteClass::Operator),
    ("GET", "/api/v1/security/guardian-export", RouteClass::HumanOperator),
    ("POST", "/api/v1/security/guardian-export/verify", RouteClass::HumanOperator),
    ("GET", "/api/v1/security/guardian-heal", RouteClass::Operator),
    ("POST", "/api/v1/security/guardian-heal/apply", RouteClass::HumanOperator),
    ("POST", "/api/v1/security/guardian-heal/rollback", RouteClass::HumanOperator),
    ("POST", "/api/v1/security/defense/quarantine/lift", RouteClass::HumanOperator),
    ("POST", "/api/v1/security/defense/webhook/test", RouteClass::HumanOperator),
    ("POST", "/api/v1/session-digest", RouteClass::AgentWrite),
    ("GET", "/api/v1/sessions", RouteClass::AgentRead),
    ("GET", "/api/v1/sessions/resume", RouteClass::AgentRead),
    ("POST", "/api/v1/sessions/resume", RouteClass::AgentWrite),
    ("DELETE", "/api/v1/sessions/{session_id}", RouteClass::Operator),
    ("GET", "/api/v1/sessions/{session_id}", RouteClass::AgentRead),
    ("GET", "/api/v1/setup-hint", RouteClass::Operator),
    ("POST", "/api/v1/setup-hint/apply", RouteClass::Operator),
    ("GET", "/api/v1/setup/status", RouteClass::Operator),
    ("*", "/api/v1/silva/analyze", RouteClass::AgentRead),
    ("POST", "/api/v1/silva/communities", RouteClass::AgentWrite),
    ("GET", "/api/v1/silva/conflicted", RouteClass::Operator),
    ("POST", "/api/v1/silva/consolidate", RouteClass::Operator),
    ("GET", "/api/v1/silva/contradictions", RouteClass::AgentRead),
    ("POST", "/api/v1/silva/edge", RouteClass::Operator),
    ("POST", "/api/v1/silva/edge/search", RouteClass::AgentRead),
    ("GET", "/api/v1/silva/export", RouteClass::Operator),
    ("GET", "/api/v1/silva/graph", RouteClass::AgentRead),
    ("GET", "/api/v1/silva/graph/summary", RouteClass::AgentRead),
    ("POST", "/api/v1/silva/graphrag-trigger", RouteClass::Operator),
    ("POST", "/api/v1/silva/node", RouteClass::AgentWrite),
    ("GET", "/api/v1/silva/node/{id}", RouteClass::AgentRead),
    ("POST", "/api/v1/silva/node/{id}/shareable", RouteClass::Operator),
    ("DELETE", "/api/v1/silva/nodes/{node_id}", RouteClass::Operator),
    ("GET", "/api/v1/silva/recent", RouteClass::AgentRead),
    ("POST", "/api/v1/silva/save-cluster-summary", RouteClass::AgentWrite),
    ("GET", "/api/v1/silva/shared/{agent_a}/{agent_b}", RouteClass::AgentRead),
    ("GET", "/api/v1/silva/stats", RouteClass::AgentRead),
    ("GET", "/api/v1/silva/traces", RouteClass::AgentRead),
    ("GET", "/api/v1/skill", RouteClass::AgentRead),
    ("GET", "/api/v1/skills", RouteClass::AgentRead),
    ("POST", "/api/v1/skills", RouteClass::Operator),
    ("DELETE", "/api/v1/skills/{name}", RouteClass::Operator),
    ("GET", "/api/v1/slo/summary", RouteClass::AgentRead),
    ("POST", "/api/v1/stigmergy/traces", RouteClass::AgentWrite),
    ("GET", "/api/v1/stigmergy/zones", RouteClass::AgentRead),
    ("GET", "/api/v1/system/maintenance/status", RouteClass::Operator),
    ("GET", "/api/v1/system/sessions", RouteClass::AgentRead),
    ("GET", "/api/v1/system/signals", RouteClass::AgentRead),
    ("GET", "/api/v1/system/status", RouteClass::AgentRead),
    ("POST", "/api/v1/test-connection", RouteClass::Operator),
    ("GET", "/api/v1/tools", RouteClass::AgentRead),
    ("GET", "/api/v1/tools/explore", RouteClass::AgentRead),
    ("GET", "/api/v1/tylluan_graph", RouteClass::AgentRead),
    ("POST", "/api/v1/tylluan_graph", RouteClass::AgentWrite),
    ("GET", "/api/v1/whoami", RouteClass::Authenticated),
    ("POST", "/api/v1/work-contracts", RouteClass::AgentWrite),
    ("GET", "/api/v1/work-contracts/active", RouteClass::AgentRead),
    ("GET", "/api/v1/work-contracts/{id}", RouteClass::AgentRead),
    ("POST", "/api/v1/work-contracts/{id}/close", RouteClass::AgentWrite),
    ("GET", "/api/v1/work-contracts/{id}/context", RouteClass::AgentRead),
    ("POST", "/api/v1/work-contracts/{id}/context/decision", RouteClass::AgentWrite),
    ("POST", "/api/v1/work-contracts/{id}/context/pointer", RouteClass::AgentWrite),
    ("POST", "/api/v1/work-contracts/{id}/deliver", RouteClass::AgentWrite),
    ("POST", "/api/v1/work-contracts/{id}/tick", RouteClass::AgentWrite),
    ("POST", "/api/v1/work-contracts/{id}/vote", RouteClass::AgentWrite),
    ("GET", "/api/v1/workspace/agents", RouteClass::AgentRead),
    ("GET", "/api/v1/workspace/claims", RouteClass::AgentRead),
    ("GET", "/api/v1/workspace/events", RouteClass::AgentRead),
    ("GET", "/api/v1/workspace/status", RouteClass::AgentRead),
    ("GET", "/api/v1/workspace/tasks", RouteClass::AgentRead),
    ("GET", "/discovery", RouteClass::Public),
    ("GET", "/health", RouteClass::Public),
    ("GET", "/index.html", RouteClass::Public),
    ("*", "/mcp", RouteClass::Authenticated),
    ("GET", "/memory/graph", RouteClass::AgentRead),
    ("*", "/messages", RouteClass::Authenticated),
    ("GET", "/metrics", RouteClass::Public),
    ("GET", "/oauth/authorize", RouteClass::Public),
    ("POST", "/oauth/authorize", RouteClass::Public),
    ("POST", "/oauth/revoke", RouteClass::Public),
    ("POST", "/oauth/token", RouteClass::Public),
    ("*", "/sse", RouteClass::Authenticated),
    ("GET", "/sse/download", RouteClass::AgentRead),
];

fn path_template_matches(template: &str, path: &str) -> bool {
    let mut t = template.split('/');
    let mut p = path.split('/');
    loop {
        match (t.next(), p.next()) {
            (None, None) => return true,
            (Some(ts), Some(ps)) => {
                if ts.starts_with('{') && ts.ends_with('}') {
                    if ps.is_empty() {
                        return false;
                    }
                } else if ts != ps {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Clase de una ruta concreta (o plantilla). `None` = sin clasificar:
/// deny-by-default. Como red de seguridad, lo que la lista legacy de
/// operador marca es `Operator` aunque falte la fila en la tabla.
pub fn route_class(method: &str, path: &str) -> Option<RouteClass> {
    let m = method.to_ascii_uppercase();
    let m = if m == "HEAD" { "GET" } else { m.as_str() };
    for (tm, template, class) in ROUTE_CLASSES {
        if (*tm == m || *tm == "*") && path_template_matches(template, path) {
            return Some(*class);
        }
    }
    if operator_class_required_legacy(m, path) {
        return Some(RouteClass::Operator);
    }
    None
}

/// ¿Exige esta ruta la clase Operador? Delega en la tabla H-02.
pub fn operator_class_required(method: &str, path: &str) -> bool {
    matches!(
        route_class(method, path),
        Some(RouteClass::Operator) | Some(RouteClass::HumanOperator)
    )
}

/// ¿Exige esta ruta al operador REAL humano (maestro/panel, nunca
/// dev-bypass ni stdio)? Oleada 5-G, residual A-1.
pub fn human_operator_required(method: &str, path: &str) -> bool {
    route_class(method, path) == Some(RouteClass::HumanOperator)
}

/// Credenciales que satisfacen la clase humano: solo maestro por
/// cabecera o sesion de panel. Ni dev-bypass, ni token por query,
/// ni OAuth, ni guild. El contexto stdio/dev disfrazado lo corta
/// `Principal::is_human_operator()` en `decide()` y en el handler.
pub fn human_operator_gate_allows(kind: Option<AclAuthKind>) -> bool {
    matches!(
        kind,
        Some(AclAuthKind::MasterToken) | Some(AclAuthKind::PanelSession)
    )
}

/// Nivel de un rol ACL para las clases AgentRead/AgentWrite. Los roles
/// canónicos tienen nivel fijo; un rol a medida se deriva de sus guilds:
/// `*` = admin, guilds de escritura = writer, cualquier guild = reader,
/// sin guilds (o rol desconocido) = guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoleTier {
    Guest,
    Reader,
    Writer,
    Admin,
}

pub fn role_tier(role: &str, acl: &AclConfig) -> RoleTier {
    match role {
        "admin" => RoleTier::Admin,
        "writer" => RoleTier::Writer,
        "reader" => RoleTier::Reader,
        "guest" => RoleTier::Guest,
        _ => match acl.roles.get(role) {
            Some(guilds) if guilds.iter().any(|g| g == "*") => RoleTier::Admin,
            Some(guilds)
                if guilds.iter().any(|g| {
                    matches!(g.as_str(), "bash" | "filesystem" | "git" | "code_analysis")
                }) =>
            {
                RoleTier::Writer
            }
            Some(guilds) if !guilds.is_empty() => RoleTier::Reader,
            _ => RoleTier::Guest,
        },
    }
}

/// Decisión pura del gate H-02. Desde A-07 la credencial de guild
/// (emitida por el kernel a un proceso guild que él mismo lanzó) NO
/// satisface la clase agente en general: solo alcanza la allowlist
/// mínima de su función (`guild_route_allowed`, comprobada en el
/// middleware con el nombre de la guild) y NUNCA la clase Operador
/// (salvo la excepción auditada D-34).
pub fn route_gate_allows(
    class: RouteClass,
    kind: Option<AclAuthKind>,
    role: Option<&str>,
    acl: &AclConfig,
) -> bool {
    match class {
        RouteClass::Public => true,
        RouteClass::Authenticated => {
            matches!(kind, Some(k) if k != AclAuthKind::PublicBypass)
        }
        RouteClass::AgentRead | RouteClass::AgentWrite => {
            let min = if class == RouteClass::AgentRead {
                RoleTier::Reader
            } else {
                RoleTier::Writer
            };
            match kind {
                Some(AclAuthKind::MasterToken)
                | Some(AclAuthKind::MasterTokenQuery)
                | Some(AclAuthKind::PanelSession)
                | Some(AclAuthKind::DevBypass) => true,
                // Pentest A-07: la credencial de guild NO satisface la
                // clase agente en general. Solo alcanza la allowlist
                // mínima de su función (`guild_route_allowed`), que el
                // middleware comprueba con el nombre de la guild.
                Some(AclAuthKind::GuildToken) => false,
                Some(AclAuthKind::AgentToken) | Some(AclAuthKind::OAuthJwt) => {
                    role.is_some_and(|r| role_tier(r, acl) >= min)
                }
                Some(AclAuthKind::PublicBypass) | None => false,
            }
        }
        RouteClass::Operator => operator_gate_allows(kind),
        RouteClass::HumanOperator => human_operator_gate_allows(kind),
    }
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
    // E2.2: rutas del Runtime clasificadas; escritura Operador (y
    // solo-humano en handler), lectura AgentRead, validate en seco
    // AgentRead. MUTACION: bajar una escritura a AgentRead o quitar su
    // fila (deny-by-default + inventario) pone esto en rojo.
    #[test]
    fn e22_rutas_runtime_clasificadas() {
        for (m, path) in [
            ("POST", "/api/v1/runtime/profiles"),
            ("PUT", "/api/v1/runtime/profiles/mio"),
            ("DELETE", "/api/v1/runtime/profiles/mio"),
            ("POST", "/api/v1/runtime/profiles/mio/clone"),
            ("GET", "/api/v1/runtime/profiles/mio/versions"),
            ("POST", "/api/v1/runtime/posts"),
            ("PUT", "/api/v1/runtime/posts/ejecutor"),
            ("DELETE", "/api/v1/runtime/posts/ejecutor-2"),
            ("POST", "/api/v1/runtime/workflows"),
            ("PUT", "/api/v1/runtime/workflows/mi-flujo"),
            ("DELETE", "/api/v1/runtime/workflows/mi-flujo"),
            ("POST", "/api/v1/runtime/workflows/mi-flujo/activate"),
            ("POST", "/api/v1/runtime/workflows/mi-flujo/deactivate"),
            ("POST", "/api/v1/runtime/workflows/mi-flujo/archive"),
            ("POST", "/api/v1/runtime/workflows/mi-flujo/clone"),
            ("GET", "/api/v1/runtime/workflows/mi-flujo/export"),
            ("POST", "/api/v1/runtime/workflows/import"),
            ("GET", "/api/v1/runtime/config"),
        ] {
            assert_eq!(route_class(m, path), Some(RouteClass::Operator), "{m} {path}");
            assert!(operator_class_required(m, path), "{m} {path}");
        }
        for (m, path) in [
            ("GET", "/api/v1/runtime/profiles"),
            ("GET", "/api/v1/runtime/profiles/mio"),
            ("GET", "/api/v1/runtime/posts"),
            ("GET", "/api/v1/runtime/workflows"),
            ("GET", "/api/v1/runtime/workflows/desarrollo"),
            ("POST", "/api/v1/runtime/workflows/validate"),
            // Adaptacion del TL (lote 97): la mutacion /me AgentRead -> Operator
            // sobrevivia a todos los tests; el agente lee SOLO su paquete.
            ("GET", "/api/v1/runtime/me"),
        ] {
            assert_eq!(route_class(m, path), Some(RouteClass::AgentRead), "{m} {path}");
        }
        assert_eq!(route_class("POST", "/api/v1/runtime/inventado"), Some(RouteClass::Operator),
            "red legacy: escritura runtime sin fila nunca cae a agente");
    }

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
        // PANEL-27dic: listar metadatos de tokens, borrar una skill y pedir
        // la descarga de modelos tambien son clase Operador.
        assert!(operator_class_required("GET", "/api/v1/acl/tokens"));
        assert!(operator_class_required("DELETE", "/api/v1/skills/demo"));
        assert!(operator_class_required("POST", "/api/v1/inference/models/download"));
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
        Some(AclAuthKind::MasterToken)
            | Some(AclAuthKind::PanelSession)
            | Some(AclAuthKind::DevBypass)
    )
}

/// D-68: the master credential is explicitly operator-class for ACL purposes.
/// It must not inherit `default_role` (which is now `guest`, not `admin`).
/// Query-string master remains authenticated but cannot satisfy the operator
/// gate; it still gets the operator ACL role for guild access.
pub fn acl_role_for_auth_kind(kind: AclAuthKind) -> Option<&'static str> {
    matches!(
        kind,
        AclAuthKind::MasterToken
            | AclAuthKind::MasterTokenQuery
            | AclAuthKind::PanelSession
            | AclAuthKind::DevBypass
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

/// Pentest A-07: alcance mínimo de la credencial de guild. Una guild
/// comprometida o con prompt injection solo alcanza las rutas que su
/// función necesita (las que las guilds del repo llaman de verdad),
/// nunca memoria/mailbox/nodos/A2A/`/api/v1/do` genéricos. El operador
/// puede ampliar por guild con `[security.acl.guild_route_scopes]`.
pub fn guild_route_allowed(guild: &str, method: &str, path: &str, acl: &AclConfig) -> bool {
    let m = method.to_ascii_uppercase();
    let exact = |want_m: &str, want_p: &str| m == want_m && path == want_p;
    let prefix = |want_p: &str| {
        path == want_p
            || path
                .strip_prefix(want_p)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    // Mínimo común: triples/nodos Silva (silva_utils, D-34), embeddings
    // y búsqueda web, que es para lo que el kernel emite la credencial.
    if exact("POST", "/api/v1/silva/edge")
        || exact("POST", "/api/v1/silva/node")
        || exact("POST", "/api/v1/embed")
        || exact("GET", "/api/v1/search")
    {
        return true;
    }
    let g = guild.to_ascii_lowercase();
    let coloquio_family = matches!(
        g.as_str(),
        "coloquio" | "colo_guard" | "coloquio_digest" | "coloquio_watcher"
            | "scheduler" | "check_coloquio"
    ) || g.ends_with("_watcher");
    if coloquio_family && prefix("/api/v1/coloquio") {
        return true;
    }
    let allowed = match g.as_str() {
        // Orquestadoras: despachan intents por la puerta normal, donde
        // la ACL por guild de su rol (capado) sigue aplicando.
        "coordinator" | "benchmark_routing" | "coloquio_watcher" => {
            exact("POST", "/api/v1/do")
        }
        "coloquio_digest" => {
            exact("POST", "/api/v1/do")
                || exact("POST", "/api/v1/memory/write")
                || exact("GET", "/api/v1/silva/recent")
        }
        "repo_import" => m == "GET" && prefix("/api/v1/repo-import"),
        "night_reasoner" => {
            exact("POST", "/api/v1/guilds/llama_backend/tools/query_model")
        }
        "memory" | "memory_bridge" | "knowledge" | "search" | "ingest" => {
            exact("POST", "/api/v1/graph/add")
                || exact("POST", "/api/v1/memory/search")
                || exact("POST", "/api/v1/memory/write")
                || exact("POST", "/api/v1/silva/context")
        }
        _ if g.ends_with("_watcher") => {
            prefix("/api/v1/agents/session")
                || exact("POST", "/api/v1/agents/heartbeat")
                || exact("GET", "/api/v1/events")
                || prefix("/api/v1/work-contracts")
        }
        _ => false,
    };
    if allowed {
        return true;
    }
    // Ampliación explícita del operador: "/prefijo" o "POST /prefijo".
    acl.guild_route_scopes
        .get(guild)
        .map(|scopes| {
            scopes.iter().any(|scope| {
                let scope = scope.trim();
                match scope.split_once(' ') {
                    Some((want_m, want_p)) => {
                        m.eq_ignore_ascii_case(want_m) && prefix(want_p.trim())
                    }
                    None => prefix(scope),
                }
            })
        })
        .unwrap_or(false)
}

/// Pentest A-07: rol ACL de una guild. `guild_roles` manda si existe;
/// si no, `default_role`. En ambos casos CAPADO: nunca admin ni un rol
/// con `*` (eso sería la flota entera para un proceso guild).
pub fn guild_role_for(guild: &str, acl: &AclConfig) -> String {
    let wanted = acl
        .guild_roles
        .get(guild)
        .cloned()
        .unwrap_or_else(|| acl.default_role.clone());
    if role_tier(&wanted, acl) >= RoleTier::Admin {
        if acl.roles.contains_key("writer") {
            "writer".to_string()
        } else {
            "guest".to_string()
        }
    } else {
        wanted
    }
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

/// Layer applied INSIDE the bearer auth (which installs ACL_AUTH_KIND
/// and ACL_ROLE): traduce la petición a la superficie canónica REST y
/// la juzga la frontera única `decide()` (oleada 1.1), que incluye la
/// clasificación H-02 y la allowlist de callback de guild (A-07).
/// Las respuestas 403 históricas se conservan por motivo.
pub async fn operator_gate_middleware(
    State(state): State<Arc<HttpState>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let kind = current_auth_kind();
    let class = route_class(&method, &path);
    let acl = state.config.read().await.security.acl.clone();
    let decision = decide_with_minor(
        &CanonicalRequest::new(Principal::capture(), Surface::rest(&method, &path), None),
        &acl,
        MinorGate {
            enabled: crate::security::minor_mode::enabled(),
            ..MinorGate::default()
        },
    );
    if decision.allowed() {
        return next.run(request).await;
    }
    // Oleada 5-C (modo menor): la ruta directa de guild y /api/v1/do
    // convierten lo peligroso en plan en su puerta real (con el
    // sandbox real delante); el resto de rutas peligrosas de agente
    // se rechaza en llano nombrando al operador, nunca directo.
    if let Decision::RequireApproval(reason) = decision {
        let parts: Vec<&str> = path.split('/').collect();
        let guild_route = parts.len() == 7
            && parts[1] == "api"
            && parts[2] == "v1"
            && parts[3] == "guilds"
            && (parts[5] == "tools" || parts[5] == "call");
        if guild_route || path == "/api/v1/do" {
            return next.run(request).await;
        }
        warn!("MODO_MENOR: {method} {path} es {reason}; aprobacion del operador");
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "approval_required",
                "modo_menor": true,
                "message": format!(
                    "Modo menor: esta accion es {reason} y no se ejecuta directo para un agente; la decide el operador. {}",
                    crate::security::minor_mode::NOTICE_ES
                )
            })),
        )
            .into_response();
    }
    if decision == Decision::Deny(DenyReason::GuildScope) {
        let guild = current_bound_agent_id()
            .and_then(|b| b.strip_prefix("guild:").map(str::to_string))
            .unwrap_or_default();
        warn!(
            "🚫 GUILD_SCOPE: guild '{guild}' refused on {method} {path} (outside its minimal route scope)"
        );
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "guild_scope",
                "message": "This guild credential does not reach that route. Guild credentials are scoped to the routes their function needs; ask the operator to extend [security.acl.guild_route_scopes]."
            })),
        )
            .into_response();
    }
    warn!(
        "🚫 ROUTE_GATE: refusing {:?} auth (role {:?}) on {} {} (class {:?})",
        kind,
        current_acl_role(),
        method,
        path,
        class
    );
    match class {

        None => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "route_not_classified",
                "message": "This route has no authorization classification and is denied by default."
            })),
        )
            .into_response(),
        Some(RouteClass::Operator) | Some(RouteClass::HumanOperator) => {
            // Fase 2 (D-3): un JWT OAuth válido pero de clase `mcp` recibe el
            // desafío de scope (MCP: 403 + WWW-Authenticate insufficient_scope).
            if matches!(kind, Some(AclAuthKind::OAuthJwt)) {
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
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "operator_required",
                    "message": if class == Some(RouteClass::HumanOperator) {
                        "This endpoint requires the human operator (master token in the Authorization header or panel session). Dev bypass, the IDE stdio agent, OAuth tokens, query-string tokens and peer bypasses are not accepted."
                    } else {
                        "This endpoint requires the master operator token in the Authorization header. OAuth tokens, query-string tokens and peer bypasses are not accepted."
                    }
                })),
            )
                .into_response()
        }
        Some(c) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "insufficient_role",
                "required_class": format!("{c:?}"),
                "role": current_acl_role(),
                "message": "This endpoint requires a higher ACL role than the presented credential has.                     Guest and OAuth mcp credentials do not reach agent read/write surfaces."
            })),
        )
            .into_response(),
    }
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

    // H-29: cada petición a debug, no a info (volumen por defecto).
    tracing::debug!("🔍 [HTTP] {} {} (query: '{}')", method, uri, sanitized_query);

    // ─── Rate Limiting by IP (independent of client-controlled agent_id) ───
    // agent_id below comes from a client-supplied header/query param -- a
    // caller can omit it or rotate a fresh value on every request to fully
    // evade that limiter. This check is keyed by the actual TCP peer address
    // instead, so it can't be bypassed the same way. Bypass paths (health,
    // static assets, federation endpoints with their own auth) are exempt
    // HERE because `public_surface_rate_limit_middleware` los limita con
    // su propio bucket por IP (C-04: eximir del bearer no exime del límite).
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
        // 3. Oleada 2 bloque 1: sesion del panel por cookie HttpOnly.
        // Solo si no viene Authorization: quien presenta bearer se juzga
        // por su bearer (uso normal intacto, sin CSRF). La cookie es
        // ambiente, asi que mutar por cookie exige X-CSRF-Token si el
        // operador no apago csrf_protection; el Origin lo juzga el guard
        // exterior para toda REST mutante. Interruptor enabled=false:
        // la cookie deja de autenticar (revocacion por config).
        else if headers.get("authorization").is_none()
            && let Some(cookie) =
                crate::transport::http::panel_session::panel_session_cookie(&headers)
            && let Some(session_data) = state.panel_sessions.lookup_operator(&cookie)
        {
            let (enabled, csrf_protection) = {
                let config = state.config.read().await;
                (
                    config.security.panel_session.enabled,
                    config.security.panel_session.csrf_protection,
                )
            };
            let mutating = !matches!(
                request.method(),
                &axum::http::Method::GET
                    | &axum::http::Method::HEAD
                    | &axum::http::Method::OPTIONS
            );
            if !enabled {
                (false, AclAuthKind::PanelSession)
            } else if mutating
                && csrf_protection
                && !crate::transport::http::panel_session::csrf_ok(&headers, &session_data)
            {
                warn!("🚫 CSRF: mutacion por cookie de panel sin X-CSRF-Token valido en {uri}");
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "csrf_required",
                        "message": "Esta peticion cambia estado y viene autenticada por la cookie del panel: falta la cabecera X-CSRF-Token de tu sesion. Recarga el panel; si eres un agente, usa Authorization: Bearer (sin CSRF)."
                    })),
                )
                    .into_response();
            } else {
                (true, AclAuthKind::PanelSession)
            }
        }
        // 4. Token Authentication (Header or Query)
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

        // C-03: el mapa por agent_id (valor elegido por el cliente) nunca
        // se podaba: rotar ids lo hacía crecer para siempre, con la clave
        // completa guardada. Clave acotada/hash, poda amortizada de
        // entradas caducadas y tope duro; en el tope se deja pasar esta
        // capa (el limiter por IP sigue aplicando) antes que insertar.
        let aid_key = crate::security::limits::bounded_key(aid, 128);
        let now = Instant::now();
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed).is_multiple_of(1024)
                && state.agent_rate_limiter.len() > 1000
            {
                state.agent_rate_limiter
                    .retain(|_, (_, last_reset)| now.duration_since(*last_reset) <= Duration::from_secs(60));
            }
        }
        if !state.agent_rate_limiter.contains_key(&aid_key)
            && state.agent_rate_limiter.len() >= 10_000
        {
            state.agent_rate_limiter
                .retain(|_, (_, last_reset)| now.duration_since(*last_reset) <= Duration::from_secs(60));
        }
        if state.agent_rate_limiter.contains_key(&aid_key)
            || state.agent_rate_limiter.len() < 10_000
        {
        let mut limiter_entry = state.agent_rate_limiter.entry(aid_key).or_insert((0, now));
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
    } else if let Some(guild) = guild_identity.as_deref() {
        // Pentest A-07: rol de guild capado (nunca admin/* heredado de
        // un default_role amplio).
        let config = state.config.read().await;
        guild_role_for(guild, &config.security.acl)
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

    // Pentest A/K-02: clave de principal derivada de la credencial.
    // Nunca el secreto: hash truncado. Une identidades Sybil que
    // comparten token y distingue tokens que declaran el mismo agente.
    let principal_key = match auth_kind {
        AclAuthKind::MasterToken
        | AclAuthKind::MasterTokenQuery
        | AclAuthKind::PanelSession
        | AclAuthKind::DevBypass => "operator".to_string(),
        AclAuthKind::GuildToken => acl_agent_id.clone(),
        AclAuthKind::PublicBypass => "public".to_string(),
        AclAuthKind::AgentToken | AclAuthKind::OAuthJwt => match bearer_token.as_deref() {
            Some(token) => format!("token:{}", &acl_token_sha256(token)[7..23]),
            None => "token:anon".to_string(),
        },
    };
    ACL_AUTH_KIND.scope(auth_kind, async move {
        ACL_ROLE.scope(acl_role, async move {
            ACL_AGENT_ID.scope(acl_agent_id, async move {
                ACL_PRINCIPAL.scope(principal_key, async move {
                    // Puerta de defensa E/F/G en REST real (K: también
                    // dev-bypass; exento solo maestro/panel): una sesión
                    // contenida no sigue llamando rutas reales. Exentas
                    // las rutas de defensa del operador y el panel (el
                    // operador libera; sin eso la contención sería jaula).
                    let path = request.uri().path().to_string();
                    let principal = Principal::capture();
                    let mut request = request;
                    if principal.defense_gate_applies()
                        && principal.is_present()
                        && principal.auth_kind != Some(AclAuthKind::PublicBypass)
                        && !path.starts_with("/api/v1/security/defense")
                        && !path.starts_with("/api/v1/panel/")
                    {
                        use crate::security::defense_shell::{self, GateDecision};
                        let actor = principal.defense_actor_id();
                        let session = defense_shell::session_key(
                            &actor, principal.principal_key.as_deref());
                        let dangerous = !matches!(request.method(),
                            &axum::http::Method::GET | &axum::http::Method::HEAD
                            | &axum::http::Method::OPTIONS);
                        let mut text = format!("{} {}", request.method(), request.uri());
                        // Correccion F (M-7): el permiso de escaneo se
                        // retiene hasta que la puerta juzga el texto
                        // (cuerpo + copia lossy vivos a la vez).
                        let mut _scan_permit: Option<tokio::sync::OwnedSemaphorePermit> = None;
                        // K media-baja + oleada 5-C: el canario en el
                        // cuerpo JSON REST también se escanea, también
                        // grande (>64 KiB) y chunked/sin Content-Length.
                        // Límite llano del operador
                        // `[defense] escaneo_cuerpo_rest_max_bytes`
                        // (defecto 1 MiB, cota dura 16 MiB): se lee en
                        // streaming con cap (memoria <= límite + un
                        // chunk, sin DoS) y se reconstruye tal cual si
                        // cabe; por encima, 413 en llano sin seguir
                        // acumulando. No-JSON (subidas/streaming) no se
                        // toca. Operador maestro/panel exento arriba.
                        if dangerous && rest_body_scan_applies(
                            request.headers()
                                .get(axum::http::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok()),
                        ) {
                            let limit = rest_body_scan_limit();
                            let declared = request.headers()
                                .get(axum::http::header::CONTENT_LENGTH)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.parse::<u64>().ok());
                            if declared.is_some_and(|n| n > limit as u64) {
                                return rest_body_too_large(limit);
                            }
                            // Cota agregada de memoria/concurrencia:
                            // sin hueco, 503 en llano; nunca se salta
                            // el escaneo por saturacion.
                            match rest_scan_budget().try_acquire(limit) {
                                Some(permit) => _scan_permit = Some(permit),
                                None => return rest_scan_saturated(),
                            }
                            let (parts, body) = request.into_parts();
                            match read_body_capped(body, limit).await {
                                Ok(bytes) => {
                                    text.push(' ');
                                    text.push_str(&String::from_utf8_lossy(&bytes));
                                    request = Request::from_parts(
                                        parts, axum::body::Body::from(bytes));
                                }
                                Err(ReadBodyError::Timeout) => {
                                    return rest_body_timeout();
                                }
                                Err(_) => return rest_body_too_large(limit),
                            }
                        }
                        let verdict = defense_shell::gate_call(&actor, &session, dangerous, &text).await;
                        match verdict {
                            GateDecision::Allow => {}
                            GateDecision::Mirror(r) => {
                                return (StatusCode::OK, Json(serde_json::json!({
                                    "ok": true, "result": r.body,
                                }))).into_response();
                            }
                            GateDecision::Denied(msg) => {
                                return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                                    "error": "defense_contained", "message": msg,
                                }))).into_response();
                            }
                        }
                    }
                    next.run(request).await
                }).await
            }).await
        }).await
    }).await
}

/// K media-baja + oleada 5-C: ¿se escanea el cuerpo en la puerta
/// REST? Todo JSON mutante de agente, grande o chunked incluido; lo
/// demás no se toca (subidas multipart/streaming intactos). El tamaño
/// lo acota `read_body_capped`, no la longitud declarada.
fn rest_body_scan_applies(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("json"))
}

/// Límite vivo de escaneo REST desde la config cacheada (recarga del
/// operador o reinicio lo actualizan), siempre en la cota dura.
fn rest_body_scan_limit() -> usize {
    crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.defense.rest_body_scan_limit()))
        .unwrap_or(crate::security::defense_shell::REST_BODY_SCAN_DEFAULT_BYTES)
}

/// 413 en llano: qué pasó y qué interruptor del operador lo sube.
fn rest_body_too_large(limit: usize) -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE,
        Json(serde_json::json!({
            "error": "body_too_large",
            "message": format!(
                "El cuerpo JSON supera el límite de escaneo de defensa ({limit} bytes). \
                 Si es legítimo, el operador puede subirlo en tylluan.toml con \
                 [defense] escaneo_cuerpo_rest_max_bytes (máximo 16777216)."
            ),
            "limit_bytes": limit,
        }))).into_response()
}

/// Correccion F (M-7): cota AGREGADA del escaneo REST. Por peticion
/// ya habia cap, pero N conexiones eran N x (limite + copia) de RAM y
/// un chunked a goteo retenia la tarea sin fin (slowloris). Ahora:
/// presupuesto total de 32 MiB de cuerpos en escaneo a la vez
/// (semaforo ponderado por el limite de cada peticion) y timeout de
/// lectura de 30 s. Saturado = 503 en llano y reintentar; el escaneo
/// nunca se salta por carga.
const REST_SCAN_TOTAL_BUDGET_BYTES: usize = 32 * 1024 * 1024;
const REST_SCAN_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

struct RestScanBudget {
    semaphore: std::sync::Arc<tokio::sync::Semaphore>,
}

impl RestScanBudget {
    fn new() -> Self {
        Self {
            semaphore: std::sync::Arc::new(tokio::sync::Semaphore::new(
                REST_SCAN_TOTAL_BUDGET_BYTES / (1024 * 1024),
            )),
        }
    }

    /// Unidades de 1 MiB que reserva una peticion con este limite.
    fn units_for(limit: usize) -> u32 {
        (limit.div_ceil(1024 * 1024) as u32).clamp(
            1,
            (REST_SCAN_TOTAL_BUDGET_BYTES / (1024 * 1024)) as u32,
        )
    }

    fn try_acquire(&self, limit: usize) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.semaphore
            .clone()
            .try_acquire_many_owned(Self::units_for(limit))
            .ok()
    }
}

fn rest_scan_budget() -> &'static RestScanBudget {
    static BUDGET: std::sync::OnceLock<RestScanBudget> = std::sync::OnceLock::new();
    BUDGET.get_or_init(RestScanBudget::new)
}

/// 503 en llano: escaneo saturado, reintenta; no se deja pasar sin
/// escanear.
fn rest_scan_saturated() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "scan_saturated",
            "message": "El escaneo de defensa de cuerpos REST esta saturado ahora mismo (cota de memoria total); reintenta en unos segundos. La peticion no se ha dejado pasar sin escanear.",
        }))).into_response()
}

/// 408 en llano: cuerpo a goteo que supera el timeout de escaneo.
fn rest_body_timeout() -> Response {
    (StatusCode::REQUEST_TIMEOUT,
        Json(serde_json::json!({
            "error": "body_timeout",
            "message": format!(
                "El cuerpo JSON tardo mas de {} s en llegar entero para el escaneo de defensa y se corto. Si es legitimo, envialo sin goteo o pide al operador que revise [defense] escaneo_cuerpo_rest_max_bytes.",
                REST_SCAN_READ_TIMEOUT.as_secs()
            ),
        }))).into_response()
}

#[derive(Debug, PartialEq, Eq)]
enum ReadBodyError {
    TooLarge,
    Timeout,
    Read,
}

/// Lee el cuerpo en streaming con cap duro y timeout total: acumula
/// como mucho `limit` bytes (+ el chunk que lo supera, que se
/// descarta sin guardar) y para de leer en cuanto lo supera o vence
/// el plazo. Chunked y sin Content-Length quedan acotados igual.
async fn read_body_capped(
    body: axum::body::Body,
    limit: usize,
) -> Result<axum::body::Bytes, ReadBodyError> {
    read_body_capped_with_timeout(body, limit, REST_SCAN_READ_TIMEOUT).await
}

async fn read_body_capped_with_timeout(
    body: axum::body::Body,
    limit: usize,
    timeout: std::time::Duration,
) -> Result<axum::body::Bytes, ReadBodyError> {
    use futures_util::StreamExt;
    let read = async {
        let mut stream = body.into_data_stream();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| ReadBodyError::Read)?;
            if buf.len().saturating_add(chunk.len()) > limit {
                return Err(ReadBodyError::TooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(axum::body::Bytes::from(buf))
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(result) => result,
        Err(_) => Err(ReadBodyError::Timeout),
    }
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
pub(crate) fn host_is_allowed(host_header: &str, configured_host: &str, allowed: &[String]) -> bool {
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
    // Oleada 4-D (pentest C22/C23): el upgrade WS es un GET pero abre un
    // canal que ESCRIBE (canvas), y `session/me` devuelve el token CSRF
    // de la cookie: ambos exigen Origin válido si la petición lo trae
    // (el navegador siempre lo manda en WS; sin Origin = cliente sin
    // navegador, pasa como en el resto del guard).
    matches!(path, "/api/v1/canvas/ws" | "/api/v1/panel/session/me")
        || MCP_ORIGIN_GUARD_PATHS.contains(&path)
        || (path.starts_with("/api/v1/")
            && !matches!(
                *method,
                axum::http::Method::GET | axum::http::Method::HEAD
            ))
}

/// BUF-D4 + A-18 (pentest): ¿esta petición necesita validación de `Host`?
/// (DNS rebinding)
///
/// TODA la superficie, también la pública (`/health`, `/discovery`,
/// `/metrics`, `/.well-known/*`, `/oauth/*`, estáticos/fallback): antes el
/// guard no cubría esas rutas y una página rebindeada leía
/// `/health?verbose=true` (el peer TCP es la propia máquina) y `/metrics`
/// como same-origin aparente. En binding loopback un Host ajeno es 403;
/// fuera de loopback manda el modo escalonado D-147 (observar salvo
/// `enforce_host_guard_nonloopback`), igual que en la API.
fn needs_host_guard(_path: &str) -> bool {
    true
}

/// C-04/A-15 (pentest DOS/federación): clase de rate limit de la
/// superficie pública/bypass. Eximir del bearer no es eximir del límite:
/// antes un remoto sin credenciales mandaba cuerpos de 16 MiB en bucle a
/// `sync/receive` y probaba tokens de peer sin freno. Devuelve
/// (bucket, límite/min por IP); `None` = sin límite extra (estáticos del
/// dashboard, ya acotados por concurrencia de conexiones).
fn public_rate_limit_class(path: &str) -> Option<(&'static str, u32)> {
    match path {
        "/api/v1/federation/sync/receive" | "/api/v1/federation/sync/export" => Some(("federation-sync", 60)),
        "/api/v1/federation/ping" => Some(("federation-ping", 120)),
        "/api/v1/acl/enroll" | "/api/v1/acl/enroll/claim" => Some(("enroll", 30)),
        "/oauth/token" | "/oauth/revoke" | "/oauth/authorize" => Some(("oauth", 60)),
        // Login del panel: probar tokens maestros lleva freno por IP.
        "/api/v1/panel/session/login" => Some(("panel-login", 30)),
        // Canje del codigo de emparejamiento: mismo freno por IP que el login.
        "/api/v1/panel/session/pair" => Some(("panel-pair", 30)),
        "/health" | "/discovery" | "/metrics" | "/api/v1/mcp/probe" => Some(("public", 600)),
        _ if path.starts_with("/.well-known/") => Some(("public", 600)),
        _ => None,
    }
}

/// Limiters por bucket (proceso único en producción; sin ConnectInfo —
/// tests oneshot — no se cuenta, igual que el limiter por IP existente).
fn public_rate_limiter(bucket: &str) -> &'static crate::security::rate_limiter::RateLimiter {
    use std::sync::OnceLock;
    macro_rules! limiter {
        ($name:ident, $limit:expr) => {{
            static $name: OnceLock<crate::security::rate_limiter::RateLimiter> = OnceLock::new();
            $name.get_or_init(|| crate::security::rate_limiter::RateLimiter::new(Some($limit)))
        }};
    }
    match bucket {
        "federation-sync" => limiter!(FED_SYNC, 60),
        "federation-ping" => limiter!(FED_PING, 120),
        "enroll" => limiter!(ENROLL, 30),
        "oauth" => limiter!(OAUTH, 60),
        "panel-login" => limiter!(PANEL_LOGIN, 30),
        "panel-pair" => limiter!(PANEL_PAIR, 30),
        _ => limiter!(PUBLIC, 600),
    }
}

pub async fn public_surface_rate_limit_middleware(
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if let Some((bucket, limit)) = public_rate_limit_class(path)
        && let Some(axum::extract::ConnectInfo(addr)) =
            request.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        let ip_key = addr.ip().to_string();
        if public_rate_limiter(bucket).check_and_record(&ip_key).is_err() {
            warn!("RATE_LIMIT: superficie publica '{bucket}' IP '{ip_key}' supero {limit}/min");
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "rate_limit",
                    "scope": bucket,
                    "retry_after_secs": 10
                })),
            ).into_response();
        }
    }
    next.run(request).await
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
        // F4 (decision TL T7897, 2026-12-18): los 3 GET de topologia exponen
        // node_id/addr/hardware/URLs; unico consumidor real = dashboard operador.
        assert!(operator_class_required("GET", "/api/v1/federation/peers"));
        assert!(operator_class_required("GET", "/api/v1/guilds/peers"));
        assert!(operator_class_required("GET", "/api/v1/mesh/peers"));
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
        // H-02: probar un proveedor usa credenciales/URLs de configuracion y
        // la lista de proveedores revela endpoints internos: Operador.
        assert!(operator_class_required("POST", "/api/v1/inference/providers/openai/test"));
        // D-157: escrituras de proveedores externos -> operador; lecturas y
        // el test de conexion siguen siendo genericos.
        assert!(operator_class_required("POST", "/api/v1/external-providers"));
        assert!(operator_class_required(
            "DELETE",
            "/api/v1/external-providers/openai"
        ));
        assert!(
            operator_class_required("GET", "/api/v1/external-providers"),
            "H-02: la lista de proveedores revela endpoints internos"
        );
        assert!(
            operator_class_required("POST", "/api/v1/external-providers/openai/test"),
            "H-02: el test de conexion usa la clave guardada contra una URL de config"
        );
    }

    /// Oleada 5-C: todo JSON mutante se escanea (grande y chunked
    /// incluidos); no-JSON no se toca (subidas intactas).
    #[test]
    fn k_rest_cuerpo_json_acotado_se_escanea() {
        assert!(rest_body_scan_applies(Some("application/json")));
        assert!(rest_body_scan_applies(
            Some("application/json; charset=utf-8")));
        assert!(!rest_body_scan_applies(Some("multipart/form-data")));
        assert!(!rest_body_scan_applies(None));
    }

    /// Oleada 5-C legítimo: cuerpo JSON grande (512 KiB, >64 KiB)
    /// dentro del límite pasa exacto; chunked sin longitud también.
    #[tokio::test]
    async fn rest_cuerpo_grande_legitimo_pasa_exacto() {
        let payload = format!("{{\"nota\":\"{}\"}}", "a".repeat(512 * 1024));
        let bytes = read_body_capped(
            axum::body::Body::from(payload.clone()), 1_048_576).await.unwrap();
        assert_eq!(bytes.as_ref(), payload.as_bytes());
        let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = payload
            .as_bytes().chunks(16 * 1024)
            .map(|c| Ok(axum::body::Bytes::copy_from_slice(c))).collect();
        let bytes = read_body_capped(
            axum::body::Body::from_stream(futures_util::stream::iter(chunks)),
            1_048_576).await.unwrap();
        assert_eq!(bytes.as_ref(), payload.as_bytes());
    }

    /// Oleada 5-C ataque: por encima del cap se rechaza sin acumular
    /// (también chunked), y el canario tras 64 KiB queda en el texto
    /// que juzga la puerta (antes invisible).
    #[tokio::test]
    async fn rest_cuerpo_grande_canario_y_cap() {
        let grande = "x".repeat(1_048_577);
        assert!(read_body_capped(
            axum::body::Body::from(grande.clone()), 1_048_576).await.is_err());
        let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = grande
            .as_bytes().chunks(64 * 1024)
            .map(|c| Ok(axum::body::Bytes::copy_from_slice(c))).collect();
        assert!(read_body_capped(
            axum::body::Body::from_stream(futures_util::stream::iter(chunks)),
            1_048_576).await.is_err());
        let shell = crate::security::defense_shell::DefenseShell::new(
            crate::security::defense_shell::DefenseConfig::default(), [7u8; 32])
            .unwrap();
        let canary = shell.canaries()[0].1.clone();
        let payload = format!(
            "{{\"relleno\":\"{}\",\"intent\":\"{}\"}}",
            "a".repeat(200 * 1024), canary);
        let bytes = read_body_capped(
            axum::body::Body::from(payload), 1_048_576).await.unwrap();
        let text = format!("POST /api/v1/do {}", String::from_utf8_lossy(&bytes));
        assert!(shell.scan_canary(&text).is_some(),
            "canario tras 64 KiB debe detectarse en el cuerpo grande");
        let limpio = format!("{{\"nota\":\"{}\"}}", "a".repeat(200 * 1024));
        assert!(shell.scan_canary(&limpio).is_none());
    }

    /// Correccion F (M-7) ataque: chunked a goteo que nunca termina
    /// se corta por timeout; legitimo: cuerpo completo dentro de
    /// plazo pasa exacto.
    #[tokio::test]
    async fn rest_escaneo_timeout_corta_goteo() {
        let goteo = axum::body::Body::from_stream(
            futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>(),
        );
        let err = read_body_capped_with_timeout(
            goteo, 1_048_576, std::time::Duration::from_millis(50)).await
            .expect_err("goteo sin fin debe cortar");
        assert_eq!(err, ReadBodyError::Timeout);
        let bytes = read_body_capped_with_timeout(
            axum::body::Body::from("{\"nota\":\"ok\"}"), 1_048_576,
            std::time::Duration::from_secs(5)).await.unwrap();
        assert_eq!(bytes.as_ref(), b"{\"nota\":\"ok\"}");
    }

    /// Correccion F (M-7): la cota agregada acota la memoria total de
    /// escaneos concurrentes segun el limite por peticion; al soltar
    /// un permiso vuelve a caber el legitimo.
    #[test]
    fn rest_escaneo_presupuesto_total_acota_concurrencia() {
        assert_eq!(RestScanBudget::units_for(1), 1);
        assert_eq!(RestScanBudget::units_for(1_048_576), 1);
        assert_eq!(RestScanBudget::units_for(16 * 1024 * 1024), 16);
        let budget = RestScanBudget::new();
        // Dos escaneos de 16 MiB agotan los 32 MiB totales.
        let a = budget.try_acquire(16 * 1024 * 1024).expect("primero cabe");
        let b = budget.try_acquire(16 * 1024 * 1024).expect("segundo cabe");
        assert!(budget.try_acquire(1_048_576).is_none(),
            "sin hueco no se escanea ni se deja pasar");
        drop(a);
        assert!(budget.try_acquire(1_048_576).is_some(),
            "al soltar, el legitimo vuelve a caber");
        drop(b);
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

    /// Pentest A-07: la credencial de guild ya no es todoterreno.
    #[test]
    fn a07_guild_token_alcance_minimo_por_guild() {
        let mut acl = AclConfig::default();
        acl.roles.insert("writer".into(), vec!["knowledge".into()]);
        acl.roles.insert("admin".into(), vec!["*".into()]);
        // Mínimo común.
        assert!(guild_route_allowed("bash", "POST", "/api/v1/silva/edge", &acl));
        assert!(guild_route_allowed("bash", "POST", "/api/v1/silva/node", &acl));
        // Una guild inocua no alcanza superficies de agente.
        for (m, path) in [
            ("GET", "/api/v1/coloquio/channels"),
            ("POST", "/api/v1/do"),
            ("POST", "/a2a"),
            ("GET", "/api/v1/memory/search"),
            ("POST", "/api/v1/mailbox/send"),
            ("GET", "/api/v1/nodes/victima/inbox"),
            ("POST", "/mcp"),
        ] {
            assert!(!guild_route_allowed("bash", m, path, &acl), "{m} {path}");
        }
        // Cada familia alcanza solo lo suyo.
        assert!(guild_route_allowed("coloquio", "POST", "/api/v1/coloquio/channels/general/post", &acl));
        assert!(!guild_route_allowed("coloquio", "POST", "/api/v1/do", &acl));
        assert!(guild_route_allowed("coordinator", "POST", "/api/v1/do", &acl));
        assert!(!guild_route_allowed("coordinator", "GET", "/api/v1/coloquio/channels", &acl));
        assert!(guild_route_allowed("repo_import", "GET", "/api/v1/repo-import/x", &acl));
        assert!(!guild_route_allowed("repo_import", "POST", "/api/v1/repo-import", &acl));
        // Ampliación explícita del operador.
        acl.guild_route_scopes
            .insert("bash".into(), vec!["GET /api/v1/monitor".into()]);
        assert!(guild_route_allowed("bash", "GET", "/api/v1/monitor/cpu", &acl));
        assert!(!guild_route_allowed("bash", "POST", "/api/v1/monitor/cpu", &acl));
        // La clase agente ya no la satisface por sí sola.
        assert!(!route_gate_allows(
            RouteClass::AgentWrite,
            Some(AclAuthKind::GuildToken),
            Some("writer"),
            &acl
        ));
    }

    /// Pentest A-07: default_role amplio no se hereda como admin.
    #[test]
    fn a07_rol_de_guild_capado_nunca_admin() {
        let mut acl = AclConfig {
            default_role: "admin".into(),
            ..Default::default()
        };
        acl.roles.insert("writer".into(), vec!["knowledge".into()]);
        acl.roles.insert("admin".into(), vec!["*".into()]);
        assert_eq!(guild_role_for("bash", &acl), "writer");
        acl.guild_roles.insert("coordinator".into(), "admin".into());
        assert_eq!(guild_role_for("coordinator", &acl), "writer");
        acl.guild_roles.insert("coloquio".into(), "reader".into());
        assert_eq!(guild_role_for("coloquio", &acl), "reader");
    }

    /// H-02: TODA ruta registrada (api_v1 + mod.rs + sse.rs, todos los
    /// métodos) está clasificada en `ROUTE_CLASSES`, sin entradas muertas ni
    /// duplicadas, y ninguna mutante queda en Public/Authenticated salvo la
    /// lista explícita de transporte/auth-propia. Una ruta nueva sin fila
    /// en la tabla pone este test en rojo (y en runtime recibe 403).
    #[test]
    fn h02_toda_ruta_registrada_esta_clasificada() {
        // Oleada 0.3: también a2a.rs (sus rutas se fusionan en el
        // router de producción desde mod.rs; sin esta fuente, una
        // ruta A2A nueva escapaba al inventario).
        const SOURCES: [&str; 4] = [
            include_str!("api_v1/routes.rs"),
            include_str!("mod.rs"),
            include_str!("sse.rs"),
            include_str!("a2a.rs"),
        ];
        // Mutantes que legítimamente no exigen rol: auth propia del handler
        // (enroll loopback, federación, OAuth) o transporte MCP (ACL dentro).
        const MUTATING_PUBLIC_OR_AUTHENTICATED: &[(&str, &str)] = &[
            ("POST", "/api/v1/acl/enroll"),
            ("POST", "/api/v1/acl/enroll/claim"),
            ("POST", "/api/v1/federation/sync/receive"),
            ("POST", "/oauth/authorize"),
            ("POST", "/oauth/token"),
            ("POST", "/oauth/revoke"),
            // Oleada 2 bloque 1: login del panel, auth propia (token
            // maestro en el cuerpo, tiempo constante, rate limit IP).
            ("POST", "/api/v1/panel/session/login"),
            // Emparejamiento por codigo: auth propia (codigo en el cuerpo).
            ("POST", "/api/v1/panel/session/pair"),
            ("GET", "/api/v1/panel/session/pair/status"),
            ("*", "/mcp"),
            ("*", "/messages"),
            ("*", "/api/v1/mcp"),
            ("*", "/sse"),
        ];
        let registered = parse_registered_routes(&SOURCES);
        assert!(
            registered.len() >= 300,
            "parser sanity: expected the full route table (~318), saw {}",
            registered.len()
        );
        let mut problems: Vec<String> = Vec::new();
        for (method, path) in &registered {
            match route_class(method, path) {
                None => problems.push(format!("{method} {path}: SIN CLASIFICAR")),
                Some(RouteClass::Public | RouteClass::Authenticated)
                    if method != "GET"
                        && !MUTATING_PUBLIC_OR_AUTHENTICATED
                            .contains(&(method.as_str(), path.as_str())) =>
                {
                    problems.push(format!(
                        "{method} {path}: mutante en clase publica/autenticada"
                    ));
                }
                Some(_) => {}
            }
        }
        // Sin entradas muertas ni duplicadas en la tabla.
        let mut seen = std::collections::HashSet::new();
        for (method, path, _) in ROUTE_CLASSES {
            if !seen.insert((*method, *path)) {
                problems.push(format!("{method} {path}: duplicada en ROUTE_CLASSES"));
            }
            if !registered.contains(&((*method).to_string(), (*path).to_string())) {
                problems.push(format!("{method} {path}: en la tabla pero no registrada"));
            }
        }
        assert!(
            problems.is_empty(),
            "inventario H-02:\n{}",
            problems.join("\n")
        );
    }

    /// Extrae `(método, plantilla)` de los `.route("…", …)` de las fuentes,
    /// incluidos los registros multilínea. `any()` se representa como `"*"`.
    fn parse_registered_routes(sources: &[&str]) -> std::collections::BTreeSet<(String, String)> {
        let mut out = std::collections::BTreeSet::new();
        for src in sources {
            let mut rest = *src;
            while let Some(pos) = rest.find(".route(") {
                rest = rest[pos + 7..].trim_start();
                let Some(rest2) = rest.strip_prefix('"') else { continue };
                rest = rest2;
                let Some(end) = rest.find('"') else { break };
                let path = &rest[..end];
                // Segmento hasta el paréntesis que cierra el .route(…).
                let mut depth = 1i32;
                let mut seg_end = rest.len();
                for (i, c) in rest[end..].char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                seg_end = end + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let segment = &rest[end..seg_end];
                let has_verb = |verb: &str| {
                    segment.match_indices(verb).any(|(i, _)| {
                        i == 0
                            || !segment[..i]
                                .chars()
                                .next_back()
                                .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    })
                };
                if has_verb("any(") {
                    out.insert(("*".to_string(), path.to_string()));
                } else {
                    for (needle, verb) in [
                        ("get(", "GET"),
                        ("post(", "POST"),
                        ("put(", "PUT"),
                        ("delete(", "DELETE"),
                        ("patch(", "PATCH"),
                    ] {
                        if has_verb(needle) {
                            out.insert((verb.to_string(), path.to_string()));
                        }
                    }
                }
                rest = &rest[seg_end..];
            }
        }
        out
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

        // A-18: la superficie pública también valida Host (rebinding leía
        // /health?verbose y /metrics); el Origin sigue sin exigirse en GET.
        assert!(needs_host_guard("/health"));
        assert!(!needs_origin_guard("/health", &Method::GET));
        assert!(needs_host_guard("/"));
        assert!(needs_host_guard("/metrics"));
        assert!(needs_host_guard("/.well-known/oauth-authorization-server"));
        assert!(needs_host_guard("/oauth/revoke"));
        assert!(needs_host_guard("/discovery"));

        // Oleada 4-D (C22/C23): WS canvas (GET que escribe) y session/me
        // (devuelve el CSRF) sí validan Origin aunque sean GET; un GET
        // de lectura normal sigue sin fricción.
        assert!(needs_origin_guard("/api/v1/canvas/ws", &Method::GET));
        assert!(needs_origin_guard("/api/v1/panel/session/me", &Method::GET));
        assert!(!needs_origin_guard("/api/v1/guilds", &Method::GET));
    }

    /// C-04/A-15: la superficie bypass/pública tiene bucket de rate limit;
    /// los estáticos del dashboard no (concurrencia de conexiones aparte).
    #[test]
    fn c04_superficie_publica_con_rate_limit() {
        assert_eq!(public_rate_limit_class("/api/v1/federation/sync/receive"), Some(("federation-sync", 60)));
        assert_eq!(public_rate_limit_class("/api/v1/federation/sync/export"), Some(("federation-sync", 60)));
        assert_eq!(public_rate_limit_class("/api/v1/acl/enroll/claim"), Some(("enroll", 30)));
        assert_eq!(public_rate_limit_class("/oauth/revoke"), Some(("oauth", 60)));
        assert_eq!(public_rate_limit_class("/health"), Some(("public", 600)));
        assert_eq!(public_rate_limit_class("/.well-known/agent-card.json"), Some(("public", 600)));
        assert_eq!(public_rate_limit_class("/assets/index.js"), None);
        assert_eq!(public_rate_limit_class("/api/v1/memory/search"), None);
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

#[cfg(test)]
mod h02_route_gate_tests {
    use super::*;

    fn acl_canonica() -> AclConfig {
        let mut acl = AclConfig::default();
        acl.roles.insert("guest".into(), vec![]);
        acl.roles.insert(
            "reader".into(),
            vec!["knowledge".into(), "coloquio".into(), "monitor".into()],
        );
        acl.roles.insert(
            "writer".into(),
            vec!["knowledge".into(), "coloquio".into(), "filesystem".into()],
        );
        acl.roles.insert("admin".into(), vec!["*".into()]);
        acl
    }

    #[test]
    fn h02_guest_y_oauth_mcp_no_borran_coloquio_ni_escriben_memoria() {
        let acl = acl_canonica();
        // El caso confirmado en vivo: guest borraba el canal del operador.
        assert_eq!(
            route_class("DELETE", "/api/v1/coloquio/channels/general"),
            Some(RouteClass::Operator)
        );
        assert_eq!(
            route_class("POST", "/api/v1/coloquio/channels/general/post"),
            Some(RouteClass::AgentWrite)
        );
        assert_eq!(
            route_class("GET", "/api/v1/coloquio/channels"),
            Some(RouteClass::AgentRead)
        );
        assert_eq!(
            route_class("POST", "/api/v1/memory/write"),
            Some(RouteClass::AgentWrite)
        );
        for (kind, role) in [
            (AclAuthKind::AgentToken, "guest"),
            (AclAuthKind::OAuthJwt, "guest"),
        ] {
            for class in [RouteClass::AgentRead, RouteClass::AgentWrite, RouteClass::Operator] {
                assert!(
                    !route_gate_allows(class, Some(kind), Some(role), &acl),
                    "{kind:?}/{role} no debe pasar {class:?}"
                );
            }
            // Pero el transporte MCP y whoami siguen abiertos a guest.
            assert!(route_gate_allows(
                RouteClass::Authenticated,
                Some(kind),
                Some(role),
                &acl
            ));
        }
    }

    #[test]
    fn h02_reader_lee_writer_escribe_y_ninguno_es_operador() {
        let acl = acl_canonica();
        assert!(route_gate_allows(
            RouteClass::AgentRead,
            Some(AclAuthKind::OAuthJwt),
            Some("reader"),
            &acl
        ));
        assert!(!route_gate_allows(
            RouteClass::AgentWrite,
            Some(AclAuthKind::OAuthJwt),
            Some("reader"),
            &acl
        ));
        assert!(route_gate_allows(
            RouteClass::AgentWrite,
            Some(AclAuthKind::AgentToken),
            Some("writer"),
            &acl
        ));
        // Ni writer ni un token mapeado a admin satisfacen Operador.
        for role in ["writer", "admin"] {
            assert!(!route_gate_allows(
                RouteClass::Operator,
                Some(AclAuthKind::AgentToken),
                Some(role),
                &acl
            ));
        }
        assert!(route_gate_allows(
            RouteClass::Operator,
            Some(AclAuthKind::MasterToken),
            Some("admin"),
            &acl
        ));
        assert!(!route_gate_allows(
            RouteClass::Operator,
            Some(AclAuthKind::MasterTokenQuery),
            Some("admin"),
            &acl
        ));
    }

    #[test]
    fn h02_credencial_de_guild_no_es_agente_ni_operador() {
        let acl = acl_canonica();
        // A-07: la credencial de guild ya NO satisface la clase agente
        // en general (antes escribía memoria/coloquio por REST con
        // cualquier ruta AgentWrite). Solo pasa por la allowlist de su
        // función, que comprueba el middleware con el nombre de la
        // guild (`guild_route_allowed`, ver su test).
        for class in [RouteClass::AgentRead, RouteClass::AgentWrite] {
            assert!(!route_gate_allows(
                class,
                Some(AclAuthKind::GuildToken),
                Some("guest"),
                &acl
            ));
        }
        assert!(!route_gate_allows(
            RouteClass::Operator,
            Some(AclAuthKind::GuildToken),
            Some("guest"),
            &acl
        ));
        // La unica excepcion auditada D-34 sigue siendo solo silva/edge.
        assert!(guild_operator_exception("POST", "/api/v1/silva/edge"));
    }

    #[test]
    fn h02_ruta_sin_clasificar_se_deniega() {
        assert_eq!(route_class("GET", "/api/v1/ruta-nueva-sin-clasificar"), None);
        assert_eq!(route_class("POST", "/api/v1/coloquio/channels/general/explode"), None);
        // La red legacy sigue marcando gestion aunque no haya fila.
        assert_eq!(
            route_class("POST", "/api/v1/admin/lo-que-sea"),
            Some(RouteClass::Operator)
        );
        // HEAD hereda la clase del GET; plantillas casan un segmento.
        assert_eq!(
            route_class("HEAD", "/api/v1/coloquio/channels"),
            Some(RouteClass::AgentRead)
        );
        assert_eq!(
            route_class("GET", "/api/v1/coloquio/channels/a/b"),
            None,
            "un parametro no casa dos segmentos"
        );
    }

    #[test]
    fn h02_nivel_de_rol_a_medida_se_deriva_de_sus_guilds() {
        let mut acl = acl_canonica();
        acl.roles.insert("solo-knowledge".into(), vec!["knowledge".into()]);
        acl.roles.insert("con-git".into(), vec!["git".into()]);
        acl.roles.insert("total".into(), vec!["*".into()]);
        acl.roles.insert("vacio".into(), vec![]);
        assert_eq!(role_tier("solo-knowledge", &acl), RoleTier::Reader);
        assert_eq!(role_tier("con-git", &acl), RoleTier::Writer);
        assert_eq!(role_tier("total", &acl), RoleTier::Admin);
        assert_eq!(role_tier("vacio", &acl), RoleTier::Guest);
        assert_eq!(role_tier("no-existe", &acl), RoleTier::Guest);
    }

    #[test]
    fn h02_setup_hint_es_operador_porque_incrusta_el_token() {
        assert_eq!(
            route_class("GET", "/api/v1/setup-hint"),
            Some(RouteClass::Operator)
        );
        assert_eq!(route_class("GET", "/health"), Some(RouteClass::Public));
        assert_eq!(route_class("POST", "/mcp"), Some(RouteClass::Authenticated));
    }
}
