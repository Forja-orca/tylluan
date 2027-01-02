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

pub use crate::security::identity::canonical_agent_id;

/// ¿Dos grafías nombran la misma identidad canónica?
pub fn same_agent_id(a: &str, b: &str) -> bool {
    match (canonical_agent_id(a), canonical_agent_id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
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

    /// Actor de la puerta de defensa (corrección K, bloqueante 1): sale
    /// SIEMPRE de la credencial (`origin_id`: binding ACL si lo hay, si
    /// no la identidad canónica del token/contexto). El nombre declarado
    /// en el payload solo atribuye si está vinculado a esta credencial
    /// — y entonces ya es el binding —; un nombre libre declarado en
    /// `[defense]` sin binding NO es reclamable para encuadrar a otro:
    /// tocar un canario declarando «victima» contiene a la credencial
    /// atacante, nunca a la víctima con su credencial.
    pub fn defense_actor_id(&self) -> String {
        self.origin_id()
    }

    /// ¿Pasa esta llamada por la puerta de defensa (canarios +
    /// contención)? Corrección K, bloqueante 2: el agente de un IDE por
    /// MCP stdio y el dev-bypass son clase operador para ACL, pero NO
    /// quedan fuera de la defensa: son la superficie principal de Jose
    /// (agentes sueltos en su IDE vía MCP). Exentos solo el operador
    /// humano con token maestro/sesión de panel (él libera) y lo
    /// interno de proceso. El operador puede eximir su stdio con
    /// `[defense] proteger_agente_stdio = false` (ver defense_shell).
    pub fn defense_gate_applies(&self) -> bool {
        match self.context {
            Some(AclContext::StdioLocalTrusted) | Some(AclContext::DevBypass) => true,
            Some(AclContext::InternalTrusted) => false,
            // Revision oleada 5: exento solo el humano real E2.2
            // (maestro/panel SIN binding de agente). Una credencial
            // maestra/panel con binding es una identidad de agente:
            // no es humano para aprobar y tampoco queda fuera de la
            // puerta de defensa.
            _ => !self.is_human_operator(),
        }
    }

    /// U-GUILD-RUTAS (rehacer ronda6-33, rechazo TL 2026-12-27): ¿la
    /// puerta de rutas de los guilds (contencion en la raiz + sensibles)
    /// se aplica a este llamante?
    ///
    /// La ronda6-33 la aplicaba a TODOS y encerraba al operador local
    /// (~17 guilds limitados a la raiz de Tylluan; trabajar sobre otros
    /// proyectos, bloqueado). Criterio Jose/TL: Tylluan no mas estricto
    /// que un arnes; los agentes del operador sin trabas nuevas, lo
    /// estricto solo para invitado/remoto/restringido. Sin interruptor
    /// nuevo: se reutiliza la distincion que ya tiene el kernel.
    ///
    /// - Pleno (como hoy, fuera de raiz y secretos incluidos): clase
    ///   operador (maestro/panel/dev-bypass loopback/stdio/interno) y
    ///   credenciales con tier writer/admin — lo que el operador dio de
    ///   alta con todo. Dar filesystem a un writer ya era «confiarle
    ///   toda la cuenta» (tylluan.example.toml), y su arnes lee esos
    ///   ficheros igual: un freno solo-guild ahi estorba, no protege.
    /// - Restringido (puerta 6-33 entera): guest/reader y roles
    ///   personalizados de tier reader/guest, bypass publico, ausencia
    ///   de principal (fail-closed: una ruta que pierda la identidad en
    ///   un spawn no se vuelve plena) y modo menor para quien pasa por
    ///   la puerta de defensa.
    ///
    /// El guild NO sabe quien llama: es un subproceso longevo cuyo env
    /// se fija al spawn y por llamada solo recibe los args de la tool
    /// (el `agent_id` declarado no prueba nada). Por eso el veredicto
    /// se decide AQUI, en el kernel, y viaja sellado en el `_meta` MCP
    /// de la llamada (ver `sellar_veredicto_rutas`), sobrescribiendo
    /// cualquier valor que trajera el llamante.
    pub fn rutas_guild_restringidas(&self, acl: &AclConfig, modo_menor: bool) -> bool {
        if modo_menor && self.defense_gate_applies() {
            return true;
        }
        if self.is_operator() {
            return false;
        }
        // Una guild que reenvia una llamada con su propio token no sabe (ni
        // conserva) quien la pidio al principio: sellarla plena dejaria que un
        // restringido ganara acceso pasando por ella. Fail-closed.
        if self.auth_kind == Some(AclAuthKind::GuildToken) {
            return true;
        }
        self.tier(acl) < RoleTier::Writer
    }

    /// 4.4/4.6: ¿se le aplican los frenos? Invitado, guest, reader, roles
    /// sin escritura, guilds y ausencia de principal. El operador y los
    /// agentes que el dio de alta con todo, no.
    pub fn is_restricted(&self, acl: &AclConfig) -> bool {
        if self.is_operator() {
            return false;
        }
        self.auth_kind == Some(AclAuthKind::GuildToken) || self.tier(acl) < RoleTier::Writer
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

    /// Binding en forma canónica (B11): la config puede traer grafías
    /// con espacios/mayúsculas; la identidad que manda es la canónica.
    pub fn bound_canonical(&self) -> Option<String> {
        self.bound_agent_id
            .as_deref()
            .and_then(canonical_agent_id)
    }

    /// Identidad canónica de la credencial sin binding: única por token,
    /// no elegible por el cliente. Es la identidad para recursos con
    /// propietario cuando no hay binding.
    pub fn canonical_agent_id(&self) -> String {
        if let Some(bound) = self.bound_canonical() {
            return bound;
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
        if let Some(bound) = self.bound_canonical() {
            return bound;
        }
        // B11: lo declarado se guarda/audita SOLO en forma canónica.
        if let Some(d) = declared
            .and_then(canonical_agent_id)
            .filter(|d| d != "anonymous")
        {
            return d;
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
        let Some(owner) = canonical_agent_id(owner_agent_id) else {
            return false;
        };
        if owner == "anonymous" {
            return false;
        }
        if let Some(bound) = self.bound_canonical() {
            return bound == owner
                || bound
                    .strip_prefix("guild:")
                    .is_some_and(|g| g == owner);
        }
        self.canonical_agent_id() == owner
    }

    /// Identidad de origen estable para autoridad/revocación: binding >
    /// clave de credencial > contexto local. Nunca un nombre declarado
    /// en el payload (eso sería suplantable y no revocable por fuente).
    pub fn origin_id(&self) -> String {
        if let Some(bound) = self.bound_canonical() {
            return bound;
        }
        // K: dev-bypass es un actor local fijo de la puerta, no
        // «agent:operator» (su principal_key es "operator").
        if self.auth_kind == Some(AclAuthKind::DevBypass)
            || self.context == Some(AclContext::DevBypass)
        {
            return "agent:dev-bypass".to_string();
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
        if let Some(bound) = self.bound_canonical() {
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

/// Clave `_meta` MCP con el veredicto de rutas del kernel para UNA
/// llamada de guild: `"restringido"` (puerta 6-33) o `"pleno"` (como
/// hoy). La lee `guilds/core/utils.py` desde el contexto de la peticion
/// FastMCP (`request_ctx`), sin que cada tool tenga que pasarla.
pub const RUTAS_META_KEY: &str = "tylluan/rutas";

/// Sella el veredicto en los params de la llamada, sobrescribiendo
/// cualquier `tylluan/rutas` que trajera el llamante: un agente
/// restringido no se declara pleno poniendo el `_meta` el mismo.
pub fn sellar_veredicto_rutas(
    params: &mut rmcp::model::CallToolRequestParams,
    restringido: bool,
) {
    let meta = params.meta.get_or_insert_with(rmcp::model::Meta::new);
    meta.0.insert(
        RUTAS_META_KEY.to_string(),
        serde_json::Value::String(
            if restringido { "restringido" } else { "pleno" }.to_string(),
        ),
    );
}

/// Sella el veredicto del principal de la tarea actual. Lo llaman los
/// dos embudos de dispatch a guild (`GuildProcess::call_tool_with_proxy`
/// y `RegistryActor::call_tool_as`, antes de que la llamada cruce al
/// actor y pierda los task-locals): toda ruta que llega a un guild
/// pasa por uno de los dos, asi que ninguna queda sin veredicto.
pub async fn sellar_veredicto_rutas_actual(
    params: &mut rmcp::model::CallToolRequestParams,
) {
    let principal = Principal::capture();
    let acl = load_acl().await;
    let restringido =
        principal.rutas_guild_restringidas(&acl, crate::security::minor_mode::enabled());
    sellar_veredicto_rutas(params, restringido);
}

/// ¿La identidad declarada pertenece a otra credencial (binding o
/// permisos por agente)? Reclamarla sin ser su dueño es suplantación.
pub fn declared_identity_is_bound(declared: &str, acl: &AclConfig) -> bool {
    // B11: comparar en forma canónica en AMBOS lados. `" victima "`,
    // `VICTIMA` o un confusable cirílico reclaman la misma identidad
    // vinculada y se deniegan igual que la grafía exacta.
    let Some(want) = canonical_agent_id(declared) else {
        return false;
    };
    acl.token_agent_bindings
        .values()
        .any(|b| canonical_agent_id(b).as_deref() == Some(want.as_str()))
        || acl
            .agent_permissions
            .keys()
            .any(|k| canonical_agent_id(k).as_deref() == Some(want.as_str()))
}

/// Ciclo 2 (enumeración de flota): ¿puede este principal ver el
/// detalle ajeno de la flota (`last_intent` de otros, nodos recientes
/// de otros)? Operador siempre; agente solo si el operador encendió
/// «flota visible para agentes» (`fleet_visible_to_agents`, apagado
/// por defecto). Lo propio siempre se ve.
pub fn can_see_fleet_detail(principal: &Principal, fleet_visible_switch: bool) -> bool {
    // Defensa en profundidad (revisión ciclo 2): el interruptor abre la
    // flota a los AGENTES de la casa, no a un guest que alcanzara un
    // handler por otra vía. Operador siempre; guest/sin rol nunca.
    principal.is_operator()
        || (fleet_visible_switch
            && principal
                .role
                .as_deref()
                .map(|r| r.trim().to_ascii_lowercase())
                .is_some_and(|r| !r.is_empty() && r != "guest"))
}

/// Revisión ciclo 2 (resume POST): ¿puede reanudarse este objetivo?
/// Si la sesión existe manda su DUEÑO (`session_owner = Some(owner)`),
/// nunca el `agent_id` que declare el llamante: mandar la sesión de la
/// víctima con el `agent_id` propio no pasa. Sin sesión
/// (`session_owner = None`) manda el agente pedido, y solo si es el
/// propio. Una sesión sin dueño no es de nadie: solo operador o
/// interruptor de flota. Se juzga ANTES de mutar o devolver snapshot.
pub fn resume_target_allowed(
    principal: &Principal,
    fleet_visible_switch: bool,
    session_owner: Option<Option<&str>>,
    requested_agent_id: Option<&str>,
) -> bool {
    if can_see_fleet_detail(principal, fleet_visible_switch) {
        return true;
    }
    let own = principal
        .bound_canonical()
        .unwrap_or_else(|| principal.canonical_agent_id());
    match session_owner {
        Some(Some(owner)) => same_agent_id(owner, &own),
        Some(None) => false,
        None => requested_agent_id.is_some_and(|id| same_agent_id(id, &own)),
    }
}

/// `last_intent` visible para quien pregunta: el propio (o todo, si
/// operador/interruptor) pasa; el ajeno se redacta a None sin ocultar
/// que la sesión existe (ver la flota viva en casa sigue siendo útil).
pub fn visible_last_intent(
    principal: &Principal,
    fleet_visible_switch: bool,
    owner_agent_id: Option<&str>,
    last_intent: &Option<String>,
) -> Option<String> {
    if can_see_fleet_detail(principal, fleet_visible_switch) {
        return last_intent.clone();
    }
    let own = principal
        .bound_canonical()
        .unwrap_or_else(|| principal.canonical_agent_id());
    match owner_agent_id {
        Some(owner) if same_agent_id(owner, &own) => last_intent.clone(),
        _ => None,
    }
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
        // decide() sin MinorGate nunca lo produce; si un día se reutiliza
        // esta vía con modo menor, jamás ejecutar directo.
        Decision::RequireApproval(_) => Err(
            "MODO_MENOR_APROBACION_OPERADOR: herramienta peligrosa con modo menor activo; \
             necesita sandbox estricto o aprobación del operador"
                .into(),
        ),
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
    // B11: a la guild viaja solo la forma canónica.
    let effective = canonical_agent_id(effective_agent_id)
        .unwrap_or_else(|| effective_agent_id.to_string());
    for field in IDENTITY_FIELDS {
        if args.contains_key(*field) {
            args.insert(
                (*field).to_string(),
                serde_json::Value::String(effective.clone()),
            );
        }
    }
}

/// Tipos que un agente no ve salvo que el nodo diga de quién es.
pub fn sensitive_node_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "identity" | "agent_identity" | "canvas" | "whiteboard" | "contract" | "work_contract" | "credential" | "canvas_state"
    )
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
            if same_agent_id(agent, effective_agent_id)
                || principal
                    .bound_canonical()
                    .is_some_and(|b| same_agent_id(agent, &b))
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
    if same_agent_id(scope, effective_agent_id) {
        return true;
    }
    if scope.split('/').any(|seg| {
        seg.strip_prefix("agent:")
            .is_some_and(|a| same_agent_id(a, effective_agent_id))
    }) {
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
    fn b11_identidad_canonica_unica_espacios_tabs_mayusculas_confusables() {
        for grafia in [
            "victima", " victima ", "\tvictima\n", "VICTIMA", "VicTiMa",
            "vic tima", "victima\u{200B}", "\u{00A0}victima\u{00A0}",
            "victim\u{0430}", // а cirílica
            "v\u{0456}ctima", // і cirílica
            "\u{FF56}ictima", // ｖ fullwidth
            "víctima", "vi\u{0301}ctima",
        ] {
            assert_eq!(
                canonical_agent_id(grafia).as_deref(),
                Some("victima"),
                "{grafia:?}"
            );
        }
        assert_eq!(canonical_agent_id("  \t "), None);
        assert_eq!(canonical_agent_id(""), None);
        // Legítimo intacto: ids normales no cambian salvo minúsculas.
        assert_eq!(canonical_agent_id("muse-local").as_deref(), Some("muse-local"));
        assert_eq!(canonical_agent_id("agent:abc123").as_deref(), Some("agent:abc123"));
        assert_eq!(canonical_agent_id("guild:bash").as_deref(), Some("guild:bash"));
        assert!(!same_agent_id("victima", "victima2"));
    }

    #[test]
    fn b11_declarada_con_espacios_no_reclama_vinculada_y_efectiva_canonica() {
        let mut acl = acl();
        acl.token_agent_bindings.insert("sha256:x".into(), "victima".into());
        for grafia in [" victima ", "\tVICTIMA", "victim\u{0430}"] {
            assert!(declared_identity_is_bound(grafia, &acl), "{grafia:?}");
        }
        assert!(!declared_identity_is_bound("agente-libre", &acl));
        // La efectiva de un nombre libre se guarda canónica; el binding manda.
        let libre = principal("writer", AclAuthKind::AgentToken, None, "token:l");
        assert_eq!(libre.effective_agent_id(Some(" Mi Agente ")), "miagente");
        let bound = principal("writer", AclAuthKind::AgentToken, Some(" Victima "), "token:v");
        assert_eq!(bound.effective_agent_id(Some("otro")), "victima");
        assert!(bound.owns_agent_resource(" VICTIMA "));
        assert!(!libre.owns_agent_resource(" victima "));
    }

    /// K bloqueantes 1+2: el actor de puerta es la credencial (el
    /// nombre libre declarado no encuadra) y stdio/dev-bypass pasan
    /// por la puerta aunque sean clase operador para ACL.
    #[test]
    fn k_actor_puerta_es_credencial_y_stdio_dentro() {
        // Sin binding declarando «victima»: el actor NO es victima.
        let atacante = principal("writer", AclAuthKind::AgentToken, None, "token:atk");
        assert_ne!(atacante.defense_actor_id(), "victima");
        assert_eq!(atacante.defense_actor_id(), atacante.origin_id());
        assert!(atacante.defense_gate_applies());
        // Con binding ACL a victima, el actor sí es victima (su token).
        let victima = principal("writer", AclAuthKind::AgentToken, Some("victima"), "token:v");
        assert_eq!(victima.defense_actor_id(), "victima");
        // Stdio: clase operador pero dentro de la puerta, actor fijo.
        let stdio = Principal {
            role: Some("admin".into()), auth_kind: None, bound_agent_id: None,
            principal_key: None, context: Some(AclContext::StdioLocalTrusted),
        };
        assert!(stdio.is_operator());
        assert!(stdio.defense_gate_applies());
        assert_eq!(stdio.defense_actor_id(), "agent:stdio-local");
        // Dev-bypass dentro; maestro/panel e interno fuera (liberan).
        let dev = principal("admin", AclAuthKind::DevBypass, None, "operator");
        assert!(dev.defense_gate_applies());
        let maestro = principal("admin", AclAuthKind::MasterToken, None, "operator");
        assert!(!maestro.defense_gate_applies());
        assert!(!Principal::internal().defense_gate_applies());
        // A-1: operador REAL para aprobar = solo maestro/panel.
        // Stdio, dev-bypass, interno y agente NO aprueban.
        assert!(maestro.is_human_operator());
        let panel = principal("admin", AclAuthKind::PanelSession, None, "operator");
        assert!(panel.is_human_operator());
        assert!(!stdio.is_human_operator(), "stdio es agente, no operador real");
        assert!(!dev.is_human_operator(), "dev-bypass es agente, no operador real");
        assert!(!Principal::internal().is_human_operator());
        assert!(!atacante.is_human_operator());
        // Ni con auth_kind maestro disfrazado en contexto stdio/dev.
        let disfraz = Principal {
            role: Some("admin".into()),
            auth_kind: Some(AclAuthKind::MasterToken),
            bound_agent_id: None,
            principal_key: None,
            context: Some(AclContext::StdioLocalTrusted),
        };
        assert!(!disfraz.is_human_operator());
    }

    /// U-GUILD-RUTAS (rehacer 6-33): la puerta de rutas solo frena a
    /// invitado/remoto/restringido. El operador y sus agentes plenos
    /// (writer/admin/stdio/dev) leen fuera de la raiz como hoy; guest,
    /// reader, bypass publico y la ausencia de principal quedan
    /// restringidos, y el modo menor restringe a todo agente.
    /// Mutacion: invertir el tier (`>=` por `<`) o quitar la rama de
    /// operador pone este test en rojo.
    #[test]
    fn u_guild_rutas_veredicto_solo_restringe_a_invitado_y_restringidos() {
        let acl = acl();
        // Plenos: Jose (maestro/panel), su agente local stdio/dev y la
        // flota dada de alta con todo (writer/admin).
        for p in [
            principal("admin", AclAuthKind::MasterToken, None, "operator"),
            principal("admin", AclAuthKind::PanelSession, None, "operator"),
            principal("admin", AclAuthKind::DevBypass, None, "operator"),
            principal("writer", AclAuthKind::AgentToken, Some("deep"), "token:d"),
            principal("admin", AclAuthKind::AgentToken, Some("claude"), "token:c"),
            Principal::internal(),
            Principal {
                role: Some("admin".into()), auth_kind: None, bound_agent_id: None,
                principal_key: None, context: Some(AclContext::StdioLocalTrusted),
            },
        ] {
            assert!(!p.rutas_guild_restringidas(&acl, false), "{p:?} debe ser pleno");
        }
        // Restringidos: invitado, reader, OAuth sin rol pleno, bypass
        // publico y ausencia de principal (fail-closed en spawns).
        for p in [
            principal("guest", AclAuthKind::AgentToken, None, "token:g"),
            principal("guest", AclAuthKind::OAuthJwt, None, "token:o"),
            principal("reader", AclAuthKind::AgentToken, Some("lector"), "token:r"),
            principal("guest", AclAuthKind::PublicBypass, None, "public"),
            Principal {
                role: None, auth_kind: None, bound_agent_id: None,
                principal_key: None, context: None,
            },
        ] {
            assert!(p.rutas_guild_restringidas(&acl, false), "{p:?} debe restringirse");
        }
        // Reentrada de una guild: aunque su rol sea writer/admin, no hereda
        // la confianza plena (el llamante original pudo ser un restringido).
        for rol in ["writer", "admin"] {
            let guild = principal(rol, AclAuthKind::GuildToken, Some("coordinator"), "guild:c");
            assert!(guild.rutas_guild_restringidas(&acl, false), "{guild:?} debe restringirse");
        }
        // Modo menor: el agente pleno tambien queda restringido; el
        // operador humano no (el libera).
        let writer = principal("writer", AclAuthKind::AgentToken, Some("deep"), "token:d");
        assert!(writer.rutas_guild_restringidas(&acl, true));
        let maestro = principal("admin", AclAuthKind::MasterToken, None, "operator");
        assert!(!maestro.rutas_guild_restringidas(&acl, true));
    }

    /// El sello sobrescribe el `_meta` del llamante: un restringido no
    /// se declara pleno, y un pleno no queda restringido por un valor
    /// heredado. Mutacion: no insertar la clave pone este test en rojo.
    #[test]
    fn u_guild_rutas_sello_sobrescribe_el_meta_del_llamante() {
        let mut params = rmcp::model::CallToolRequestParams::new("file_read");
        let mut meta = rmcp::model::Meta::new();
        meta.0.insert(
            RUTAS_META_KEY.to_string(),
            serde_json::Value::String("pleno".to_string()),
        );
        params.meta = Some(meta);
        sellar_veredicto_rutas(&mut params, true);
        assert_eq!(
            params.meta.as_ref().unwrap().0.get(RUTAS_META_KEY),
            Some(&serde_json::Value::String("restringido".to_string()))
        );
        sellar_veredicto_rutas(&mut params, false);
        assert_eq!(
            params.meta.as_ref().unwrap().0.get(RUTAS_META_KEY),
            Some(&serde_json::Value::String("pleno".to_string()))
        );
        // Sin meta previo tambien sella (ninguna llamada sin veredicto).
        let mut params = rmcp::model::CallToolRequestParams::new("file_read");
        sellar_veredicto_rutas(&mut params, true);
        assert!(params.meta.is_some());
    }

    /// Los dos embudos de dispatch a guild sellan el veredicto: si una
    /// llamada llegara sin sello, el guild con credencial se restringe
    /// (fail-closed), pero el pleno perderia su paso libre. Mutacion:
    /// quitar la llamada de cualquiera de los dos embudos pone este
    /// test en rojo.
    #[test]
    fn u_guild_rutas_ambos_embudos_sellan_el_veredicto() {
        let guild_process = include_str!("../../../registry/guild_process.rs");
        let actor = include_str!("../../../registry/actor.rs");
        assert!(
            guild_process.contains("sellar_veredicto_rutas_actual(&mut params)"),
            "GuildProcess::call_tool_with_proxy debe sellar el veredicto"
        );
        assert!(
            actor.contains("sellar_veredicto_rutas_actual(&mut params)"),
            "RegistryActor::call_tool_as debe sellar el veredicto"
        );
    }

    #[test]
    fn flota_last_intent_ajeno_redactado_salvo_operador_o_interruptor() {
        let reader = principal("reader", AclAuthKind::AgentToken, Some("lector"), "token:r");
        let intent = Some("encargo privado de la victima".to_string());
        // Apagado por defecto: ajeno redactado, propio visible.
        assert_eq!(visible_last_intent(&reader, false, Some("victima"), &intent), None);
        assert_eq!(
            visible_last_intent(&reader, false, Some(" LECTOR "), &intent),
            intent
        );
        // Interruptor del operador encendido: flota visible en casa.
        assert_eq!(visible_last_intent(&reader, true, Some("victima"), &intent), intent);
        // Operador siempre.
        let op = Principal::internal();
        assert_eq!(visible_last_intent(&op, false, Some("victima"), &intent), intent);
        // Guest con el interruptor encendido sigue sin ver detalle ajeno.
        let guest = principal("guest", AclAuthKind::AgentToken, None, "token:g");
        assert!(!can_see_fleet_detail(&guest, true));
        assert_eq!(visible_last_intent(&guest, true, Some("victima"), &intent), None);
    }

    #[test]
    fn flota_resume_se_juzga_por_dueno_de_sesion_no_por_agent_id_declarado() {
        let writer = principal("writer", AclAuthKind::AgentToken, Some("lector"), "token:r");
        // Ataque revisión ciclo 2: sesión de la víctima + agent_id propio.
        assert!(!resume_target_allowed(
            &writer, false, Some(Some("victima")), Some("lector")
        ));
        // Sin agent_id tampoco, y sesión sin dueño no es reclamable.
        assert!(!resume_target_allowed(&writer, false, Some(Some("victima")), None));
        assert!(!resume_target_allowed(&writer, false, Some(None), Some("lector")));
        // Legítimo: su sesión (grafía variante incluida) y su contexto
        // sin sesión viva pasan sin fricción.
        assert!(resume_target_allowed(
            &writer, false, Some(Some(" LECTOR ")), None
        ));
        assert!(resume_target_allowed(&writer, false, None, Some("lector")));
        assert!(!resume_target_allowed(&writer, false, None, Some("victima")));
        // Operador e interruptor de flota (agente) ven/reanudan la flota.
        assert!(resume_target_allowed(
            &writer, true, Some(Some("victima")), Some("lector")
        ));
        assert!(resume_target_allowed(
            &Principal::internal(), false, Some(None), None
        ));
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
        // Hallazgo de deep2 (mutacion 1b del lote 101): quitar InternalTrusted de la
        // exclusion no ponia rojo nada. Contexto interno con credencial maestra
        // (no es el caso real, pero la exclusion es defensa en profundidad) y stdio.
        let mut interno = principal("admin", AclAuthKind::MasterToken, None, "token:i");
        interno.context = Some(AclContext::InternalTrusted);
        assert!(!interno.is_human_operator(), "contexto interno no es humano");
        let mut stdio = principal("admin", AclAuthKind::PanelSession, None, "token:s");
        stdio.context = Some(AclContext::StdioLocalTrusted);
        assert!(!stdio.is_human_operator(), "stdio local no es humano");
        // Revision oleada 5: la exencion de defensa es la misma
        // definicion de humano. Maestro/panel con binding de agente
        // pasa por la puerta; sin binding queda fuera (libera).
        // MUTACION: volver a eximir por auth_kind a secas pone esto rojo.
        for kind in [AclAuthKind::MasterToken, AclAuthKind::PanelSession] {
            assert!(!principal("admin", kind, None, "token:h").defense_gate_applies(),
                "humano real exento: {kind:?}");
            assert!(principal("admin", kind, Some("agente"), "token:h").defense_gate_applies(),
                "con binding no es humano ni exento: {kind:?}");
        }
        assert!(principal("admin", AclAuthKind::MasterTokenQuery, None, "token:q")
            .defense_gate_applies(), "maestro por query no exento");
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
