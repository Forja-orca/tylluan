//! Oleada 5-C: modo menor con enforcement EN EL KERNEL (no solo preset
//! del panel).
//!
//! Interruptor del operador, en llano: `[security] modo_menor = true` en
//! `tylluan.toml` (sensible solo-TOML como el resto de interruptores de
//! seguridad: la API nunca lo escribe, ni para encenderlo ni para
//! apagarlo; apagarlo es decisión del operador en su fichero y la
//! transición queda auditada en el log al detectarla la puerta).
//!
//! Regla (Jose): el guardián para el peligro, no le dice al niño lo que
//! hacer ni vigila/moraliza contenidos.
//! - Lo seguro conocido (dibujar, recordar, buscar, resumir, coloquio)
//!   fluye sin fricción ni vigilancia extra.
//! - Lo peligroso o irreversible (ejecutar, borrar, comprar, salir a la
//!   red, usar la computadora, enviar correo, empujar código) NUNCA se
//!   ejecuta directo para un agente: o corre en el sandbox estricto
//!   REAL de Tylluan (guild interna ya en contenedor Docker estricto
//!   sin red, o que arrancará así), o queda como plan pendiente de
//!   aprobación del operador (`approve_action`, solo operador REAL
//!   humano —sesión de panel o token maestro— en modo menor: la
//!   aprobación por par agente queda apagada y el agente stdio o el
//!   dev-bypass tampoco aprueban, ni siquiera su propio plan).
//! - Lo desconocido (guild externa / tool sin clasificar) pide
//!   aprobación: lo desconocido no pasa en silencio.
//! - El operador humano (token maestro / sesión de panel) no está
//!   cercado: es quien aprueba y quien apaga el modo. El agente stdio
//!   del IDE y el dev-bypass SÍ pasan por la puerta (como en la
//!   defensa): son agentes, no el operador.
//! - Con el modo apagado (defecto) no hay fricción nueva: dev/Code
//!   siguen como siempre.
//!
//! La clasificación es determinista y pura (sin modelo): riesgo alto
//! declarado + guilds/palabras peligrosas por segmentos exactos del
//! nombre de la tool. La juzga la frontera única `decide()` vía
//! `decide_with_minor` y las puertas reales que pueden convertir la
//! llamada en plan (tylluan_do, MCP directo, REST de guild, @bg).

use std::sync::atomic::{AtomicI8, Ordering};

/// Aviso a los agentes conectados (initialize MCP, server/discover y
/// bootstrap). Mismo texto que declara el panel (`MINOR_AGENT_NOTICE`).
pub const NOTICE_ES: &str = "Aviso del operador: en este nodo se trabaja con menores (modo menor). Lo seguro fluye; lo peligroso o irreversible va a sandbox estricto o a aprobacion del operador. No vigiles ni moralices al menor: para el peligro y avisa al operador.";
pub const NOTICE_EN: &str = "Operator notice: this node works with minors (minor mode). Safe things flow; dangerous or irreversible actions go to the strict sandbox or operator approval. Do not watch or moralise the minor: stop the danger and tell the operator.";

/// Último estado visto por la puerta (-1 desconocido, 0 apagado,
/// 1 encendido): la transición se audita una vez, no en cada llamada.
static LAST_SEEN: AtomicI8 = AtomicI8::new(-1);

/// ¿Está encendido el modo menor en la config viva? Lee la config
/// cacheada (recarga del operador o reinicio la actualizan). Sin
/// config cargable = apagado (defecto histórico, sin fricción).
pub fn enabled() -> bool {
    let on = crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.security.modo_menor))
        .unwrap_or(false);
    let seen = i8::from(on);
    let prev = LAST_SEEN.swap(seen, Ordering::Relaxed);
    if prev != -1 && prev != seen {
        // Apagar/encender es decisión del operador en tylluan.toml
        // (la API no escribe este interruptor): queda auditada aquí.
        tracing::warn!(
            modo_menor = on,
            "MODO_MENOR {} por decision del operador en tylluan.toml (transicion auditada)",
            if on { "ENCENDIDO" } else { "APAGADO" }
        );
    }
    on
}

/// Instrucciones de `initialize` con el aviso de modo menor
/// ANTEPUESTO al paquete del puesto (E3.1): ambos se ven y el aviso
/// va primero, tambien si el arnes corta el texto. Apagado: el
/// paquete tal cual, sin friccion. `pub(crate)`: si el sitio de
/// llamada desaparece, clippy -D warnings lo caza como dead_code.
pub(crate) fn instructions_with_minor_notice(
    minor_enabled: bool,
    paquete: Option<&str>,
) -> Option<String> {
    match (minor_enabled, paquete) {
        (true, Some(p)) => Some(format!("{NOTICE_ES}\n\n{p}")),
        (true, None) => Some(NOTICE_ES.to_string()),
        (false, Some(p)) => Some(p.to_string()),
        (false, None) => None,
    }
}

/// ¿Puede este aprobador aprobar un plan? En modo menor solo el
/// operador real humano (`Principal::is_human_operator`: panel o
/// maestro); stdio, dev-bypass y agentes no, ni por par ni el propio.
/// Con el modo apagado no añade fricción (mandan las puertas de
/// siempre: sin autoaprobación y par solo riesgo bajo).
pub fn approval_allowed(minor_enabled: bool, human_operator: bool) -> bool {
    !minor_enabled || human_operator
}

/// Veredicto de la puerta de modo menor para una superficie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinorVerdict {
    /// Seguro: fluye sin fricción.
    Fluid,
    /// Peligroso, pero la guild corre (o arrancará) en el sandbox
    /// estricto real sin red: puede ejecutar ahí dentro.
    SandboxStrict,
    /// Peligroso/desconocido sin sandbox estricto real: plan pendiente
    /// de aprobación del operador; nunca ejecución directa.
    Approval(&'static str),
}

/// Segmentos exactos del nombre de una tool (snake/kebab/camel):
/// `delete_file` -> [delete, file]; `post_to_channel` no casa `post`
/// como peligroso porque `post` a secas no está en la lista.
fn segments(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            cur.push(c.to_ascii_lowercase());
        } else {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn has(segs: &[String], words: &[&str]) -> bool {
    segs.iter().any(|s| words.contains(&s.as_str()))
}

fn has_pair(segs: &[String], a: &str, b: &str) -> bool {
    segs.windows(2).any(|w| w[0] == a && w[1] == b)
}

/// Guilds internas conocidas (catálogo propio). Ser interna NO basta
/// para fluir (A-2): solo habilita la safe-list de lectura/dibujo/
/// memoria segura; una tool interna Medium, con efecto de red o
/// escritura, o sin clasificar pide sandbox/aprobación igual.
fn known_internal_guild(guild: &str) -> bool {
    crate::registry::guild_list::LAZY_GUILDS
        .iter()
        .any(|(name, _, _)| *name == guild)
        || matches!(
            guild,
            "bash" | "memory" | "filesystem" | "knowledge" | "coloquio" | "a2a"
        )
}

/// ¿Es peligrosa/irreversible esta tool de guild? `risk_high` /
/// `risk_medium` son el riesgo declarado por la puerta (metadata,
/// kernel o descripción `[RISK: …]`; lo desconocido llega como
/// Medium desde `check_tool_risk`). Devuelve el motivo en llano.
///
/// A-2 (oleada 5): ser guild interna conocida ya no hace fluir todo.
/// Fluye solo la safe-list: lectura, dibujo, memoria segura y
/// coloquio, en guild interna conocida y sin efecto peligroso.
/// Tool Medium (git_commit, ingest_directory, seed_import…) o con
/// efecto de red/escritura (research_fetch, clipboard_read,
/// browser_tabs…) va a sandbox estricto o aprobación del operador.
pub fn guild_tool_danger(
    guild: &str,
    tool: &str,
    risk_high: bool,
    risk_medium: bool,
) -> Option<&'static str> {
    use crate::registry::tools::RiskLevel;
    let g = guild.to_ascii_lowercase();
    let segs = segments(tool);
    let metadata_risk = crate::registry::tools::TOOL_METADATA
        .get(tool)
        .map(|m| &m.risk_level);
    if risk_high || metadata_risk == Some(&RiskLevel::High) {
        return Some("herramienta de riesgo alto declarado");
    }
    let known = known_internal_guild(&g);
    // Guilds cuyo oficio entero es ejecutar / salir / automatizar /
    // usar la computadora / leer el portapapeles / traer URLs.
    match g.as_str() {
        "bash" => return Some("ejecutar comandos (guild bash)"),
        "n8n_bridge" | "mcp_bridge" | "coordinator" | "repo_import" => {
            return Some("automatizacion o servidor externo");
        }
        "browser" | "playwright" | "computer" | "desktop" => {
            return Some("uso de computadora / navegador con salida a la red");
        }
        "scrapling" | "clipboard_tools" | "clipboard" => {
            return Some("salida a la red o lectura del portapapeles");
        }
        "database" if has(&segs, &["query", "execute", "run", "sql", "drop", "delete", "update", "insert"]) => {
            return Some("escritura o ejecucion en base de datos");
        }
        "docker" if has(&segs, &["run", "exec", "stop", "remove", "rm", "kill", "build", "pull", "push", "create", "start", "restart"]) => {
            return Some("control de contenedores");
        }
        "scheduler" | "cron_scheduler"
            if has(&segs, &["create", "schedule", "add", "delete", "remove", "cancel"]) =>
        {
            return Some("programar ejecuciones futuras");
        }
        // Ingerir es mutar memoria con ficheros/URLs: todo salvo
        // listar/leer lo permitido.
        "ingest" if !has(&segs, &["list", "read", "get", "status", "health"]) => {
            return Some("ingerir ficheros o URLs externas");
        }
        _ => {}
    }
    // Safe-list exacta que vence a Medium y a las palabras write/post:
    // dibujo, memoria segura y coloquio internos conocidos.
    if known
        && matches!(
            tool,
            "generate_image" | "img2img" | "memory_write" | "post_to_channel"
                | "post_to_coloquio"
        )
    {
        return None;
    }
    // Palabras peligrosas por segmento exacto: efecto irreversible,
    // escritura o salida a la red (fetch/scrape/commit/ingest/import/
    // export/clipboard/write/post ya no son «seguros» genéricos).
    if has(
        &segs,
        &[
            "delete", "remove", "destroy", "wipe", "format", "exec", "execute",
            "shell", "bash", "sudo", "kill", "payment", "pay", "purchase",
            "buy", "checkout", "transfer", "deploy", "install", "uninstall",
            "overwrite", "chmod", "chown", "upload", "download", "computer",
            "desktop", "click", "screenshot", "egress", "webhook", "trigger",
            "fetch", "scrape", "commit", "ingest", "import", "export",
            "clipboard", "navigate", "merge", "write", "post", "push",
        ],
    ) {
        return Some("efecto peligroso, de escritura o de red");
    }
    if has_pair(&segs, "send", "email")
        || has_pair(&segs, "git", "push")
        || has_pair(&segs, "git", "add")
        || has_pair(&segs, "audio", "extract")
        || has_pair(&segs, "move", "file")
        || has_pair(&segs, "rename", "file")
        || has_pair(&segs, "run", "command")
        || has_pair(&segs, "http", "post")
    {
        return Some("efecto peligroso, de escritura o de red");
    }
    // Dibujo/cuento/memoria segura por categoría: vence a Medium
    // (crear una imagen o recordar muta, pero es lo seguro del modo).
    if known && has(&segs, &["draw", "paint", "story", "remember", "recall"]) {
        return None;
    }
    // Medium declarado (o metadata Medium): muta estado; sandbox o
    // aprobación, aunque la guild sea interna y el nombre inocuo.
    if risk_medium || metadata_risk == Some(&RiskLevel::Medium) {
        return Some("herramienta de riesgo medio: muta estado");
    }
    // Safe-list de lectura en guild interna conocida: buscar, leer,
    // listar, resumir, describir… sin fricción.
    if known
        && has(
            &segs,
            &[
                "image", "search", "summarize", "summarise", "translate",
                "quiz", "music", "read", "list", "get", "health", "status",
                "describe", "explain", "show", "count", "analyze", "analyse",
                "check",
            ],
        )
    {
        return None;
    }
    // Metadata Low conocida en guild interna y sin efecto peligroso
    // de arriba: lectura declarada, fluye.
    if known && metadata_risk == Some(&RiskLevel::Low) {
        return None;
    }
    // Lo desconocido (guild externa o tool sin clasificar, aunque la
    // guild sea interna) no pasa en silencio.
    Some("herramienta no clasificada en modo menor")
}

/// Tools del kernel peligrosas para un agente en modo menor. Las de
/// clase operador ya deniegan antes; estas son las alcanzables por un
/// agente que no deben ejecutarse directas.
pub fn kernel_tool_danger(name: &str) -> Option<&'static str> {
    match name {
        "doctor_repair" => Some("reparacion del sistema"),
        "unload_guild" | "request_guild" => Some("arrancar o parar herramientas"),
        "undo_last_action" => Some("deshacer acciones (irreversible)"),
        "tylluan_ingest" => Some("ingerir ficheros o URLs externas"),
        _ => None,
    }
}

/// Prefijos deterministas de `tylluan_do` peligrosos.
pub fn do_prefix_danger(name: &str, write: bool) -> Option<&'static str> {
    match name {
        "forget" => Some("olvidar memoria (irreversible)"),
        "agent" => Some("despachar a un agente externo (salida a la red)"),
        "skill" if write => Some("instalar o cambiar habilidades"),
        "repo_import" => Some("importar repositorios externos"),
        _ => None,
    }
}

/// Rutas REST peligrosas alcanzables por un agente (las de clase
/// operador ya deniegan antes de llegar aquí). Las rutas de guild y
/// `/api/v1/do` no van aquí: su puerta real convierte en plan.
pub fn rest_danger(method: &str, path: &str) -> Option<&'static str> {
    let m = method.to_ascii_uppercase();
    if m == "GET" || m == "HEAD" || m == "OPTIONS" {
        return None;
    }
    match path {
        "/api/v1/mailbox/send" => Some("enviar correo (salida a la red)"),
        "/api/v1/ingest" | "/api/v1/ingest/upload" => {
            Some("ingerir ficheros o URLs externas")
        }
        "/api/v1/agent-cards/enroll" => Some("dar de alta identidades de agente"),
        _ if path.starts_with("/api/v1/agent-cards/") && m == "PATCH" => {
            Some("cambiar identidades de agente")
        }
        _ if path.starts_with("/api/v1/nodes/") && path.ends_with("/program") => {
            Some("programar un nodo agente")
        }
        _ if m == "DELETE" => Some("borrado por REST"),
        _ => None,
    }
}

/// Veredicto completo para una tool de guild: peligro + sandbox real.
pub fn guild_verdict(
    guild: &str,
    tool: &str,
    risk_high: bool,
    risk_medium: bool,
    sandbox_strict_real: bool,
) -> MinorVerdict {
    match guild_tool_danger(guild, tool, risk_high, risk_medium) {
        None => MinorVerdict::Fluid,
        Some(_) if sandbox_strict_real => MinorVerdict::SandboxStrict,
        Some(reason) => MinorVerdict::Approval(reason),
    }
}

/// ¿La guild corre —o arrancará al llamarla— en el sandbox estricto
/// REAL? Exige todo a la vez: sandbox encendido, perfil Docker
/// efectivo estricto, sin red dentro, launcher interno Python (las
/// guilds externas/HTTP/SSE nunca van en contenedor) y, si ya corre,
/// que su proceso actual sea el contenedor (una guild arrancada en el
/// host antes de encender el sandbox no se vuelve sandbox por
/// declarar el perfil: pide aprobación hasta reiniciarla).
pub async fn sandbox_strict_real(
    registry: &tokio::sync::RwLock<crate::registry::guild_process::GuildRegistry>,
    guild: &str,
) -> bool {
    let (enabled, network) = match crate::config::TylluanConfig::load_cached() {
        Ok(c) => match c.try_read() {
            Ok(cfg) => (cfg.security.sandbox.enabled, cfg.security.sandbox.network),
            Err(_) => return false,
        },
        Err(_) => return false,
    };
    if !enabled || network {
        return false;
    }
    let (profile, _) = crate::config::resolve_docker_profile(guild).await;
    if !profile.is_strict() {
        return false;
    }
    let reg = registry.read().await;
    match reg.guilds.get(guild) {
        Some(g) => {
            matches!(
                g.launcher,
                crate::registry::guild_process::GuildLauncher::Python { .. }
            ) && (!g.is_running() || g.en_sandbox)
        }
        // Guild no registrada: no se puede afirmar sandbox.
        None => false,
    }
}

/// Mensaje en llano para el agente cuando la llamada queda pendiente.
/// No moraliza ni vigila: nombra el peligro y al operador.
pub fn approval_message(guild: &str, tool: &str, reason: &str, plan_id: &str, hash: &str) -> String {
    format!(
        "MODO_MENOR_APROBACION_OPERADOR: '{tool}' en '{guild}' es {reason} y en modo menor no se ejecuta directo. \
         Queda como plan pendiente {plan_id} (hash {hash}) para que el operador lo apruebe o lo rechace; \
         lo seguro sigue fluyendo sin friccion. {NOTICE_ES}"
    )
}

/// Guarda la llamada peligrosa como plan pendiente de aprobacion del
/// operador (mismo almacen que el modo plan de `tylluan_do`: hash de
/// contenido obligatorio, un solo uso, autor = credencial). Devuelve
/// `(plan_id, content_hash)` o `None` si colisiona el id.
pub async fn store_approval_plan(
    guild: &str,
    tool: &str,
    args: &serde_json::Value,
    agent_id: &str,
    intent: &str,
    principal_key: Option<&str>,
) -> Option<(String, String)> {
    let plan_id = uuid::Uuid::new_v4().simple().to_string();
    let args_map = args.as_object().cloned().unwrap_or_default();
    let hash = crate::security::grants::plan_content_hash(guild, tool, &args_map, agent_id, intent);
    let stored = crate::security::grants::store_plan_with_principal(
        &plan_id, guild, tool, args, agent_id, intent, principal_key,
    )
    .await;
    stored.then_some((plan_id, hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ataque_peligroso_pide_aprobacion_o_sandbox() {
        // Ataque: ejecutar/borrar/comprar/salir sin sandbox -> aprobación.
        for (guild, tool, high) in [
            ("bash", "bash_execute", true),
            ("bash", "run_ls", false),
            ("filesystem", "delete_file", false),
            ("filesystem", "write_file", true),
            ("docker", "docker_run", false),
            ("browser", "browser_click", false),
            ("browser", "browser_navigate", false),
            ("mail", "send_email", false),
            ("shop", "checkout", false),
            ("git", "git_push", false),
            ("externa-rara", "haz_lo_que_sea", false),
            ("n8n_bridge", "trigger_workflow", false),
            ("database", "execute_query", false),
        ] {
            assert!(
                matches!(guild_verdict(guild, tool, high, false, false), MinorVerdict::Approval(_)),
                "{guild}/{tool} debio pedir aprobacion"
            );
            // Con sandbox estricto real, lo peligroso corre aislado.
            assert_eq!(
                guild_verdict(guild, tool, high, false, true),
                MinorVerdict::SandboxStrict,
                "{guild}/{tool} con sandbox estricto"
            );
        }
    }

    #[test]
    fn aviso_menor_antepuesto_al_paquete_del_puesto() {
        // Revision oleada 5: el contrato del TL (aviso antepuesto al
        // paquete E3.1) no tenia test; quitarlo o posponerlo pasaba.
        // MUTACION: paquete primero o aviso fuera pone esto rojo.
        let con = instructions_with_minor_notice(true, Some("PAQUETE DEL PUESTO"))
            .expect("con aviso");
        assert!(con.starts_with(NOTICE_ES), "aviso primero: {con}");
        assert!(con.ends_with("PAQUETE DEL PUESTO"), "paquete visible: {con}");
        assert_eq!(
            instructions_with_minor_notice(true, None).as_deref(),
            Some(NOTICE_ES)
        );
        // Legitimo apagado: sin aviso y sin friccion.
        assert_eq!(
            instructions_with_minor_notice(false, Some("PAQUETE")).as_deref(),
            Some("PAQUETE")
        );
        assert_eq!(instructions_with_minor_notice(false, None), None);
    }

    #[test]
    fn a1_en_modo_menor_solo_aprueba_el_operador_real() {
        // Ataque A-1: stdio/dev/agente (human_operator=false) con el
        // modo encendido no aprueba ni su plan ni el de un par.
        assert!(!approval_allowed(true, false));
        // Legítimo: el operador real (panel/maestro) sí aprueba.
        assert!(approval_allowed(true, true));
        // Modo apagado (dev/Code): sin fricción nueva de esta puerta.
        assert!(approval_allowed(false, false));
        assert!(approval_allowed(false, true));
    }

    /// A-2: guild interna / tool Medium o con efecto red/escritura ya
    /// no fluye directo; sandbox estricto real o aprobacion.
    #[test]
    fn a2_interna_medium_o_red_escritura_pide_aprobacion_o_sandbox() {
        for (guild, tool) in [
            ("git", "git_commit"),
            ("git", "git_add"),
            ("ingest", "ingest_directory"),
            ("ingest", "ingest_file"),
            ("seed_tools", "seed_import"),
            ("scrapling", "research_fetch"),
            ("research", "fetch_page"),
            ("scrapling", "scrape_url"),
            ("clipboard_tools", "clipboard_read"),
            ("browser", "browser_tabs"),
            ("video", "video_trim"),
            ("audio", "audio_extract"),
            ("pdf", "pdf_merge"),
            ("coloquio", "create_channel"),
            ("knowledge", "haz_algo_sin_clasificar"),
            ("externa-rara", "read_file"),
            ("externa-rara", "memory_write"),
        ] {
            assert!(
                matches!(
                    guild_verdict(guild, tool, false, false, false),
                    MinorVerdict::Approval(_)
                ),
                "{guild}/{tool} debio pedir aprobacion"
            );
            assert_eq!(
                guild_verdict(guild, tool, false, false, true),
                MinorVerdict::SandboxStrict,
                "{guild}/{tool} con sandbox estricto"
            );
        }
        // Medium declarado por la puerta (descripcion [RISK: MEDIUM] o
        // desconocido) tambien para, aunque el nombre sea de lectura.
        assert!(matches!(
            guild_verdict("knowledge", "read_algo", false, true, false),
            MinorVerdict::Approval(_)
        ));
        // Legitimo Medium seguro: dibujo y memoria fluyen aun con el
        // Medium declarado por la puerta.
        for (guild, tool) in [
            ("comfy_ui", "generate_image"),
            ("memory", "memory_write"),
            ("coloquio", "post_to_channel"),
        ] {
            assert_eq!(
                guild_verdict(guild, tool, false, true, false),
                MinorVerdict::Fluid,
                "{guild}/{tool} seguro debio fluir"
            );
        }
    }

    #[test]
    fn legitimo_seguro_fluye_sin_friccion() {
        for (guild, tool) in [
            ("comfy_ui", "generate_image"),
            ("knowledge", "search_knowledge"),
            ("knowledge", "memory_search"),
            ("coloquio", "post_to_channel"),
            ("coloquio", "list_channels"),
            ("memory", "memory_write"),
            ("websearch", "search_web"),
            ("vision", "describe_image"),
            ("git", "git_status"),
            ("docker", "docker_ps"),
            ("filesystem", "read_file"),
        ] {
            assert_eq!(
                guild_verdict(guild, tool, false, false, false),
                MinorVerdict::Fluid,
                "{guild}/{tool} debio fluir"
            );
        }
        assert_eq!(kernel_tool_danger("tylluan_recall"), None);
        assert_eq!(kernel_tool_danger("tylluan_remember"), None);
        assert_eq!(kernel_tool_danger("agent_bootstrap"), None);
        assert!(kernel_tool_danger("undo_last_action").is_some());
        assert!(do_prefix_danger("forget", true).is_some());
        assert_eq!(do_prefix_danger("coloquio", true), None);
        assert!(rest_danger("POST", "/api/v1/mailbox/send").is_some());
        assert_eq!(rest_danger("POST", "/api/v1/coloquio/channels/general/post"), None);
        assert_eq!(rest_danger("POST", "/api/v1/memory/write"), None);
        assert_eq!(rest_danger("GET", "/api/v1/mailbox/send"), None);
    }
}
