//! Pentest A (2026-12-15): principal capturable y reinstalable.
//!
//! La identidad de una petición vive en task-locals que instala
//! `bearer_auth_middleware`. Todo `tokio::spawn` que salga de la petición
//! (A2A A-01, worker de `@bg:` A-03, canvas, ingest) **pierde** esos
//! task-locals, y antes la ausencia se interpretaba como «invocación
//! interna» sin ACL. La regla nueva es una sola:
//!
//! - Quien spawn-ea captura el [`Principal`] antes y lo reinstala dentro
//!   con [`Principal::scope`].
//! - La ausencia de principal en una superficie de agente **deniega**
//!   (fail-closed). Lo interno de confianza (stdio/CLI) instala su
//!   contexto explícito en su frontera, como ya hacía `handle_call_internal`.
//!
//! Decisiones de producto (opción segura por defecto, documentadas):
//! - Operador = token maestro por cabecera, dev-bypass loopback o contexto
//!   interno/stdio explícito. El rol `admin` a secas NO es operador
//!   (separación H-02/H-35, hallazgo A-17).
//! - Identidad efectiva: el binding de la credencial manda; sin binding,
//!   un nombre declarado libre se acepta solo como atribución de
//!   continuidad (memoria colectiva), nunca para reclamar una identidad
//!   vinculada ni para recursos con propietario: ahí la identidad es la
//!   canónica de la credencial (`agent:<principal>` / `oauth:<principal>`
//!   / `guild:<nombre>`). Los tokens que emite enroll/operador ya van
//!   vinculados, así que la flota normal no pierde su nombre.

use super::{
    current_acl_context, current_acl_role, current_auth_kind,
    current_bound_agent_id, operator_gate_allows, role_tier, AclAuthKind, AclContext,
    RoleTier, ACL_AGENT_ID, ACL_AUTH_KIND, ACL_CONTEXT, ACL_PRINCIPAL, ACL_ROLE,
};
use crate::config::AclConfig;
use std::future::Future;

/// Clave estable de la credencial (nunca el secreto): distingue dos
/// tokens aunque declaren el mismo `agent_id`, y une dos `agent_id`
/// Sybil que comparten credencial (K-02). Para tokens de agente/OAuth es
/// un prefijo del SHA-256 de la credencial; no se registra en logs.
pub fn current_principal_key() -> Option<String> {
    ACL_PRINCIPAL
        .try_with(|k| {
            let s = k.as_str();
            if s.is_empty() { None } else { Some(s.to_string()) }
        })
        .ok()
        .flatten()
}

/// Foto completa de la autorización de la tarea actual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub role: Option<String>,
    pub auth_kind: Option<AclAuthKind>,
    pub bound_agent_id: Option<String>,
    pub principal_key: Option<String>,
    pub context: Option<AclContext>,
}

impl Principal {
    /// Captura el principal de la tarea actual. Llamar **antes** de spawn.
    pub fn capture() -> Self {
        Self {
            role: current_acl_role(),
            auth_kind: current_auth_kind(),
            bound_agent_id: current_bound_agent_id(),
            principal_key: current_principal_key(),
            context: current_acl_context(),
        }
    }

    /// Principal interno de confianza (stdio/CLI/tests de proceso).
    pub fn internal() -> Self {
        Self {
            role: Some("admin".to_string()),
            auth_kind: None,
            bound_agent_id: None,
            principal_key: Some("internal".to_string()),
            context: Some(AclContext::InternalTrusted),
        }
    }

    /// ¿Hay algún contexto de autorización instalado? Su ausencia en una
    /// superficie de agente es denegación, no «interno» (A-01).
    pub fn is_present(&self) -> bool {
        self.context.is_some() || self.auth_kind.is_some() || self.role.is_some()
    }

    /// Clase operador: credencial maestra/dev o contexto interno explícito.
    pub fn is_operator(&self) -> bool {
        operator_gate_allows(self.auth_kind)
            || matches!(
                self.context,
                Some(
                    AclContext::StdioLocalTrusted
                        | AclContext::InternalTrusted
                        | AclContext::DevBypass
                )
            )
    }

    /// E2.2 (cap. D s5.2): humano real para escribir prompts, asignar,
    /// activar workflows y tocar interruptores. Solo sesion de panel
    /// autenticada o token maestro por cabecera, sin binding de agente.
    /// NO humano aunque sea clase operador: dev-bypass loopback,
    /// contexto interno/stdio, token maestro por query y cualquier
    /// credencial de agente (incluida aprobacion permanente declarada:
    /// eso no cambia el auth_kind). Limite honesto: quien custodia el
    /// token maestro es el operador para Tylluan.
    pub fn is_human_operator(&self) -> bool {
        self.bound_agent_id.is_none()
            && matches!(self.auth_kind,
                Some(AclAuthKind::MasterToken) | Some(AclAuthKind::PanelSession))
            && !matches!(self.context,
                Some(AclContext::DevBypass)
                    | Some(AclContext::InternalTrusted)
                    | Some(AclContext::StdioLocalTrusted))
    }

    pub fn tier(&self, acl: &AclConfig) -> RoleTier {
        if self.is_operator() {
            return RoleTier::Admin;
        }
        match self.role.as_deref() {
            Some(role) => role_tier(role, acl),
            None => RoleTier::Guest,
        }
    }

    /// Nombre de la guild si la credencial es de guild.
    pub fn guild_name(&self) -> Option<&str> {
        if self.auth_kind != Some(AclAuthKind::GuildToken) {
            return None;
        }
        self.bound_agent_id
            .as_deref()
            .and_then(|b| b.strip_prefix("guild:"))
    }

    /// Identidad canónica de la credencial sin binding: única por token,
    /// no elegible por el cliente. Es la identidad para recursos con
    /// propietario cuando no hay binding.
    pub fn canonical_agent_id(&self) -> String {
        if let Some(bound) = &self.bound_agent_id {
            return bound.clone();
        }
        let short = self
            .principal_key
            .as_deref()
            .map(|k| k.rsplit(':').next().unwrap_or(k))
            .unwrap_or("anon");
        match self.auth_kind {
            Some(AclAuthKind::OAuthJwt) => format!("oauth:{short}"),
            Some(AclAuthKind::GuildToken) => format!("guild:{short}"),
            _ => format!("agent:{short}"),
        }
    }

    /// Identidad efectiva para atribución: binding > declarado libre >
    /// canónica. El operador puede declarar (actúa por la flota).
    /// Reclamar una identidad vinculada ajena lo corta antes
    /// `handle_kernel_tool` (H-35); aquí no se revalida config.
    pub fn effective_agent_id(&self, declared: Option<&str>) -> String {
        if let Some(bound) = &self.bound_agent_id {
            return bound.clone();
        }
        if let Some(d) = declared.map(str::trim).filter(|d| !d.is_empty() && *d != "anonymous") {
            return d.to_string();
        }
        if self.is_operator() {
            return "operator".to_string();
        }
        self.canonical_agent_id()
    }

    /// ¿Puede este principal actuar sobre un recurso cuyo propietario es
    /// `owner_agent_id`? Operador siempre; con binding, solo el suyo;
    /// sin binding, solo su identidad canónica (declarar el nombre del
    /// dueño no basta: eso era A-08/A-09/A-10).
    pub fn owns_agent_resource(&self, owner_agent_id: &str) -> bool {
        if self.is_operator() {
            return true;
        }
        let owner = owner_agent_id.trim();
        if owner.is_empty() || owner == "anonymous" {
            return false;
        }
        if let Some(bound) = &self.bound_agent_id {
            return bound == owner
                || bound.strip_prefix("guild:").is_some_and(|g| g == owner);
        }
        self.canonical_agent_id() == owner
    }

    /// Identidad de origen estable para autoridad/revocación: binding >
    /// clave de credencial > contexto local. Nunca un nombre declarado
    /// en el payload (eso sería suplantable y no revocable por fuente).
    pub fn origin_id(&self) -> String {
        if let Some(bound) = &self.bound_agent_id {
            return bound.clone();
        }
        if self.principal_key.is_some() {
            return self.canonical_agent_id();
        }
        match self.context {
            Some(AclContext::StdioLocalTrusted) => "agent:stdio-local".to_string(),
            Some(AclContext::InternalTrusted) => "agent:internal".to_string(),
            Some(AclContext::DevBypass) => "agent:dev-bypass".to_string(),
            _ if self.is_operator() => "operator:local".to_string(),
            _ => "unauthenticated".to_string(),
        }
    }

    /// Identidad del operador para confirmaciones (solo tiene sentido
    /// si `is_operator()`; el llamante lo exige antes).
    pub fn operator_id(&self) -> String {
        if let Some(bound) = &self.bound_agent_id {
            return format!("operator:{bound}");
        }
        match self.context {
            Some(AclContext::StdioLocalTrusted) => "operator:stdio-local".to_string(),
            Some(AclContext::InternalTrusted) => "operator:internal".to_string(),
            Some(AclContext::DevBypass) => "operator:dev-bypass".to_string(),
            _ => match &self.principal_key {
                Some(k) => format!(
                    "operator:{}",
                    k.rsplit(':').next().unwrap_or(k)
                ),
                None => "operator:local".to_string(),
            },
        }
    }

    /// Credencial de canal para una escritura de memoria por superficie
    /// de AGENTE (`tylluan_remember`, REST `memory/write`): techo Agent
    /// aunque la credencial sea clase operador (stdio/master) — quien
    /// escribe ahí es el arnés, no el operador dictando; lo confirmado
    /// solo nace de `confirm_memory_by_operator`. Guild ⇒ techo Guild.
    /// Sin principal: Import no confiable (fail-closed, nunca Agent).
    pub fn agent_write_credential(&self) -> crate::memory::authority::ChannelCredential {
        use crate::memory::authority::ChannelCredential;
        if let Some(guild) = self.guild_name() {
            return ChannelCredential::guild(guild);
        }
        if !self.is_present() {
            return ChannelCredential::import("unauthenticated");
        }
        ChannelCredential::agent(self.origin_id())
    }

    /// Credencial para ingesta de documentos/nodos (`ingest`, REST
    /// `silva/node`): el contenido es importado aunque lo suba el
    /// operador — techo Import; si la credencial es de guild, Guild.
    pub fn import_write_credential(
        &self,
        surface: &str,
    ) -> crate::memory::authority::ChannelCredential {
        use crate::memory::authority::ChannelCredential;
        if let Some(guild) = self.guild_name() {
            return ChannelCredential::guild(guild);
        }
        ChannelCredential::import(format!("import:{surface}:{}", self.origin_id()))
    }

    /// Partes primitivas para persistir el principal en un payload
    /// (worker `@bg:` A-03, tareas A2A): nunca el secreto.
    pub fn to_parts(&self) -> serde_json::Value {
        serde_json::json!({
            "role": self.role,
            "auth_kind": self.auth_kind.map(|k| format!("{k:?}")),
            "bound_agent_id": self.bound_agent_id,
            "principal_key": self.principal_key,
            "operator": self.is_operator(),
        })
    }

    /// Reconstruye un principal desde `to_parts`. Un payload legado o
    /// manipulado sin principal devuelve ausencia (deniega), y el flag
    /// operador solo se honra si el auth_kind/contexto lo sostiene:
    /// en el payload persistido el operador viaja como MasterToken.
    pub fn from_parts(v: &serde_json::Value) -> Self {
        let get = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
        };
        let auth_kind = match get("auth_kind").as_deref() {
            Some("MasterToken") => Some(AclAuthKind::MasterToken),
            Some("MasterTokenQuery") => Some(AclAuthKind::MasterTokenQuery),
            Some("OAuthJwt") => Some(AclAuthKind::OAuthJwt),
            Some("GuildToken") => Some(AclAuthKind::GuildToken),
            Some("AgentToken") => Some(AclAuthKind::AgentToken),
            Some("DevBypass") => Some(AclAuthKind::DevBypass),
            Some("PublicBypass") => Some(AclAuthKind::PublicBypass),
            _ => None,
        };
        let role = get("role");
        let context = role
            .clone()
            .map(|role| AclContext::HttpAuthenticated { role });
        Self {
            role,
            auth_kind,
            bound_agent_id: get("bound_agent_id"),
            principal_key: get("principal_key"),
            context,
        }
    }

    /// Reinstala este principal en la tarea actual (tras un spawn).
    pub async fn scope<F: Future>(&self, fut: F) -> F::Output {
        let role = self.role.clone().unwrap_or_else(|| "guest".to_string());
        let bound = self.bound_agent_id.clone().unwrap_or_default();
        let key = self.principal_key.clone().unwrap_or_default();
        let context = self
            .context
            .clone()
            .unwrap_or(AclContext::HttpAuthenticated { role: role.clone() });
        let kind = self.auth_kind.unwrap_or(AclAuthKind::PublicBypass);
        ACL_CONTEXT
            .scope(context, async move {
                ACL_AUTH_KIND
                    .scope(kind, async move {
                        ACL_ROLE
                            .scope(role, async move {
                                ACL_AGENT_ID
                                    .scope(bound, async move {
                                        ACL_PRINCIPAL.scope(key, fut).await
                                    })
                                    .await
                            })
                            .await
                    })
                    .await
            })
            .await
    }
}

/// Clase mínima de una superficie interna de `tylluan_do`/kernel,
/// equivalente a las clases REST H-02.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MinClass {
    /// Cualquier credencial autenticada (incluido guest/OAuth-mcp).
    Authenticated,
    AgentRead,
    AgentWrite,
    Operator,
}

impl MinClass {
    pub fn allows(&self, principal: &Principal, acl: &AclConfig) -> bool {
        if !principal.is_present() {
            return false;
        }
        match self {
            MinClass::Authenticated => {
                // El contexto interno/operador cuenta aunque su
                // auth_kind viaje como PublicBypass tras un scope.
                principal.is_operator()
                    || principal.auth_kind != Some(AclAuthKind::PublicBypass)
            }
            MinClass::AgentRead => {
                principal.is_operator() || principal.tier(acl) >= RoleTier::Reader
            }
            MinClass::AgentWrite => {
                principal.is_operator() || principal.tier(acl) >= RoleTier::Writer
            }
            MinClass::Operator => principal.is_operator(),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            MinClass::Authenticated => "authenticated",
            MinClass::AgentRead => "agent-read (reader+)",
            MinClass::AgentWrite => "agent-write (writer+)",
            MinClass::Operator => "operator",
        }
    }
}

/// Carga la ACL cacheada o la de por defecto (fail-closed: guest sin guilds).
pub async fn load_acl() -> AclConfig {
    match crate::config::TylluanConfig::load_cached() {
        Ok(cfg) => cfg.read().await.security.acl.clone(),
        Err(_) => AclConfig::default(),
    }
}

/// ¿La identidad declarada pertenece a otra credencial (binding o
/// permisos por agente)? Reclamarla sin ser su dueño es suplantación.
pub fn declared_identity_is_bound(declared: &str, acl: &AclConfig) -> bool {
    acl.token_agent_bindings.values().any(|b| b == declared)
        || acl.agent_permissions.contains_key(declared)
}

/// Clasificación lectura/escritura de una tool de guild por nombre.
/// Deny-by-default para reader: solo pasa lo que parece lectura; una
/// tool desconocida exige writer (A-06). No es la única puerta: la ACL
/// por guild y los permisos por agente siguen aplicando.
pub fn guild_tool_is_write(tool_name: &str) -> bool {
    let name = tool_name.to_ascii_lowercase();
    const READ_MARKERS: &[&str] = &[
        "read", "list", "get", "search", "query", "fetch", "status", "health",
        "recall", "view", "show", "check", "describe", "find", "lookup",
        "count", "stats", "history", "peek", "browse", "inspect", "whats_new",
        "unread", "turn", "diff", "log", "info", "explain", "analyze",
        "analyse", "summarize", "digest", "monitor", "scan", "detect",
        "validate", "verify", "test_", "_test", "ping", "echo", "convert",
        "translate", "extract", "parse", "render", "preview", "compare",
        "rank", "score", "embed", "classify", "predict", "plan", "dry_run",
    ];
    const WRITE_MARKERS: &[&str] = &[
        "write", "post", "create", "delete", "remove", "update", "edit",
        "send", "execute", "run", "start", "stop", "kill", "restart",
        "install", "uninstall", "upload", "download", "move", "copy",
        "rename", "mkdir", "rmdir", "chmod", "chown", "commit", "push",
        "pull", "merge", "checkout", "reset", "rebase", "apply", "deploy",
        "publish", "register", "unregister", "approve", "reject", "grant",
        "revoke", "set_", "_set", "add", "insert", "append", "save",
        "store", "remember", "forget", "correct", "mark", "broadcast",
        "dispatch", "enqueue", "cancel", "close", "open", "launch",
        "spawn", "build", "compile", "format", "fix", "repair", "undo",
        "restore", "backup", "import", "export", "sync", "share",
        "invite", "join", "leave", "subscribe", "unsubscribe", "vote",
        "tick", "heartbeat", "checkin", "session", "login", "logout",
        "generate", "synthesize", "train", "fine_tune", "transcribe",
        "record", "capture", "screenshot", "click", "type", "navigate",
        "fill", "submit", "request", "call", "invoke", "trigger",
    ];
    if WRITE_MARKERS.iter().any(|m| name.contains(m)) {
        return true;
    }
    !READ_MARKERS.iter().any(|m| name.contains(m))
}

/// ¿Puede el principal llamar directamente a esta tool de guild?
/// Misma regla en MCP directo, REST directo y `tylluan_do` (A-06):
/// la juzga la frontera única `decide()` (oleada 1.1); aquí solo se
/// traduce la denegación a mensaje.
pub fn guild_tool_call_allowed(
    principal: &Principal,
    guild: &str,
    tool_name: &str,
    effective_agent_id: &str,
    acl: &AclConfig,
) -> Result<(), String> {
    guild_decision(principal, guild, tool_name, effective_agent_id, acl, true)
}

/// Regla para despacho por intent (`tylluan_do`, `@bg:`): misma
/// frontera `decide()` sin la restricción de llamada directa.
pub fn guild_intent_allowed(
    principal: &Principal,
    guild: &str,
    tool_name: &str,
    effective_agent_id: &str,
    acl: &AclConfig,
) -> Result<(), String> {
    guild_decision(principal, guild, tool_name, effective_agent_id, acl, false)
}

fn guild_decision(
    principal: &Principal,
    guild: &str,
    tool_name: &str,
    effective_agent_id: &str,
    acl: &AclConfig,
    direct: bool,
) -> Result<(), String> {
    use super::decide::{decide, CanonicalRequest, Decision, DenyReason, Surface};
    let req = CanonicalRequest::with_effective(
        principal.clone(),
        Surface::guild_tool(guild, tool_name, direct),
        effective_agent_id.to_string(),
    );
    match decide(&req, acl) {
        Decision::Allow => Ok(()),
        Decision::Deny(DenyReason::NoContext) => {
            Err("ACCESS_DENIED: no authorization context for this invocation".into())
        }
        Decision::Deny(DenyReason::DirectGuildOperatorOnly) => Err(format!(
            "ACCESS_DENIED: direct calls to guild '{guild}' require the operator class; use tylluan_do with a role that has access"
        )),
        Decision::Deny(DenyReason::GuildAcl) => Err(format!(
            "ACCESS_DENIED: role '{}' does not have access to guild '{guild}'",
            principal.role.as_deref().unwrap_or("guest")
        )),
        Decision::Deny(DenyReason::ReadOnlyWriteTool) => Err(format!(
            "ACCESS_DENIED: role '{}' is read-only and tool '{tool_name}' writes; ask the operator for a writer role",
            principal.role.as_deref().unwrap_or("guest")
        )),
        Decision::Deny(DenyReason::AgentToolDenied(msg)) => Err(msg),
        Decision::Deny(other) => Err(format!("ACCESS_DENIED: {other:?}")),
    }
}

/// Fuerza los campos de identidad de unos args de guild a la identidad
/// efectiva. Sin esto, `author_id` explícito firmaba por otro (A-06).
pub fn force_identity_fields(
    args: &mut serde_json::Map<String, serde_json::Value>,
    effective_agent_id: &str,
) {
    const IDENTITY_FIELDS: &[&str] = &[
        "agent_id", "author_id", "author", "from", "sender_id", "created_by",
        "updated_by", "appended_by", "reader", "reader_id", "owner_id",
    ];
    for field in IDENTITY_FIELDS {
        if args.contains_key(*field) {
            args.insert(
                (*field).to_string(),
                serde_json::Value::String(effective_agent_id.to_string()),
            );
        }
    }
}

/// ¿Es visible un nodo con este `owner_scope` para el principal?
/// Sin scope = memoria colectiva. Scope con `agent:<otro>` o `user:<x>`
/// sin el agente propio = privado ajeno (A-11). Scopes compartidos
/// (`coloquio:<canal>`, etc.) siguen visibles para reader+.
pub fn owner_scope_visible(
    scope: Option<&str>,
    principal: &Principal,
    effective_agent_id: &str,
) -> bool {
    if principal.is_operator() {
        return true;
    }
    let Some(scope) = scope.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let segments: Vec<&str> = scope.split('/').collect();
    let mut has_agent_segment = false;
    for seg in &segments {
        if let Some(agent) = seg.strip_prefix("agent:") {
            has_agent_segment = true;
            if agent == effective_agent_id
                || principal.bound_agent_id.as_deref() == Some(agent)
            {
                return true;
            }
        }
    }
    if has_agent_segment {
        return false;
    }
    // `user:<alguien>/...` sin segmento de agente propio: privado.
    if segments.iter().any(|s| s.starts_with("user:")) {
        return false;
    }
    true
}

/// ¿Puede el principal escribir con este `owner_scope` declarado?
/// Solo scope propio (`agent:<efectivo>`), compartido de coloquio para
/// la guild que digiere, o ninguno. Escribir en el scope privado de
/// otro era A-11.
pub fn owner_scope_writable(
    scope: Option<&str>,
    principal: &Principal,
    effective_agent_id: &str,
) -> bool {
    if principal.is_operator() {
        return true;
    }
    let Some(scope) = scope.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if scope == effective_agent_id {
        return true;
    }
    let own = format!("agent:{effective_agent_id}");
    if scope.split('/').any(|seg| seg == own) {
        return true;
    }
    // La guild coloquio_digest atribuye resúmenes al canal, no a un agente.
    if principal.guild_name() == Some("coloquio_digest")
        && scope.starts_with("coloquio:")
    {
        return true;
    }
    false
}

/// Pentest A-04: mutar (olvidar/corregir) un nodo de memoria es del
/// operador o de su propietario con rol writer+. Un nodo colectivo sin
/// propietario claro no lo borra cualquier writer: es memoria de la
/// flota y su borrado es decisión del operador (opción segura).
pub fn node_mutation_allowed(
    principal: &Principal,
    metadata_json: &str,
    owner_scope: Option<&str>,
    acl: &AclConfig,
) -> bool {
    if principal.is_operator() {
        return true;
    }
    if !MinClass::AgentWrite.allows(principal, acl) {
        return false;
    }
    if let Some(scope) = owner_scope {
        for part in scope.split('/') {
            if let Some(owner) = part.strip_prefix("agent:")
                && principal.owns_agent_resource(owner)
            {
                return true;
            }
        }
    }
    let meta: serde_json::Value = serde_json::from_str(metadata_json).unwrap_or_default();
    for key in ["agent_id", "author", "author_id", "owner", "owner_id", "created_by"] {
        if let Some(owner) = meta.get(key).and_then(|v| v.as_str())
            && principal.owns_agent_resource(owner)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(role: &str, kind: AclAuthKind, bound: Option<&str>, key: &str) -> Principal {
        Principal {
            role: Some(role.to_string()),
            auth_kind: Some(kind),
            bound_agent_id: bound.map(str::to_string),
            principal_key: Some(key.to_string()),
            context: Some(AclContext::HttpAuthenticated { role: role.to_string() }),
        }
    }

    fn acl() -> AclConfig {
        let mut acl = AclConfig::default();
        acl.roles.insert("guest".into(), vec![]);
        acl.roles.insert("reader".into(), vec!["knowledge".into(), "coloquio".into()]);
        acl.roles.insert(
            "writer".into(),
            vec!["knowledge".into(), "coloquio".into(), "filesystem".into(), "bash".into()],
        );
        acl
    }

    #[test]
    fn ausencia_de_principal_deniega_todas_las_clases() {
        let p = Principal {
            role: None,
            auth_kind: None,
            bound_agent_id: None,
            principal_key: None,
            context: None,
        };
        let acl = acl();
        for class in [
            MinClass::Authenticated,
            MinClass::AgentRead,
            MinClass::AgentWrite,
            MinClass::Operator,
        ] {
            assert!(!class.allows(&p, &acl), "{class:?}");
        }
        assert!(!p.is_operator());
    }

    #[test]
    fn admin_sin_credencial_operadora_no_es_operador() {
        let p = principal("admin", AclAuthKind::AgentToken, Some("fleet-admin"), "token:x");
        assert!(!p.is_operator());
        assert!(!MinClass::Operator.allows(&p, &acl()));
    }

    #[test]
    fn guest_no_alcanza_superficies_de_agente() {
        let acl = acl();
        let guest = principal("guest", AclAuthKind::OAuthJwt, None, "token:g");
        assert!(MinClass::Authenticated.allows(&guest, &acl));
        assert!(!MinClass::AgentRead.allows(&guest, &acl));
        assert!(!MinClass::AgentWrite.allows(&guest, &acl));
        let reader = principal("reader", AclAuthKind::AgentToken, None, "token:r");
        assert!(MinClass::AgentRead.allows(&reader, &acl));
        assert!(!MinClass::AgentWrite.allows(&reader, &acl));
    }

    #[test]
    fn propiedad_exige_binding_o_canonica_no_nombre_declarado() {
        let bound = principal("writer", AclAuthKind::AgentToken, Some("victima"), "token:v");
        assert!(bound.owns_agent_resource("victima"));
        assert!(!bound.owns_agent_resource("otro"));
        let unbound = principal("writer", AclAuthKind::AgentToken, None, "token:abc123");
        assert!(!unbound.owns_agent_resource("victima"));
        assert!(unbound.owns_agent_resource("agent:abc123"));
        assert!(!unbound.owns_agent_resource("anonymous"));
    }

    #[test]
    fn reader_solo_tools_de_lectura_y_bash_directo_solo_operador() {
        let acl = acl();
        let reader = principal("reader", AclAuthKind::AgentToken, Some("r1"), "token:r");
        assert!(guild_intent_allowed(&reader, "coloquio", "read_channel", "r1", &acl).is_ok());
        assert!(guild_intent_allowed(&reader, "coloquio", "post_to_channel", "r1", &acl).is_err());
        assert!(guild_intent_allowed(&reader, "coloquio", "herramienta_rara", "r1", &acl).is_err());
        let writer = principal("writer", AclAuthKind::AgentToken, Some("w1"), "token:w");
        assert!(guild_tool_call_allowed(&writer, "filesystem", "read_file", "w1", &acl).is_err());
        assert!(guild_intent_allowed(&writer, "bash", "bash_execute", "w1", &acl).is_ok());
        assert!(guild_intent_allowed(&writer, "docker", "docker_run", "w1", &acl).is_err());
    }

    #[test]
    fn scope_privado_ajeno_no_visible_ni_escribible() {
        let writer = principal("writer", AclAuthKind::AgentToken, Some("w1"), "token:w");
        assert!(!owner_scope_visible(Some("user:alice/session:s1/agent:victima"), &writer, "w1"));
        assert!(owner_scope_visible(Some("user:alice/session:s1/agent:w1"), &writer, "w1"));
        assert!(owner_scope_visible(Some("coloquio:general"), &writer, "w1"));
        assert!(owner_scope_visible(None, &writer, "w1"));
        assert!(!owner_scope_writable(Some("user:alice/session:s1/agent:victima"), &writer, "w1"));
        assert!(owner_scope_writable(Some("agent:w1/notas"), &writer, "w1"));
    }

    #[test]
    fn credencial_de_canal_desde_principal_real() {
        use crate::memory::authority::{Authority, Channel};
        // Agente vinculado: techo Agent, origen = binding (no declarado).
        let agent = principal("writer", AclAuthKind::AgentToken, Some("muse"), "token:m");
        let cred = agent.agent_write_credential();
        assert_eq!(cred.channel(), Channel::Agent);
        assert_eq!(cred.channel().ceiling(), Authority::Agent);
        assert_eq!(cred.origin(), "muse");
        // Guild: techo Untrusted.
        let guild = principal("writer", AclAuthKind::GuildToken, Some("guild:knowledge"), "token:g");
        let cred = guild.agent_write_credential();
        assert_eq!(cred.channel(), Channel::Guild);
        assert_eq!(cred.origin(), "guild:knowledge");
        // Clase operador escribiendo por superficie de agente: sigue Agent
        // (el arnés no confirma por dictado; confirma el operador aparte).
        let cred = Principal::internal().agent_write_credential();
        assert_eq!(cred.channel(), Channel::Agent);
        assert_eq!(cred.origin(), "agent:internal");
        // Sin principal: Import no confiable, jamás Agent.
        let anon = Principal {
            role: None,
            auth_kind: None,
            bound_agent_id: None,
            principal_key: None,
            context: None,
        };
        let cred = anon.agent_write_credential();
        assert_eq!(cred.channel(), Channel::Import);
        assert_eq!(cred.channel().ceiling(), Authority::Untrusted);
        // Ingesta: Import aunque sea operador.
        let cred = Principal::internal().import_write_credential("ingest");
        assert_eq!(cred.channel(), Channel::Import);
        assert!(cred.origin().starts_with("import:ingest:"));
    }

    // E2.2: solo-humano (D s5.2). MUTACION: aceptar DevBypass o
    // InternalTrusted en is_human_operator pone este test en rojo.
    #[test]
    fn e22_solo_humano_panel_o_maestro_sin_binding() {
        for kind in [AclAuthKind::MasterToken, AclAuthKind::PanelSession] {
            assert!(principal("admin", kind, None, "token:h").is_human_operator(), "{kind:?}");
            assert!(!principal("admin", kind, Some("agente"), "token:h").is_human_operator(),
                "con binding de agente no es humano: {kind:?}");
        }
        for kind in [AclAuthKind::DevBypass, AclAuthKind::MasterTokenQuery,
                     AclAuthKind::AgentToken, AclAuthKind::OAuthJwt,
                     AclAuthKind::GuildToken, AclAuthKind::PublicBypass] {
            assert!(!principal("admin", kind, None, "token:x").is_human_operator(), "{kind:?}");
        }
        assert!(!Principal::internal().is_human_operator(), "interno/stdio no es humano");
        let mut dev = principal("admin", AclAuthKind::MasterToken, None, "token:d");
        dev.context = Some(AclContext::DevBypass);
        assert!(!dev.is_human_operator());
        // La clase operador sigue siendo mas ancha: no se rompe lo demas.
        assert!(principal("admin", AclAuthKind::DevBypass, None, "token:d").is_operator());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn scope_reinstala_el_principal_tras_spawn() {
        let p = principal("reader", AclAuthKind::AgentToken, Some("r1"), "token:r1");
        let captured = p.clone();
        let seen = tokio::spawn(async move {
            // Sin reinstalar, el spawn no ve nada (A-01).
            assert!(Principal::capture().role.is_none());
            captured
                .scope(async { Principal::capture() })
                .await
        })
        .await
        .unwrap();
        assert_eq!(seen.role.as_deref(), Some("reader"));
        assert_eq!(seen.bound_agent_id.as_deref(), Some("r1"));
        assert_eq!(seen.principal_key.as_deref(), Some("token:r1"));
    }
}
