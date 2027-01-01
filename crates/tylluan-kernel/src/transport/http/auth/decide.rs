//! Oleada 1 / bloques 0.3 + 1.1: inventario total de superficies y
//! frontera única `decide()`.
//!
//! Antes de este módulo la misma petición se juzgaba en sitios distintos
//! con tablas distintas y resultados que divergían:
//! - REST: `ROUTE_CLASSES` + `route_gate_allows` (H-02) en el middleware.
//! - Tool kernel por MCP directo: `direct_tool_allowed` (logic.rs).
//! - Tool kernel interna / por intent / por `/api/v1/do`: un `match`
//!   inline en `handle_kernel_tool` (p. ej. `approve_action` era
//!   `Authenticated` ahí y writer+ en la puerta directa; `tylluan_graph`
//!   de escritura era reader en la puerta directa y writer dentro).
//! - Tool de guild: `guild_tool_call_allowed` / `guild_intent_allowed`.
//! - Prefijos deterministas de `tylluan_do`: `require_class` suelto por
//!   handler, sin inventario que obligara a clasificar un prefijo nuevo.
//! - Callback de guild (credencial D-34 contra REST): allowlist propia
//!   en el middleware.
//!
//! Ahora toda superficie se traduce a una [`CanonicalRequest`] y la
//! juzga la misma función pura [`decide`], fail-closed: superficie sin
//! clase en las tablas de este módulo = denegada, y los tests de
//! inventario parsean las fuentes reales (rutas, `kernel_tools()`,
//! brazos de despacho, prefijos, métodos MCP/A2A) y ponen CI en rojo
//! si aparece una superficie nueva sin fila en su tabla.
//!
//! Lo que `decide` NO juzga (sigue en su handler, porque depende del
//! recurso y no de la clase): propiedad de nodo/tarea/job, riesgo del
//! plan y autoaprobación en `approve_action`, firma de federación,
//! loopback de enroll, hooks y filtros de contenido. `decide` es la
//! puerta de clase/identidad/ACL; esas comprobaciones son la segunda
//! cerradura, nunca un sustituto de esta.

use super::principal::{
    canonical_agent_id, declared_identity_is_bound, guild_tool_is_write, MinClass, Principal,
};
use super::{acl_can_access, check_agent_id_tool_allowed, guild_route_allowed, route_class,
            route_gate_allows, AclAuthKind, RouteClass};
use crate::config::AclConfig;

/// Superficie canónica: las distintas puertas que nombran la misma
/// petición deben construir la misma variante (o variantes que
/// `decide` juzga con la misma clase, ver tests diferenciales M1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Surface {
    /// Ruta REST registrada (incluye callback de guild: la credencial
    /// de guild es un principal más, no una puerta distinta).
    Rest { method: String, path: String },
    /// Tool del kernel (soberana o de utilidad). `write` solo distingue
    /// la variante mutante de tools con doble clase (`tylluan_graph`).
    KernelTool { name: String, write: bool },
    /// Tool de una guild. `direct` = llamada por nombre sin pasar por
    /// `tylluan_do` (bash/filesystem directos exigen operador, A-06).
    GuildTool { guild: String, tool: String, direct: bool },
    /// Prefijo determinista de `tylluan_do` (`@coloquio`, `@bg:`…).
    /// `write` distingue la variante mutante cuando la hay.
    DoPrefix { name: String, write: bool },
    /// Método JSON-RPC del transporte MCP (tools/list, tasks/get…).
    /// `tools/call` no va aquí: se juzga como KernelTool/GuildTool.
    McpMethod { method: String },
    /// Método JSON-RPC A2A (message/send, tasks/get, tasks/cancel).
    A2aMethod { method: String },
}

impl Surface {
    pub fn rest(method: &str, path: &str) -> Self {
        Self::Rest { method: method.to_string(), path: path.to_string() }
    }
    pub fn kernel_tool(name: &str, write: bool) -> Self {
        Self::KernelTool { name: name.to_string(), write }
    }
    pub fn guild_tool(guild: &str, tool: &str, direct: bool) -> Self {
        Self::GuildTool { guild: guild.to_string(), tool: tool.to_string(), direct }
    }
    pub fn do_prefix(name: &str, write: bool) -> Self {
        Self::DoPrefix { name: name.to_string(), write }
    }
}

/// Petición canónica: principal derivado de la credencial (nunca del
/// payload), superficie, identidad declarada en el payload e identidad
/// efectiva ya resuelta por la frontera (binding > declarada libre >
/// canónica de la credencial; ver `Principal::effective_agent_id`).
#[derive(Debug, Clone)]
pub struct CanonicalRequest {
    pub principal: Principal,
    pub surface: Surface,
    pub declared_agent_id: Option<String>,
    pub effective_agent_id: String,
}

impl CanonicalRequest {
    pub fn new(principal: Principal, surface: Surface, declared_agent_id: Option<String>) -> Self {
        // B11: la frontera canonicaliza ANTES de comparar; decide nunca
        // ve la grafía cruda declarada.
        let declared_agent_id = declared_agent_id
            .as_deref()
            .and_then(canonical_agent_id);
        let effective_agent_id = principal.effective_agent_id(declared_agent_id.as_deref());
        Self { principal, surface, declared_agent_id, effective_agent_id }
    }

    /// Para fronteras que ya resolvieron la identidad efectiva y no
    /// conservan la declarada (despacho a guild tras forzar identidad):
    /// sin declarada no hay suplantación que juzgar aquí; la juzgó la
    /// frontera que capturó el payload.
    pub fn with_effective(principal: Principal, surface: Surface, effective_agent_id: String) -> Self {
        let effective_agent_id = canonical_agent_id(&effective_agent_id)
            .unwrap_or(effective_agent_id);
        Self { principal, surface, declared_agent_id: None, effective_agent_id }
    }
}

/// Motivo de denegación, estable para tests y auditoría. El mensaje
/// para el llamante lo construye la frontera a partir de esto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyReason {
    /// Sin contexto de autorización instalado (A-01).
    NoContext,
    /// Superficie sin clase en el inventario: deny-by-default.
    Unclassified,
    /// La clase mínima de la superficie no se alcanza.
    InsufficientClass { min: MinClass },
    /// Credencial de guild fuera de su allowlist mínima (A-07).
    GuildScope,
    /// El rol no tiene acceso a esa guild.
    GuildAcl,
    /// Rol de solo lectura llamando a una tool que escribe (A-06).
    ReadOnlyWriteTool,
    /// bash/filesystem por llamada directa sin clase operador (A-06).
    DirectGuildOperatorOnly,
    /// Permisos por agente (`denied_tools` / scope read-only).
    AgentToolDenied(String),
    /// Declarar una identidad vinculada a otra credencial (H-35).
    Impersonation(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(DenyReason),
    /// Oleada 5-C (modo menor): superficie peligrosa/irreversible para
    /// un agente sin sandbox estricto real. No es un denegar seco: la
    /// puerta real la convierte en plan pendiente de aprobacion del
    /// operador (guild) o la rechaza en llano nombrando al operador
    /// (kernel/REST/prefijo). Nunca ejecucion directa.
    RequireApproval(&'static str),
}

/// Oleada 5-C: contexto de modo menor para `decide_with_minor`. La
/// puerta real aporta lo que la superficie no sabe: si el modo esta
/// encendido, si la guild corre en sandbox estricto real y si la tool
/// declara riesgo alto o medio (A-2: Medium tambien para).
#[derive(Debug, Clone, Copy, Default)]
pub struct MinorGate {
    pub enabled: bool,
    pub sandbox_strict_real: bool,
    pub risk_high: bool,
    pub risk_medium: bool,
}

impl Decision {
    pub fn allowed(&self) -> bool {
        matches!(self, Decision::Allow)
    }
}

// ── Inventario 0.3: tablas de clase por superficie ───────────────────
//
// REST vive en `ROUTE_CLASSES` (auth.rs, H-02). El resto vive aquí.
// Añadir una superficie sin su fila la deja denegada en runtime y pone
// rojo el test de inventario correspondiente: clasificar es obligatorio.

/// Clase mínima de cada tool del kernel: (nombre, clase lectura,
/// clase escritura si difiere). Debe cubrir exactamente
/// `TylluanServer::kernel_tools()` más `nodo_status` (subtool de
/// `tylluan_do`, no tool anunciada). Las 13 tools anunciadas sin brazo
/// de despacho que había antes (memory_write, agent_send_mail…) se
/// retiraron de `kernel_tools()` en este bloque: anunciaban una
/// superficie que siempre devolvía "Unknown kernel tool".
pub const KERNEL_TOOL_CLASSES: &[(&str, MinClass, Option<MinClass>)] = &[
    ("tylluan_do", MinClass::Authenticated, None),
    ("tylluan_remember", MinClass::AgentWrite, None),
    ("tylluan_recall", MinClass::AgentRead, None),
    ("tylluan_think", MinClass::AgentRead, None),
    ("tylluan_graph", MinClass::AgentRead, Some(MinClass::AgentWrite)),
    ("tylluan_ingest", MinClass::AgentWrite, None),
    ("vault_list", MinClass::AgentRead, None),
    ("vault_search", MinClass::AgentRead, None),
    ("vault_read", MinClass::AgentRead, None),
    ("tylluan_sandbox", MinClass::AgentWrite, None),
    ("health", MinClass::AgentRead, None),
    ("list_available_guilds", MinClass::AgentRead, None),
    ("request_guild", MinClass::Operator, None),
    ("unload_guild", MinClass::Operator, None),
    ("doctor_diagnose", MinClass::AgentRead, None),
    ("doctor_repair", MinClass::Operator, None),
    ("list_pending_actions", MinClass::Operator, None),
    // Writer+ entra y la compuerta interna decide (grant solo
    // operador, plan de par solo riesgo bajo, sin autoaprobación).
    // Antes el match interno decía Authenticated y la puerta directa
    // writer+: la divergencia se cierra por el lado estricto (A-02).
    ("approve_action", MinClass::AgentWrite, None),
    ("ponder", MinClass::AgentWrite, None),
    ("agent_get_persona", MinClass::AgentRead, None),
    ("agent_set_persona", MinClass::AgentWrite, None),
    ("agent_bootstrap", MinClass::AgentRead, None),
    ("undo_last_action", MinClass::AgentWrite, None),
    ("whoami", MinClass::AgentRead, None),
    ("register_identity", MinClass::AgentWrite, None),
    ("nodo_status", MinClass::AgentRead, None),
];

/// Clase mínima de cada prefijo determinista de `tylluan_do`:
/// (nombre, clase lectura, clase escritura si difiere). Los prefijos
/// que despachan a una tool kernel (whoami, health, approve…) no van
/// aquí: se juzgan como KernelTool. `forget`/`correct` exigen además
/// propiedad del nodo en su handler (segunda cerradura).
pub const DO_PREFIX_CLASSES: &[(&str, MinClass, Option<MinClass>)] = &[
    ("nodo", MinClass::AgentRead, Some(MinClass::AgentWrite)),
    ("sentinel", MinClass::AgentRead, None),
    ("inference_points", MinClass::AgentRead, None),
    ("llama_status", MinClass::AgentRead, None),
    ("coloquio", MinClass::AgentRead, Some(MinClass::AgentWrite)),
    ("explore", MinClass::AgentRead, None),
    ("record_experience", MinClass::AgentWrite, None),
    ("skill", MinClass::AgentRead, Some(MinClass::Operator)),
    ("repo_import", MinClass::Operator, None),
    ("forget", MinClass::AgentWrite, None),
    ("correct", MinClass::AgentWrite, None),
    // Encolar exige reader+ aquí y la ACL de guild/tool del intent
    // dentro (misma autorización que ejecutar ahora, A-03).
    ("bg", MinClass::AgentRead, None),
    ("job", MinClass::AgentRead, None),
    // @agent despacha a agentes A2A externos: además manda la ACL de
    // la guild "a2a" en su handler (GuildTool).
    ("agent", MinClass::AgentWrite, None),
];

/// Clase mínima de cada método JSON-RPC MCP que no es `tools/call`.
pub const MCP_METHOD_CLASSES: &[(&str, MinClass)] = &[
    ("initialize", MinClass::Authenticated),
    ("ping", MinClass::Authenticated),
    ("notifications/initialized", MinClass::Authenticated),
    ("tools/list", MinClass::Authenticated),
    ("prompts/list", MinClass::Authenticated),
    ("prompts/get", MinClass::Authenticated),
    ("resources/list", MinClass::Authenticated),
    ("resources/read", MinClass::Authenticated),
    ("server/discover", MinClass::Authenticated),
    ("tasks/get", MinClass::AgentRead),
    ("tasks/update", MinClass::AgentWrite),
    ("tasks/cancel", MinClass::AgentWrite),
];

/// Clase mínima de cada método A2A: la misma que su ruta
/// `POST /a2a` (AgentWrite en ROUTE_CLASSES).
pub const A2A_METHOD_CLASSES: &[(&str, MinClass)] = &[
    ("message/send", MinClass::AgentWrite),
    ("message/stream", MinClass::AgentWrite),
    ("tasks/get", MinClass::AgentWrite),
    ("tasks/cancel", MinClass::AgentWrite),
];

fn class_of(table: &[(&str, MinClass, Option<MinClass>)], name: &str, write: bool) -> Option<MinClass> {
    table.iter().find(|(n, _, _)| *n == name).map(|(_, read, write_class)| {
        if write { write_class.unwrap_or(*read) } else { *read }
    })
}

/// Clase mínima declarada de una superficie, si el inventario la
/// conoce. `None` = sin clasificar (denegar). Para REST devuelve la
/// equivalencia de su `RouteClass` (`Public` no tiene MinClass: se
/// representa como `None` aquí y `decide` lo trata aparte).
pub fn surface_min_class(surface: &Surface) -> Option<MinClass> {
    match surface {
        Surface::Rest { method, path } => match route_class(method, path) {
            Some(RouteClass::Authenticated) => Some(MinClass::Authenticated),
            Some(RouteClass::AgentRead) => Some(MinClass::AgentRead),
            Some(RouteClass::AgentWrite) => Some(MinClass::AgentWrite),
            Some(RouteClass::Operator) | Some(RouteClass::HumanOperator) => {
                Some(MinClass::Operator)
            }
            Some(RouteClass::Public) | None => None,
        },
        Surface::KernelTool { name, write } => class_of(KERNEL_TOOL_CLASSES, name, *write),
        Surface::DoPrefix { name, write } => class_of(DO_PREFIX_CLASSES, name, *write),
        Surface::McpMethod { method } => MCP_METHOD_CLASSES
            .iter()
            .find(|(n, _)| *n == method)
            .map(|(_, c)| *c),
        Surface::A2aMethod { method } => A2A_METHOD_CLASSES
            .iter()
            .find(|(n, _)| *n == method)
            .map(|(_, c)| *c),
        // Una tool de guild no tiene clase fija: manda la ACL por
        // guild del rol + lectura/escritura (ver decide).
        Surface::GuildTool { .. } => None,
    }
}

/// La frontera única sin modo menor (defecto historico exacto).
pub fn decide(req: &CanonicalRequest, acl: &AclConfig) -> Decision {
    decide_with_minor(req, acl, MinorGate::default())
}

/// La frontera única. Función pura: misma petición canónica + misma
/// ACL (+ mismo contexto de modo menor) ⇒ misma decisión, sin estado,
/// sin reloj, sin red. Fail-closed en ausencia de contexto y en
/// superficie sin clasificar. Con modo menor encendido, un agente
/// (nunca el operador humano maestro/panel; el stdio y el dev-bypass
/// son agentes) no ejecuta directo lo peligroso/irreversible: sandbox
/// estricto real o aprobacion del operador.
pub fn decide_with_minor(req: &CanonicalRequest, acl: &AclConfig, minor: MinorGate) -> Decision {
    let base = decide_base(req, acl);
    if base != Decision::Allow || !minor.enabled {
        return base;
    }
    if !req.principal.defense_gate_applies() {
        return Decision::Allow;
    }
    use crate::security::minor_mode;
    let danger: Option<&'static str> = match &req.surface {
        Surface::GuildTool { guild, tool, .. } => {
            minor_mode::guild_tool_danger(guild, tool, minor.risk_high, minor.risk_medium)
        }
        Surface::KernelTool { name, .. } => minor_mode::kernel_tool_danger(name),
        Surface::DoPrefix { name, write } => minor_mode::do_prefix_danger(name, *write),
        Surface::A2aMethod { method } => match method.as_str() {
            "message/send" | "message/stream" => {
                Some("despachar a un agente externo (salida a la red)")
            }
            _ => None,
        },
        Surface::McpMethod { .. } => None,
        Surface::Rest { method, path } => {
            // Ruta directa de guild: se juzga como su tool (la puerta
            // REST la convierte en plan; aqui solo se clasifica).
            let parts: Vec<&str> = path.split('/').collect();
            if parts.len() == 7
                && parts[1] == "api"
                && parts[2] == "v1"
                && parts[3] == "guilds"
                && (parts[5] == "tools" || parts[5] == "call")
            {
                minor_mode::guild_tool_danger(parts[4], parts[6], minor.risk_high, minor.risk_medium)
            } else {
                minor_mode::rest_danger(method, path)
            }
        }
    };
    match danger {
        None => Decision::Allow,
        Some(_) if minor.sandbox_strict_real => Decision::Allow,
        Some(reason) => Decision::RequireApproval(reason),
    }
}

fn decide_base(req: &CanonicalRequest, acl: &AclConfig) -> Decision {
    let principal = &req.principal;

    // REST pública es la única superficie que no exige principal:
    // su handler lleva auth propia (federación, OAuth, enroll
    // loopback) o no sirve datos (health, discovery).
    if let Surface::Rest { method, path } = &req.surface
        && route_class(method, path) == Some(RouteClass::Public)
    {
        return Decision::Allow;
    }

    if !principal.is_present() {
        return Decision::Deny(DenyReason::NoContext);
    }

    // H-35: identidad nunca del payload. Una credencial sin binding y
    // sin clase operador no puede declarar ser un agente con
    // credencial propia vinculada (o permisos por agente declarados).
    if principal.bound_agent_id.is_none()
        && !principal.is_operator()
        && let Some(declared) = req.declared_agent_id.as_deref()
        && declared != "anonymous"
        && declared_identity_is_bound(declared, acl)
    {
        return Decision::Deny(DenyReason::Impersonation(declared.to_string()));
    }

    // 5.4: un invitado solo alcanza su canal; cualquier otra superficie
    // (memoria, herramientas, MCP, otros canales) queda denegada.
    if let Some(channel) = principal.role.as_deref().and_then(super::guest_channel_of) {
        return match &req.surface {
            Surface::Rest { method, path }
                if super::guest_route_allowed(channel, method, path) =>
            {
                Decision::Allow
            }
            _ => Decision::Deny(DenyReason::InsufficientClass { min: MinClass::Operator }),
        };
    }

    match &req.surface {
        Surface::Rest { method, path } => {
            let Some(class) = route_class(method, path) else {
                return Decision::Deny(DenyReason::Unclassified);
            };
            // Oleada 5-G (residual A-1): las rutas de operador humano
            // exigen `is_human_operator()` con contexto incluido:
            // dev-bypass y stdio (clase operador para ACL, agentes en
            // realidad) denegados, y ni una credencial de guild con
            // scope ampliado por el operador las alcanza.
            if class == RouteClass::HumanOperator {
                return if principal.is_human_operator() {
                    Decision::Allow
                } else {
                    Decision::Deny(DenyReason::InsufficientClass {
                        min: MinClass::Operator,
                    })
                };
            }
            // A-07: la credencial de guild solo alcanza su allowlist
            // mínima, sea cual sea la clase de la ruta (la excepción
            // auditada D-34 ya está en la allowlist).
            if principal.auth_kind == Some(AclAuthKind::GuildToken) {
                let guild = principal.guild_name().unwrap_or_default();
                return if guild_route_allowed(guild, method, path, acl) {
                    Decision::Allow
                } else {
                    Decision::Deny(DenyReason::GuildScope)
                };
            }
            if route_gate_allows(class, principal.auth_kind, principal.role.as_deref(), acl) {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::InsufficientClass {
                    min: surface_min_class(&req.surface).unwrap_or(MinClass::Operator),
                })
            }
        }
        Surface::KernelTool { name, write } => {
            let Some(min) = class_of(KERNEL_TOOL_CLASSES, name, *write) else {
                return Decision::Deny(DenyReason::Unclassified);
            };
            if !min.allows(principal, acl) {
                return Decision::Deny(DenyReason::InsufficientClass { min });
            }
            if let Some(msg) =
                check_agent_id_tool_allowed(&req.effective_agent_id, name, acl)
            {
                return Decision::Deny(DenyReason::AgentToolDenied(msg));
            }
            Decision::Allow
        }
        Surface::GuildTool { guild, tool, direct } => {
            // Tool sin guild conocida: no es superficie clasificada.
            // El rol admin no la convierte en guild (antes
            // acl_can_access(admin, "") dejaba pasar lo desconocido).
            if guild.is_empty() && !principal.is_operator() {
                return Decision::Deny(DenyReason::Unclassified);
            }
            if *direct && matches!(guild.as_str(), "bash" | "filesystem") && !principal.is_operator() {
                return Decision::Deny(DenyReason::DirectGuildOperatorOnly);
            }
            if !principal.is_operator() {
                let role = principal.role.as_deref().unwrap_or("guest");
                if !acl_can_access(role, guild, acl) {
                    return Decision::Deny(DenyReason::GuildAcl);
                }
                if principal.tier(acl) < super::RoleTier::Writer && guild_tool_is_write(tool) {
                    return Decision::Deny(DenyReason::ReadOnlyWriteTool);
                }
            }
            if let Some(msg) =
                check_agent_id_tool_allowed(&req.effective_agent_id, tool, acl)
            {
                return Decision::Deny(DenyReason::AgentToolDenied(msg));
            }
            Decision::Allow
        }
        Surface::DoPrefix { name, write } => {
            let Some(min) = class_of(DO_PREFIX_CLASSES, name, *write) else {
                return Decision::Deny(DenyReason::Unclassified);
            };
            if min.allows(principal, acl) {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::InsufficientClass { min })
            }
        }
        Surface::McpMethod { method } => {
            let Some(min) = MCP_METHOD_CLASSES.iter().find(|(n, _)| n == method).map(|(_, c)| *c)
            else {
                return Decision::Deny(DenyReason::Unclassified);
            };
            if min.allows(principal, acl) {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::InsufficientClass { min })
            }
        }
        Surface::A2aMethod { method } => {
            let Some(min) = A2A_METHOD_CLASSES.iter().find(|(n, _)| n == method).map(|(_, c)| *c)
            else {
                return Decision::Deny(DenyReason::Unclassified);
            };
            if min.allows(principal, acl) {
                Decision::Allow
            } else {
                Decision::Deny(DenyReason::InsufficientClass { min })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::http::auth::{AclContext, ROUTE_CLASSES};

    fn acl() -> AclConfig {
        let mut acl = AclConfig::default();
        acl.roles.insert("guest".into(), vec![]);
        acl.roles.insert("reader".into(), vec!["knowledge".into(), "coloquio".into(), "a2a".into()]);
        acl.roles.insert(
            "writer".into(),
            vec!["knowledge".into(), "coloquio".into(), "filesystem".into(), "bash".into(), "a2a".into()],
        );
        acl.roles.insert("admin".into(), vec!["*".into()]);
        acl.token_agent_bindings.insert("sha256:x".into(), "victima".into());
        acl
    }

    fn principal(role: &str, kind: AclAuthKind, bound: Option<&str>) -> Principal {
        Principal {
            role: Some(role.to_string()),
            auth_kind: Some(kind),
            bound_agent_id: bound.map(str::to_string),
            principal_key: Some(format!("token:{role}")),
            context: Some(AclContext::HttpAuthenticated { role: role.to_string() }),
        }
    }

    fn operator() -> Principal {
        principal("admin", AclAuthKind::MasterToken, None)
    }

    /// Principal AUSENTE (is_present() == false): el hueco real que
    /// cubre U-TEST-NOCONTEXT (T7811). Ni rol, ni kind, ni contexto.
    fn ausente() -> Principal {
        Principal {
            role: None,
            auth_kind: None,
            bound_agent_id: None,
            principal_key: None,
            context: None,
        }
    }

    fn req(p: Principal, s: Surface) -> CanonicalRequest {
        CanonicalRequest::new(p, s, None)
    }

    // ── Inventario 0.3 ───────────────────────────────────────────────

    /// B11: declarar la identidad vinculada con espacios/tabs/
    /// mayúsculas/confusable se deniega igual que la grafía exacta;
    /// el legítimo (su propio binding o un nombre libre) pasa.
    #[test]
    fn b11_suplantacion_por_grafia_denegada_en_decide() {
        let acl = acl();
        let atacante = principal("writer", AclAuthKind::AgentToken, None);
        for grafia in [" victima ", "\tVICTIMA\n", "victim\u{0430}", "vic tima"] {
            let decision = decide(
                &CanonicalRequest::new(
                    atacante.clone(),
                    Surface::kernel_tool("tylluan_remember", false),
                    Some(grafia.to_string()),
                ),
                &acl,
            );
            assert!(
                matches!(decision, Decision::Deny(DenyReason::Impersonation(_))),
                "{grafia:?} -> {decision:?}"
            );
        }
        // Legítimo: la propia víctima con su binding, y un nombre libre.
        let victima = principal("writer", AclAuthKind::AgentToken, Some("victima"));
        assert!(decide(
            &CanonicalRequest::new(
                victima,
                Surface::kernel_tool("tylluan_remember", false),
                Some(" victima ".to_string()),
            ),
            &acl,
        )
        .allowed());
        let libre = CanonicalRequest::new(
            atacante,
            Surface::kernel_tool("tylluan_remember", false),
            Some(" Agente Libre ".to_string()),
        );
        assert_eq!(libre.effective_agent_id, "agentelibre");
        assert!(decide(&libre, &acl).allowed());
    }

    /// Oleada 5-G (residual A-1) ataque+legitimo: las rutas nuevas
    /// de operador (liberar contencion/cuarentena, ack, heal
    /// apply/rollback, webhook test, guardian-export) exigen
    /// operador REAL humano. Dev-bypass y stdio son clase operador
    /// para ACL pero agentes: denegados tambien disfrazados con
    /// auth_kind maestro. Maestro y panel pasan. La lectura de
    /// incidentes sigue clase operador (dev la alcanza): no se
    /// ensancha ni se estrecha fuera de lo nombrado.
    #[test]
    fn g_rutas_operador_humano_dev_y_stdio_denegados() {
        let acl = acl();
        let rutas = [
            ("POST", "/api/v1/security/defense/release"),
            ("POST", "/api/v1/security/defense/quarantine/lift"),
            ("POST", "/api/v1/security/defense/alerts/ack"),
            ("POST", "/api/v1/security/guardian-heal/apply"),
            ("POST", "/api/v1/security/guardian-heal/rollback"),
            ("POST", "/api/v1/security/defense/webhook/test"),
            ("GET", "/api/v1/security/guardian-export"),
            ("POST", "/api/v1/security/guardian-export/verify"),
        ];
        let dev = principal("admin", AclAuthKind::DevBypass, None);
        let stdio = Principal {
            role: Some("admin".into()),
            auth_kind: None,
            bound_agent_id: None,
            principal_key: None,
            context: Some(crate::transport::http::auth::AclContext::StdioLocalTrusted),
        };
        let stdio_disfraz = Principal {
            auth_kind: Some(AclAuthKind::MasterToken),
            ..stdio.clone()
        };
        let dev_disfraz = Principal {
            role: Some("admin".into()),
            auth_kind: Some(AclAuthKind::PanelSession),
            bound_agent_id: None,
            principal_key: None,
            context: Some(crate::transport::http::auth::AclContext::DevBypass),
        };
        for (m, path) in rutas {
            assert!(crate::transport::http::auth::human_operator_required(m, path), "{m} {path}");
            assert!(crate::transport::http::auth::operator_class_required(m, path), "{m} {path}");
            for atacante in [&dev, &stdio, &stdio_disfraz, &dev_disfraz] {
                assert!(
                    !decide(&req(atacante.clone(), Surface::rest(m, path)), &acl).allowed(),
                    "{m} {path} debe denegar a {atacante:?}"
                );
            }
            for humano in [
                principal("admin", AclAuthKind::MasterToken, None),
                principal("admin", AclAuthKind::PanelSession, None),
            ] {
                assert!(
                    decide(&req(humano, Surface::rest(m, path)), &acl).allowed(),
                    "{m} {path} debe dejar pasar al operador humano"
                );
            }
        }
        // Fuera de lo nombrado no cambia: incidentes (lectura) sigue
        // clase operador y el dev-bypass la alcanza.
        assert!(!crate::transport::http::auth::human_operator_required(
            "GET", "/api/v1/security/defense/incidents"));
        assert!(decide(
            &req(dev, Surface::rest("GET", "/api/v1/security/defense/incidents")),
            &acl,
        )
        .allowed());
        // La puerta por credencial sola tambien deniega dev/query.
        assert!(!crate::transport::http::auth::human_operator_gate_allows(Some(AclAuthKind::DevBypass)));
        assert!(!crate::transport::http::auth::human_operator_gate_allows(Some(AclAuthKind::MasterTokenQuery)));
        assert!(crate::transport::http::auth::human_operator_gate_allows(Some(AclAuthKind::MasterToken)));
        assert!(crate::transport::http::auth::human_operator_gate_allows(Some(AclAuthKind::PanelSession)));
    }

    /// Toda tool anunciada tiene clase y brazo de despacho; toda fila
    /// de la tabla es una tool anunciada (o nodo_status) con despacho.
    /// Una tool nueva sin clase, o anunciada sin despacho, pone esto
    /// en rojo.
    #[test]
    fn inventario_kernel_tools_clasificadas_y_con_despacho() {
        let announced: Vec<String> = crate::transport::server::TylluanServer::kernel_tools()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let handlers = include_str!("../../server/handlers.rs");
        // Brazos del match de despacho: `            "nombre" =>`
        let dispatched: Vec<&str> = handlers
            .lines()
            .filter_map(|l| {
                let l = l.strip_prefix("            \"")?;
                let (name, rest) = l.split_once('"')?;
                rest.trim_start().starts_with("=>").then_some(name)
            })
            .collect();
        let mut problems = Vec::new();
        for name in &announced {
            if class_of(KERNEL_TOOL_CLASSES, name, false).is_none() {
                problems.push(format!("{name}: anunciada sin clase"));
            }
            if !dispatched.contains(&name.as_str()) {
                problems.push(format!("{name}: anunciada sin brazo de despacho"));
            }
        }
        for (name, _, _) in KERNEL_TOOL_CLASSES {
            if *name != "nodo_status" && !announced.iter().any(|a| a == name) {
                problems.push(format!("{name}: en la tabla pero no anunciada"));
            }
            if *name != "nodo_status" && !dispatched.contains(name) {
                problems.push(format!("{name}: en la tabla pero sin despacho"));
            }
        }
        assert!(problems.is_empty(), "inventario kernel tools:\n{}", problems.join("\n"));
        assert!(announced.len() >= 21, "parser sanity: {} tools", announced.len());
    }

    /// Todo prefijo juzgado con `Surface::do_prefix("…")` en las
    /// fuentes está en la tabla, y toda fila de la tabla se usa.
    #[test]
    fn inventario_prefijos_do_clasificados() {
        const SOURCES: [&str; 7] = [
            include_str!("../../server/handler_do/mod.rs"),
            include_str!("../../server/handler_do/a2a.rs"),
            include_str!("../../server/handler_do/skill.rs"),
            include_str!("../../server/handler_do/repo_import.rs"),
            include_str!("../../server/handler_do/forget.rs"),
            include_str!("../../server/handler_do/correct.rs"),
            include_str!("../../server/background_jobs.rs"),
        ];
        let mut used: Vec<String> = Vec::new();
        for src in SOURCES {
            let mut rest = src;
            while let Some(pos) = rest.find("do_prefix(\"") {
                rest = &rest[pos + 11..];
                if let Some(end) = rest.find('"') {
                    used.push(rest[..end].to_string());
                }
            }
        }
        let mut problems = Vec::new();
        for name in &used {
            if class_of(DO_PREFIX_CLASSES, name, false).is_none() {
                problems.push(format!("@{name}: prefijo sin clase"));
            }
        }
        for (name, _, _) in DO_PREFIX_CLASSES {
            if !used.iter().any(|u| u == name) {
                problems.push(format!("@{name}: en la tabla pero ningún handler lo juzga"));
            }
        }
        assert!(problems.is_empty(), "inventario prefijos:\n{}", problems.join("\n"));
        assert!(used.len() >= 14, "parser sanity: {} prefijos juzgados", used.len());
    }

    /// Todo método MCP despachado en mcp.rs está clasificado (o es
    /// tools/call, que se juzga como tool) y viceversa.
    #[test]
    fn inventario_metodos_mcp_clasificados() {
        let src = include_str!("../api_v1/mcp.rs");
        let mut dispatched: Vec<String> = Vec::new();
        for line in src.lines() {
            // Brazos del match de métodos: `"a/b" =>` o
            // `"a/b" | "c/d" =>` en una línea.
            let l = line.trim();
            if l.starts_with('"') && l.contains("=>") {
                for (i, part) in l.split('"').enumerate() {
                    if i % 2 == 1
                        && (part.contains('/') || part == "ping" || part == "initialize")
                    {
                        dispatched.push(part.to_string());
                    }
                }
            }
        }
        let mut problems = Vec::new();
        for name in &dispatched {
            if name != "tools/call" && !MCP_METHOD_CLASSES.iter().any(|(n, _)| n == name) {
                problems.push(format!("{name}: método MCP sin clase"));
            }
        }
        for (name, _) in MCP_METHOD_CLASSES {
            if !dispatched.iter().any(|d| d == name) {
                problems.push(format!("{name}: en la tabla pero no despachado"));
            }
        }
        assert!(problems.is_empty(), "inventario MCP:\n{}", problems.join("\n"));
        assert!(dispatched.len() >= 10, "parser sanity: {dispatched:?}");
    }

    /// Todo método A2A despachado está clasificado y viceversa.
    #[test]
    fn inventario_metodos_a2a_clasificados() {
        let src = include_str!("../a2a.rs");
        let mut problems = Vec::new();
        for (name, _) in A2A_METHOD_CLASSES {
            if !src.contains(&format!("\"{name}\" =>")) {
                problems.push(format!("{name}: en la tabla pero no despachado en a2a.rs"));
            }
        }
        // Métodos del match de a2a_jsonrpc_handler: líneas `"x/y" =>`
        // dentro de la zona del handler (antes de los tests).
        let handler_zone = src.split("#[cfg(test)]").next().unwrap_or(src);
        for line in handler_zone.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix('"')
                && let Some((name, tail)) = rest.split_once('"')
                && tail.trim_start().starts_with("=>")
                && name.contains('/')
                && !A2A_METHOD_CLASSES.iter().any(|(n, _)| *n == name)
            {
                problems.push(format!("{name}: método A2A sin clase"));
            }
        }
        assert!(problems.is_empty(), "inventario A2A:\n{}", problems.join("\n"));
    }

    /// Superficie sin clase = denegada para todos, incluido operador:
    /// clasificar es obligatorio antes de servir.
    #[test]
    fn sin_clase_deniega_incluso_al_operador() {
        let acl = acl();
        for surface in [
            Surface::kernel_tool("tool_inventada", false),
            Surface::do_prefix("prefijo_inventado", false),
            Surface::McpMethod { method: "metodo/inventado".into() },
            Surface::A2aMethod { method: "metodo/inventado".into() },
            Surface::rest("GET", "/api/v1/ruta-inventada"),
            Surface::rest("POST", "/api/v1/admin/inventada"),
        ] {
            // /api/v1/admin/* cae en la red legacy de operador: es la
            // única excepción documentada (nunca a clase menor).
            let d = decide(&req(operator(), surface.clone()), &acl);
            if surface == Surface::rest("POST", "/api/v1/admin/inventada") {
                assert!(d.allowed(), "red legacy operador: {surface:?}");
            } else {
                assert_eq!(d, Decision::Deny(DenyReason::Unclassified), "{surface:?}");
            }
            assert!(!decide(&req(principal("writer", AclAuthKind::AgentToken, None), surface), &acl).allowed());
        }
    }

    // ── Diferenciales M1: misma petición ⇒ misma decisión ───────────

    /// Generador determinista (xorshift64) con semilla fija: miles de
    /// casos reproducibles sin dependencias nuevas.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
            &xs[(self.next() % xs.len() as u64) as usize]
        }
    }

    fn principals() -> Vec<Principal> {
        vec![
            principal("guest", AclAuthKind::OAuthJwt, None),
            principal("guest", AclAuthKind::AgentToken, None),
            principal("reader", AclAuthKind::AgentToken, Some("r1")),
            principal("reader", AclAuthKind::OAuthJwt, None),
            principal("writer", AclAuthKind::AgentToken, Some("w1")),
            principal("admin", AclAuthKind::AgentToken, Some("fleet-admin")),
            operator(),
            principal("admin", AclAuthKind::MasterTokenQuery, None),
            principal("writer", AclAuthKind::GuildToken, Some("guild:coloquio")),
            principal("guest", AclAuthKind::GuildToken, Some("guild:bash")),
            principal("guest", AclAuthKind::PublicBypass, None),
            Principal { role: None, auth_kind: None, bound_agent_id: None, principal_key: None, context: None },
            Principal::internal(),
        ]
    }

    /// M1: decide es pura y determinista — la misma petición canónica
    /// repetida miles de veces da siempre la misma decisión, y el
    /// orden de evaluación no importa.
    #[test]
    fn m1_misma_peticion_misma_decision_miles_de_casos() {
        let acl = acl();
        let principals = principals();
        let mut surfaces: Vec<Surface> = Vec::new();
        for (m, p, _) in ROUTE_CLASSES {
            surfaces.push(Surface::rest(m, p));
        }
        for (name, _, _) in KERNEL_TOOL_CLASSES {
            surfaces.push(Surface::kernel_tool(name, false));
            surfaces.push(Surface::kernel_tool(name, true));
        }
        for (name, _, _) in DO_PREFIX_CLASSES {
            surfaces.push(Surface::do_prefix(name, false));
            surfaces.push(Surface::do_prefix(name, true));
        }
        for guild in ["bash", "filesystem", "coloquio", "knowledge", "docker"] {
            for tool in ["read_channel", "post_to_channel", "bash_execute", "herramienta_rara"] {
                surfaces.push(Surface::guild_tool(guild, tool, true));
                surfaces.push(Surface::guild_tool(guild, tool, false));
            }
        }
        let declared = [None, Some("victima".to_string()), Some("libre".to_string()), Some("anonymous".to_string())];
        let mut rng = Rng(0x7e57_1a11_2026_1216);
        let mut cases = 0usize;
        let mut allows = 0usize;
        for _ in 0..20_000 {
            let p = rng.pick(&principals).clone();
            let s = rng.pick(&surfaces).clone();
            let d = rng.pick(&declared).clone();
            let request = CanonicalRequest::new(p, s, d);
            let first = decide(&request, &acl);
            for _ in 0..3 {
                assert_eq!(decide(&request, &acl), first, "no determinista: {request:?}");
            }
            cases += 1;
            allows += first.allowed() as usize;
        }
        assert_eq!(cases, 20_000);
        assert!(allows > 0 && allows < cases, "mezcla sana allow/deny: {allows}/{cases}");
    }

    /// M1 entre puertas: la misma capacidad nombrada por REST, por
    /// tool kernel y por prefijo recibe la misma decisión para cada
    /// principal. Pares equivalentes con su clase compartida.
    #[test]
    fn m1_puertas_equivalentes_misma_decision() {
        let acl = acl();
        // (superficie A, superficie B) equivalentes en clase.
        let pairs: Vec<(Surface, Surface)> = vec![
            // Aprobar: REST operador es MÁS estricto que la tool
            // (writer+ par riesgo bajo); no son equivalentes y no van.
            (Surface::rest("POST", "/api/v1/memory/write"), Surface::kernel_tool("tylluan_remember", false)),
            (Surface::rest("GET", "/api/v1/memory/search"), Surface::kernel_tool("tylluan_recall", false)),
            (Surface::rest("POST", "/api/v1/repo-import"), Surface::do_prefix("repo_import", false)),
            (Surface::rest("POST", "/api/v1/skills"), Surface::do_prefix("skill", true)),
            (Surface::do_prefix("coloquio", false), Surface::kernel_tool("tylluan_recall", false)),
            (Surface::do_prefix("coloquio", true), Surface::kernel_tool("tylluan_remember", false)),
            (Surface::do_prefix("bg", false), Surface::do_prefix("job", false)),
            (Surface::McpMethod { method: "tasks/get".into() }, Surface::kernel_tool("tylluan_recall", false)),
            (Surface::McpMethod { method: "tasks/cancel".into() }, Surface::kernel_tool("tylluan_remember", false)),
            (Surface::A2aMethod { method: "message/send".into() }, Surface::rest("POST", "/a2a")),
            (Surface::kernel_tool("tylluan_graph", true), Surface::kernel_tool("tylluan_remember", false)),
            (Surface::kernel_tool("tylluan_graph", false), Surface::kernel_tool("tylluan_recall", false)),
            (Surface::kernel_tool("approve_action", false), Surface::kernel_tool("tylluan_remember", false)),
        ];
        for p in principals() {
            // La credencial de guild juzga REST por su allowlist, no
            // por clase: es otra capacidad (callback), fuera del par.
            if p.auth_kind == Some(AclAuthKind::GuildToken) {
                continue;
            }
            // El principal interno (stdio/CLI, sin auth_kind) nunca
            // llega a una superficie REST: el middleware bearer
            // siempre instala un auth_kind, y decide() deniega REST
            // sin él aunque el contexto sea interno (fail-closed si
            // ese contexto se filtrara a una petición HTTP).
            if p.auth_kind.is_none() {
                continue;
            }
            for (a, b) in &pairs {
                let da = decide(&req(p.clone(), a.clone()), &acl).allowed();
                let db = decide(&req(p.clone(), b.clone()), &acl).allowed();
                assert_eq!(da, db, "divergen {a:?} vs {b:?} para {:?}", p.role);
            }
        }
    }

    /// Adversarial: suplantación por payload denegada en toda
    /// superficie de agente; control legítimo (binding propio,
    /// identidad libre, operador) pasa la puerta de identidad.
    #[test]
    fn adversarial_suplantacion_por_payload_denegada() {
        let acl = acl();
        let surfaces = [
            Surface::kernel_tool("tylluan_remember", false),
            Surface::kernel_tool("tylluan_recall", false),
            Surface::kernel_tool("whoami", false),
            Surface::guild_tool("coloquio", "post_to_channel", false),
            Surface::do_prefix("coloquio", true),
        ];
        for surface in surfaces {
            let attacker = principal("writer", AclAuthKind::AgentToken, None);
            let d = decide(
                &CanonicalRequest::new(attacker, surface.clone(), Some("victima".into())),
                &acl,
            );
            assert_eq!(d, Decision::Deny(DenyReason::Impersonation("victima".into())), "{surface:?}");
            // Control legítimo: la dueña con su binding, y un nombre libre.
            let owner = principal("writer", AclAuthKind::AgentToken, Some("victima"));
            assert!(decide(&CanonicalRequest::new(owner, surface.clone(), Some("victima".into())), &acl).allowed(), "{surface:?}");
            let free = principal("writer", AclAuthKind::AgentToken, None);
            assert!(decide(&CanonicalRequest::new(free, surface, Some("nombre-libre".into())), &acl).allowed());
        }
    }

    /// Adversarial: guest/OAuth sin rol de agente no alcanza memoria
    /// ni efectos por ninguna puerta; admin sin credencial operadora
    /// no es operador; guild comprometida solo su allowlist.
    #[test]
    fn adversarial_clases_y_guild_scope() {
        let acl = acl();
        let guest = principal("guest", AclAuthKind::OAuthJwt, None);
        for surface in [
            Surface::kernel_tool("tylluan_recall", false),
            Surface::kernel_tool("tylluan_remember", false),
            Surface::kernel_tool("approve_action", false),
            Surface::kernel_tool("doctor_repair", false),
            Surface::do_prefix("coloquio", false),
            Surface::do_prefix("bg", false),
            Surface::guild_tool("coloquio", "read_channel", false),
            Surface::rest("GET", "/api/v1/coloquio/channels"),
        ] {
            assert!(!decide(&req(guest.clone(), surface.clone()), &acl).allowed(), "guest {surface:?}");
        }
        // tylluan_do sí entra para autenticado: sus prefijos/guilds deciden dentro.
        assert!(decide(&req(guest, Surface::kernel_tool("tylluan_do", false)), &acl).allowed());

        let fleet_admin = principal("admin", AclAuthKind::AgentToken, Some("fleet-admin"));
        assert!(!decide(&req(fleet_admin.clone(), Surface::kernel_tool("doctor_repair", false)), &acl).allowed());
        assert!(!decide(&req(fleet_admin, Surface::rest("POST", "/api/v1/bash")), &acl).allowed());

        let guild = principal("writer", AclAuthKind::GuildToken, Some("guild:coloquio"));
        assert!(decide(&req(guild.clone(), Surface::rest("POST", "/api/v1/coloquio/channels/general/post")), &acl).allowed());
        assert_eq!(
            decide(&req(guild.clone(), Surface::rest("POST", "/api/v1/do")), &acl),
            Decision::Deny(DenyReason::GuildScope)
        );
        assert_eq!(
            decide(&req(guild, Surface::rest("GET", "/api/v1/memory/search")), &acl),
            Decision::Deny(DenyReason::GuildScope)
        );
    }

    /// U-TEST-NOCONTEXT (encargo TL T7811, hueco demostrado por deep
    /// T7804/T7806): la rama NoContext de decide() (decide.rs:283-285) es
    /// la frontera fail-closed y NO tenia test: con NoContext devolviendo
    /// Allow, los 3 tests de deep siguieron VERDES. Este test la fija.
    /// PREDICCION de mutacion: (a) NoContext devuelve Allow -> rojo aqui;
    /// (b) eliminar la rama -> rojo tambien (la razon pasaria a ser otra).
    /// La segunda cerradura HTTP (handlers.rs:42-46) se mantiene: este
    /// test es de la frontera pura decide(), no del handler.
    #[test]
    fn no_context_deniega_con_razon_exacta_en_toda_superficie() {
        let acl = acl();
        for surface in [
            Surface::kernel_tool("tylluan_remember", false),
            Surface::kernel_tool("tylluan_recall", false),
            Surface::kernel_tool("whoami", false),
            Surface::rest("GET", "/api/v1/coloquio/channels"),
            Surface::rest("POST", "/api/v1/decide"),
            Surface::rest("POST", "/api/v1/bash"),
            Surface::do_prefix("coloquio", true),
            Surface::guild_tool("coloquio", "post_to_channel", false),
            Surface::McpMethod { method: "tools/list".into() },
            Surface::A2aMethod { method: "message/send".into() },
        ] {
            let d = decide(&req(ausente(), surface.clone()), &acl);
            assert_eq!(
                d,
                Decision::Deny(DenyReason::NoContext),
                "superficie {surface:?} sin principal: debe denegar por NoContext, no servir"
            );
        }
    }

    /// U-TEST-NOCONTEXT-2 (encargo TL T7843, punto 2): inventario de rutas
    /// REST. Toda ruta registrada en routes.rs debe estar clasificada en
    /// ROUTE_CLASSES para ALGUN metodo (comodin "*" incluido); si no,
    /// decide() la denegaria con Unclassified para todos. Medido sobre
    /// d5e7af6a: 280 rutas registradas, 0 sin clase. Registrar una ruta
    /// sin clase pone este test en rojo.
    #[test]
    fn inventario_rutas_rest_todas_clasificadas() {
        let routes = include_str!("../api_v1/routes.rs");
        let mut sin_clase: Vec<String> = Vec::new();
        for line in routes.lines() {
            let Some(rest) = line.trim().strip_prefix(".route(") else { continue };
            let Some(q1) = rest.find(34 as char) else { continue };
            let Some(q2) = rest[q1 + 1..].find(34 as char) else { continue };
            let path = &rest[q1 + 1..q1 + 1 + q2];
            let after = &rest[q1 + q2 + 2..];
            let verb = ["get", "post", "put", "delete", "patch", "any"]
                .iter()
                .find(|v| after.trim_start().starts_with(*v))
                .copied()
                .unwrap_or("any");
            let mut probe = String::new();
            let mut restp = path;
            while let Some(i) = restp.find(123 as char) {
                probe.push_str(&restp[..i]);
                if let Some(j) = restp[i..].find(125 as char) { probe.push(120 as char); restp = &restp[i + j + 1..]; }
                else { restp = &restp[i + 1..]; }
            }
            probe.push_str(restp);
            let methods: Vec<&str> = if verb == "any" {
                vec!["GET", "POST", "PUT", "DELETE", "PATCH"]
            } else {
                vec![match verb { "post" => "POST", "put" => "PUT", "delete" => "DELETE", "patch" => "PATCH", _ => "GET" }]
            };
            let alguna = methods.iter().any(|m| route_class(m, &probe).is_some());
            if !alguna {
                sin_clase.push(path.to_string());
            }
        }
        assert!(
            sin_clase.is_empty(),
            "rutas sin clase en ROUTE_CLASSES: {}",
            sin_clase.join("\n")
        );
    }

    /// Oleada 5-C: modo menor en la frontera unica. Ataque peligroso
    /// de agente -> aprobacion (nunca directo); sandbox estricto real
    /// -> pasa aislado; seguro -> fluye; operador humano -> sin cerca;
    /// modo apagado (dev) -> sin friccion nueva.
    #[test]
    fn modo_menor_en_decide_ataque_y_legitimo() {
        let acl = acl();
        let writer = principal("writer", AclAuthKind::AgentToken, None);
        let on = MinorGate { enabled: true, sandbox_strict_real: false, risk_high: true, risk_medium: false };
        let bash = Surface::guild_tool("bash", "bash_execute", false);
        assert!(matches!(
            decide_with_minor(&req(writer.clone(), bash.clone()), &acl, on),
            Decision::RequireApproval(_)
        ));
        let sandboxed = MinorGate { sandbox_strict_real: true, ..on };
        assert!(decide_with_minor(&req(writer.clone(), bash.clone()), &acl, sandboxed).allowed());
        // Dev sin modo menor: la misma llamada pasa las puertas de siempre.
        assert!(decide_with_minor(&req(writer.clone(), bash), &acl, MinorGate::default()).allowed());
        // Legitimo seguro fluye con el modo encendido (sin riesgo alto
        // declarado: ese flag es por llamada, no global).
        let on_safe = MinorGate { risk_high: false, ..on };
        for surface in [
            Surface::guild_tool("knowledge", "search_knowledge", false),
            Surface::kernel_tool("tylluan_recall", false),
            Surface::kernel_tool("tylluan_remember", false),
            Surface::rest("POST", "/api/v1/coloquio/channels/general/post"),
            Surface::rest("POST", "/api/v1/memory/write"),
        ] {
            assert!(
                decide_with_minor(&req(writer.clone(), surface.clone()), &acl, on_safe).allowed(),
                "{surface:?} debio fluir"
            );
        }
        // Peligroso por otras superficies: mismo veredicto.
        for surface in [
            Surface::kernel_tool("undo_last_action", false),
            Surface::do_prefix("forget", true),
            Surface::do_prefix("agent", true),
            Surface::rest("POST", "/api/v1/mailbox/send"),
            Surface::rest("POST", "/api/v1/guilds/bash/tools/bash_execute"),
            Surface::A2aMethod { method: "message/send".into() },
        ] {
            assert!(
                matches!(
                    decide_with_minor(&req(writer.clone(), surface.clone()), &acl, on),
                    Decision::RequireApproval(_)
                ),
                "{surface:?} debio pedir aprobacion"
            );
        }
        // El operador humano no esta cercado por el modo menor.
        assert!(decide_with_minor(
            &req(operator(), Surface::kernel_tool("undo_last_action", false)),
            &acl,
            on,
        )
        .allowed());
    }
}
