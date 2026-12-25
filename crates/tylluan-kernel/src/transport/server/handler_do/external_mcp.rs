use rmcp::model::*;
use tracing::info;
use crate::registry::proxy::error_result;
use crate::config::TylluanConfig;
use super::TylluanServer;
use crate::router::matcher::{tokenize, keyword_score};
use super::routing::record_activity_trace;
use super::audit_or_warn_with_args;

/// Snapshot de la config que necesita el dispatch externo. Se inyecta
/// como parametro (produccion lo lee de la config cacheada con
/// `from_cached_config`) para que un test atraviese la via real
/// `try_external_mcp_dispatch` con el interruptor del operador en
/// false sin tocar la cache global de config, compartida entre tests
/// en paralelo. U-HUB-PRUEBA (ronda2, correccion revision cruzada):
/// sin esto, pasar `true` literal a `dispatch_gate` en el call site
/// sobrevivia a la suite entera.
pub(super) struct ExternalMcpDispatchConfig {
    pub(super) servers: Vec<String>,
    pub(super) acl: crate::config::ExternalAclConfig,
    pub(super) explicit_precedence: bool,
}

impl ExternalMcpDispatchConfig {
    /// Construye el config de dispatch desde un `TylluanConfig` ya cargado.
    /// Separado de `from_cached_config` para que un test pruebe la LECTURA
    /// del interruptor del operador sin tocar la cache global (ronda 3 del TL:
    /// la mutacion `explicit_precedence: true` sobrevivia a la suite entera).
    pub(super) fn from_config(cfg: &TylluanConfig) -> Self {
        Self {
            servers: cfg
                .external_mcp
                .iter()
                .filter(|s| s.active)
                .map(|s| s.name.clone())
                .collect(),
            // D-96: disabled by default -> every agent keeps its current access.
            acl: cfg.security.external_acl.clone(),
            // U-HUB-PRUEBA (ronda2): interruptor del operador
            // [security.external_mcp] explicit_precedence (defecto true).
            explicit_precedence: cfg.security.external_mcp.explicit_precedence,
        }
    }

    pub(super) async fn from_cached_config() -> Option<Self> {
        let config = TylluanConfig::load_cached().ok()?;
        let cfg = config.read().await;
        Some(Self::from_config(&cfg))
    }
}

/// After resolve_guild_name fails, attempt dispatch to a registered external MCP server.
///
/// Strategy (in order):
/// 1. If intent explicitly names a server (or a substring matches a server name), use it.
/// 2. Otherwise, keyword-score all tools across all active external servers, pick the best
///    match above MIN_SCORE.
///
/// Returns None when no external server matches — the caller should fall through to
/// the normal "no guild found" error.
pub(super) async fn try_external_mcp_dispatch(
    server: &TylluanServer,
    intent: &str,
    agent_id: Option<&str>,
    explicit_args: Option<&serde_json::Map<String, serde_json::Value>>,
    explicit_only: bool,
    config: ExternalMcpDispatchConfig,
) -> Option<CallToolResult> {
    if intent.trim().is_empty() {
        return None;
    }

    let ExternalMcpDispatchConfig {
        servers: external_servers,
        acl: external_acl,
        explicit_precedence,
    } = config;

    if external_servers.is_empty() {
        return None;
    }

    // Correccion revision cruzada A2: en modo explicit_only (precedencia
    // sobre el guild interno) primero se mira si el intent nombra algun
    // servidor. Si no nombra ninguno, None sin tocar principal ni ACL:
    // un intent interno puro sin contexto de autorizacion debe llegar al
    // guild interno, no morir en un ACCESS_DENIED externo. La denegacion
    // fail-closed se mantiene cuando el servidor si esta nombrado (y en
    // la fase 2, que solo corre tras fallar el matcher interno).
    let intent_lower = intent.to_lowercase();
    let gate = dispatch_gate(
        explicit_only,
        explicit_precedence,
        explicit_server_match(&intent_lower, &external_servers),
    );
    if matches!(gate, DispatchGate::None) {
        return None;
    }

    // A-06: el dispatch externo no salta la ACL de guild ni el tier.
    // La identidad para external_acl es la autenticada (bound o
    // canónica), no el nombre declarado.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.is_present() {
        return Some(error_result(
            "ACCESS_DENIED: no authorization context for external MCP dispatch",
        ));
    }
    let acl = crate::transport::http::auth::principal::load_acl().await;
    let effective = principal.effective_agent_id(agent_id);
    let auth_identity = if principal.is_operator() {
        agent_id.map(|a| a.to_string())
    } else if let Some(bound) = &principal.bound_agent_id {
        Some(bound.clone())
    } else {
        Some(principal.canonical_agent_id())
    };
    let allowed = |name: &str, tool: &str| {
        crate::transport::http::auth::principal::guild_intent_allowed(
            &principal, name, tool, &effective, &acl,
        )
        .is_ok()
            && external_acl.allows(auth_identity.as_deref(), name)
    };

    let tokens = expand_es_synonyms(tokenize(intent));

    // Phase 1: explicit server name in intent (longest-match, ver A3).
    // Correccion A1: la ACL se comprueba dentro de dispatch_to_external
    // contra la tool real elegida, nunca contra la pseudo-tool
    // "external_call" (puenteaba denied_tools y denegaba a un read-only
    // que leia, porque "call" es marcador de escritura).
    if let DispatchGate::Explicit(name) = &gate {
        info!("external_mcp: explicit server name '{}' matched in intent", name);
        return dispatch_to_external(
            server,
            name,
            &tokens,
            intent,
            agent_id,
            explicit_args,
            &allowed,
        )
        .await;
    }

    // Phase 2: find the best tool match across all external servers
    let reg = server.registry.read().await;
    let mut best_score = 0.40_f32;
    let mut best: Option<(String, String)> = None; // (server_name, tool_name)

    for name in &external_servers {
        if let Some(guild) = reg.guilds.get(name) {
            if !guild.is_running() {
                continue;
            }
            for tool in &guild.tools {
                let score = external_tool_score(&tokens, tool.description.as_deref().unwrap_or_default(), tool.name.as_ref());
                if score > best_score {
                    best_score = score;
                    best = Some((name.clone(), tool.name.to_string()));
                }
            }
        }
    }

    if let Some((server_name, tool_name)) = best {
        if !allowed(&server_name, &tool_name) {
            return Some(
                deny_external_call(
                    server,
                    &server_name,
                    &tool_name,
                    intent,
                    agent_id,
                    "agent not listed for this server in [security.external_acl]",
                )
                .await,
            );
        }
        info!(
            "external_mcp: routing '{}' → server='{}' tool='{}' score={:.2}",
            intent, server_name, tool_name, best_score
        );
        // A4: la via externa pasa por el mismo rate limiter de guild que
        // la interna (misma clave: el nombre del servidor/guild), justo
        // antes de llamar para no consumir cuota en denegaciones.
        if let Some(msg) = external_rate_limit_error(&server.guild_rate_limiter, &server_name) {
            return Some(error_result(&msg));
        }
        return Some(do_external_call(server, &server_name, &tool_name, intent, agent_id, explicit_args).await);
    }

    None
}


/// Correccion A2: que via toma el dispatch externo. `None` solo en modo
/// explicit_only sin servidor nombrado, y se decide ANTES de mirar el
/// principal: sin nombre no hay denegacion externa que valga.
///
/// U-HUB-PRUEBA (ronda2): `explicit_precedence` es el interruptor del
/// operador (`[security.external_mcp]`, defecto true). En el pre-check
/// (explicit_only, antes del guild interno) con el interruptor apagado
/// la respuesta es `None` aunque el servidor este nombrado: manda el
/// guild interno primero, como antes de la ronda1, y el externo
/// nombrado solo corre en la llamada de fallback (explicit_only =
/// false) tras fallar el matcher interno.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DispatchGate {
    Explicit(String),
    Phase2,
    None,
}

pub(super) fn dispatch_gate(
    explicit_only: bool,
    explicit_precedence: bool,
    matched: Option<String>,
) -> DispatchGate {
    if explicit_only && !explicit_precedence {
        return DispatchGate::None;
    }
    match (explicit_only, matched) {
        (_, Some(name)) => DispatchGate::Explicit(name),
        (true, None) => DispatchGate::None,
        (false, None) => DispatchGate::Phase2,
    }
}

/// Correccion A3: servidor nombrado en el intent, con longest-match: si
/// coexisten `craft` y `craft-pro`, «craft-pro genera…» va a `craft-pro`
/// aunque `craft` vaya primero en config. Una mencion negada («no uses
/// craft, lista los ficheros») no cuenta como invocacion.
pub(super) fn explicit_server_match(intent_lower: &str, servers: &[String]) -> Option<String> {
    let mut best: Option<&String> = None;
    for name in servers {
        let name_lower = name.to_lowercase();
        let variants = [
            name_lower.clone(),
            name_lower.replace(['_', '-'], " "),
        ];
        let matched = variants.iter().any(|v| {
            phrase_positions(intent_lower, v)
                .into_iter()
                .any(|pos| !negated_before(intent_lower, pos))
        });
        if matched && best.is_none_or(|b| name.len() > b.len()) {
            best = Some(name);
        }
    }
    best.cloned()
}

/// Negacion simple y auditable justo antes del nombre: «no uses craft»,
/// «sin usar craft», «evita craft», «do not use craft», «never use craft».
/// Solo mira las ultimas palabras antes de la mencion; no pretende NLP.
fn negated_before(haystack: &str, pos: usize) -> bool {
    let words: Vec<String> = haystack[..pos]
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(fold_es)
        .collect();
    let last = |n: usize| words.get(words.len().wrapping_sub(n)).map(String::as_str);
    const USE_VERBS: &[&str] = &[
        "uses", "use", "usar", "utilices", "utilizar", "llames", "invoques",
        "quiero", "quieras",
    ];
    // «evita craft», «sin craft», «no craft», «never craft»…
    if matches!(
        last(1),
        Some("no" | "not" | "sin" | "evita" | "evitar" | "avoid" | "nunca" | "jamas" | "never")
    ) {
        return true;
    }
    // «no uses craft», «sin usar craft», «nunca uses craft»…
    if matches!(last(2), Some("no" | "sin" | "nunca" | "jamas" | "never" | "dont" | "don't"))
        && last(1).is_some_and(|v| USE_VERBS.contains(&v))
    {
        return true;
    }
    // «do not use craft», «no quiero usar craft»…
    matches!(last(3), Some("do" | "no"))
        && matches!(last(2), Some("not" | "quiero" | "quieras"))
        && last(1).is_some_and(|v| USE_VERBS.contains(&v))
}

/// Correccion A3: score minimo para llamar a una tool en la via explicita.
/// Nombrar el servidor es senal fuerte (por eso es menor que el 0,40 de la
/// fase 2: «craft busca» puntua ~0,33 y debe llamar), pero una mencion de
/// pasada sin tool que case (~0) no llama a ciegas: error accionable.
pub(super) const MIN_EXPLICIT_TOOL_SCORE: f32 = 0.30;

/// Resultado de elegir tool en la via explicita (correcciones A1+A3).
#[derive(Debug, PartialEq)]
pub(super) enum ExplicitOutcome {
    Call(String),
    /// La mejor tool esta denegada para este agente (denied_tools,
    /// read-only contra tool de escritura, ACL de guild/externa).
    Denied(String),
    /// Ninguna tool supera el umbral; lleva el mejor score visto.
    NoMatch(f32),
}

/// Elige la tool de mayor score y decide: primero ACL contra la tool REAL
/// (A1: fail-closed si la mejor esta denegada, no se cae a la segunda,
/// que podria ser la misma accion con otro nombre) y despues umbral (A3).
/// Excepcion tarea C ronda6: con UNA sola tool, nombrar el servidor es
/// inequivoco y se despacha aunque el score sea 0; el umbral solo frena
/// servidores con varias tools. La ACL manda antes que el atajo.
/// Residual fail-closed (extra TL ronda6-3): el atajo cuenta tools
/// REGISTRADAS, no visibles tras ACL; con 2 registradas y 1 visible,
/// nombrar solo el servidor NO despacha a la visible.
pub(super) fn explicit_outcome(
    tools: &[(&str, &str)],
    tokens: &[String],
    allowed: &(dyn Fn(&str) -> bool + Sync),
) -> ExplicitOutcome {
    let mut best: Option<(&str, f32)> = None;
    for (name, desc) in tools {
        let score = external_tool_score(tokens, desc, name);
        if best.is_none_or(|(_, s)| score > s) {
            best = Some((name, score));
        }
    }
    match best {
        None => ExplicitOutcome::NoMatch(0.0),
        Some((tool_name, score)) => {
            if !allowed(tool_name) {
                ExplicitOutcome::Denied(tool_name.to_string())
            } else if tools.len() > 1 && score < MIN_EXPLICIT_TOOL_SCORE {
                ExplicitOutcome::NoMatch(score)
            } else {
                ExplicitOutcome::Call(tool_name.to_string())
            }
        }
    }
}

/// Correccion A4: mismo rate limiter (y misma clave) que la via interna
/// de guild en prepare.rs. Devuelve el mensaje de error si toca frenar.
pub(super) fn external_rate_limit_error(
    limiter: &crate::security::rate_limiter::RateLimiter,
    server_name: &str,
) -> Option<String> {
    limiter.check_and_record(server_name).err().map(|_| {
        format!(
            "{} Rate limit for guild '{server_name}' exceeded. Try again later.",
            super::error_prefixes::RATE_LIMITED
        )
    })
}

/// U-HUB-PRUEBA: `keyword_score` divide por el nº de tokens del intent, así
/// que un intent natural largo («please generate an image of a lighthouse at
/// dawn for the presentation cover», 0,29 medido en vivo) nunca supera el
/// umbral 0,40 aunque nombre dos palabras de la tool. Dos o más tokens
/// distintos del nombre de la tool presentes en el intent es señal fuerte:
/// suelo 0,55. Solo corre tras fallar el guild interno (o con el servidor
/// nombrado), así que no roba intents a guilds.
pub(super) fn external_tool_score(tokens: &[String], description: &str, tool_name: &str) -> f32 {
    let base = keyword_score(tokens, description, tool_name);
    let name_tokens: Vec<String> = tokenize(&tool_name.to_lowercase().replace('_', " "));
    // A5: tokens DISTINTOS de verdad; `image_image` no alcanza el suelo
    // con un solo token presente contandolo dos veces.
    let mut distinct: Vec<&String> = Vec::new();
    for t in &name_tokens {
        if !distinct.contains(&t) {
            distinct.push(t);
        }
    }
    // Plural simple tambien en el nombre de la tool: el sinonimo
    // «document» debe casar con `list_documents`.
    let same_word = |a: &str, b: &str| {
        a == b
            || a.strip_suffix('s') == Some(b)
            || b.strip_suffix('s') == Some(a)
            || a.strip_suffix("es") == Some(b)
            || b.strip_suffix("es") == Some(a)
    };
    let matched = distinct
        .iter()
        .filter(|t| tokens.iter().any(|q| same_word(q, t)))
        .count();
    if matched >= 2 {
        base.max(0.55 + 0.05 * (matched as f32 - 2.0)).min(0.90)
    } else {
        base
    }
}

/// U-HUB-PRUEBA: las tools externas declaran nombre/descripción en inglés
/// (ComfyUI, Craft…) y el operador habla español: sin puente, «genera una
/// imagen» puntúa 0 contra `generate_image_workflow` (medido en vivo 0/3 ES).
/// Expansión mínima y auditable ES→EN de verbos/nombres de acción frecuentes;
/// solo se aplica al dispatch externo, no al matcher de guilds.
pub(super) fn expand_es_synonyms(tokens: Vec<String>) -> Vec<String> {
    const MAP: &[(&str, &str)] = &[
        ("genera", "generate"), ("generar", "generate"), ("generame", "generate"),
        ("crea", "create"), ("crear", "create"), ("imagen", "image"),
        ("foto", "image"), ("amplia", "upscale"), ("ampliar", "upscale"),
        ("escala", "upscale"), ("resolucion", "resolution"),
        ("anade", "append"), ("agrega", "append"), ("agregar", "append"),
        ("documento", "document"), ("bloque", "block"), ("pagina", "page"),
        ("nota", "note"), ("archivo", "file"), ("busca", "search"),
        ("buscar", "search"), ("lee", "read"), ("leer", "read"),
        ("escribe", "write"), ("escribir", "write"), ("borra", "delete"),
        ("elimina", "delete"), ("lista", "list"), ("listar", "list"),
        ("envia", "send"), ("descarga", "download"), ("sube", "upload"),
        ("convierte", "convert"), ("resume", "summarize"),
        ("traduce", "translate"), ("edita", "edit"), ("actualiza", "update"),
        ("mueve", "move"), ("copia", "copy"), ("abre", "open"),
        ("cierra", "close"), ("guarda", "save"), ("reunion", "meeting"),
    ];
    let mut out = tokens;
    let folded: Vec<String> = out.iter().map(|t| fold_es(t)).collect();
    for token in &folded {
        // Plural simple: «documentos»/«imagenes» deben llegar a
        // documento/imagen o el intent natural en espanol no puntua.
        let singular = token
            .strip_suffix("es")
            .filter(|s| MAP.iter().any(|(es, _)| es == s))
            .or_else(|| token.strip_suffix('s'))
            .unwrap_or(token);
        if let Some((_, en)) = MAP
            .iter()
            .find(|(es, _)| *es == token || *es == singular)
            && !out.iter().any(|t| t == en)
        {
            out.push(en.to_string());
        }
    }
    out
}

fn fold_es(token: &str) -> String {
    token
        .chars()
        .map(|c| match c {
            'á' | 'à' => 'a',
            'é' | 'è' => 'e',
            'í' | 'ì' => 'i',
            'ó' | 'ò' => 'o',
            'ú' | 'ù' | 'ü' => 'u',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// Nombre de servidor como frase completa, no subcadena: «craft» no debe
/// disparar dentro de «craftsmanship» ahora que nombrar el servidor tiene
/// precedencia sobre el guild interno. Correccion A3: `_` y `-` son parte
/// del nombre, no frontera: «craft» tampoco casa en `craft_notes` ni en
/// `craft-pro` (ese es otro servidor).
#[cfg(test)]
pub(super) fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    !phrase_positions(haystack, phrase).is_empty()
}

fn phrase_positions(haystack: &str, phrase: &str) -> Vec<usize> {
    if phrase.is_empty() {
        return Vec::new();
    }
    let is_name_char = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    haystack
        .match_indices(phrase)
        .filter(|(i, _)| {
            let before_ok = haystack[..*i]
                .chars()
                .next_back()
                .is_none_or(|c| !is_name_char(c));
            let after_ok = haystack[i + phrase.len()..]
                .chars()
                .next()
                .is_none_or(|c| !is_name_char(c));
            before_ok && after_ok
        })
        .map(|(i, _)| i)
        .collect()
}

async fn dispatch_to_external(
    server: &TylluanServer,
    server_name: &str,
    tokens: &[String],
    intent: &str,
    agent_id: Option<&str>,
    explicit_args: Option<&serde_json::Map<String, serde_json::Value>>,
    allowed: &(dyn Fn(&str, &str) -> bool + Sync),
) -> Option<CallToolResult> {
    let tools: Vec<(String, String)> = {
        let reg = server.registry.read().await;
        match reg.guilds.get(server_name) {
            Some(guild) => {
                if !guild.is_running() {
                    return Some(error_result(&format!(
                        "External MCP server '{server_name}' is registered but not running. Use the MCP API to restart it."
                    )));
                }
                if guild.tools.is_empty() {
                    return Some(error_result(&format!(
                        "External MCP server '{server_name}' has no tools available."
                    )));
                }
                guild
                    .tools
                    .iter()
                    .map(|t| {
                        (
                            t.name.to_string(),
                            t.description.as_deref().unwrap_or_default().to_string(),
                        )
                    })
                    .collect()
            }
            None => {
                return Some(error_result(&format!(
                    "External MCP server '{server_name}' is registered in config but not in the guild registry."
                )));
            }
        }
    };

    // A1+A3: ACL contra la tool real elegida y umbral minimo de score.
    let tool_refs: Vec<(&str, &str)> = tools
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_str()))
        .collect();
    let tool_name = match explicit_outcome(&tool_refs, tokens, &|tool| {
        allowed(server_name, tool)
    }) {
        ExplicitOutcome::Call(tool) => tool,
        ExplicitOutcome::Denied(tool) => {
            return Some(
                deny_external_call(
                    server,
                    server_name,
                    &tool,
                    intent,
                    agent_id,
                    "agent not listed for this server/tool in the ACL",
                )
                .await,
            );
        }
        ExplicitOutcome::NoMatch(best_score) => {
            let names: Vec<&str> = tools.iter().map(|(n, _)| n.as_str()).collect();
            let result = error_result(&format!(
                "You named external MCP server '{server_name}' but no tool matches the intent \
                 (best score {best_score:.2}, minimum {MIN_EXPLICIT_TOOL_SCORE:.2}). \
                 Tools available: {}. Rephrase naming the action, e.g. '{server_name} <action> …'.",
                names.join(", ")
            ));
            finalize_external_call(server, server_name, "<none>", intent, agent_id, &result, None);
            return Some(result);
        }
    };

    info!(
        "external_mcp: explicit server '{}' → tool='{}'",
        server_name, tool_name
    );
    // A4: mismo rate limiter de guild que la via interna.
    if let Some(msg) = external_rate_limit_error(&server.guild_rate_limiter, server_name) {
        let result = error_result(&msg);
        finalize_external_call(server, server_name, &tool_name, intent, agent_id, &result, None);
        return Some(result);
    }
    Some(do_external_call(server, server_name, &tool_name, intent, agent_id, explicit_args).await)
}

/// D-48: el evento `external_mcp_call` del dashboard no debe llevar el intent
/// completo (puede contener secretos o datos personales). La auditoría ya
/// recorta su preview; el dashboard usa el mismo límite de 200 caracteres.
const DASHBOARD_INTENT_MAX_CHARS: usize = 200;

fn dashboard_intent_preview(intent: &str) -> String {
    intent.chars().take(DASHBOARD_INTENT_MAX_CHARS).collect()
}

/// D-93: `tylluan_do(..., args={...})` carries explicit arguments for an
/// external tool. Optional: when absent the intent-only path applies.
pub(super) fn explicit_args_from(
    arguments: &Option<serde_json::Map<String, serde_json::Value>>,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    arguments
        .as_ref()
        .and_then(|a| a.get("args"))
        .and_then(|v| v.as_object())
}

/// D-93: `args` must be a JSON object. Silently ignoring a malformed value
/// would fall back to the intent-only path and send a guessed call.
pub(super) fn explicit_args_error(
    arguments: &Option<serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    match arguments.as_ref().and_then(|a| a.get("args")) {
        None => None,
        Some(serde_json::Value::Object(_)) => None,
        Some(other) => Some(format!(
            "args must be a JSON object with the external tool's arguments, got: {}",
            match other {
                serde_json::Value::String(_) => "a string",
                serde_json::Value::Array(_) => "an array",
                serde_json::Value::Number(_) => "a number",
                serde_json::Value::Bool(_) => "a boolean",
                serde_json::Value::Null => "null",
                serde_json::Value::Object(_) => "an object",
            }
        )),
    }
}

/// D-93 (ADR-023 P-1): the old `do_external_call` filled eight fields with the
/// same text (`command`, `query`, `text`…) without looking at the tool schema.
/// Arguments are now built from the declared `inputSchema`: explicit args are
/// validated, and an intent-only call fills only the fields the schema declares
/// and the intent actually names. If the required fields cannot be filled, the
/// caller gets an actionable error instead of a silent guess.
pub(super) fn build_external_tool_args(
    schema: &serde_json::Value,
    intent: &str,
    explicit: Option<&serde_json::Map<String, serde_json::Value>>,
    timeout_secs: u64,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let empty = serde_json::Map::new();
    let properties = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .unwrap_or(&empty);
    let required: Vec<String> = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // Two different things, and only one of them can be called blind:
    // - the tool **declares an object with no arguments** (`properties` present
    //   but empty, no `required`): call it with an empty argument set;
    // - the tool **declares no schema at all** (neither `properties` nor
    //   `required`): an intent-only call would be a guess, so it is rejected
    //   with an explicit message. Explicit args still pass through.
    let schema_declares_arguments = schema.get("properties").is_some() || schema.get("required").is_some();
    if properties.is_empty() && required.is_empty() {
        if let Some(explicit) = explicit {
            return Ok(explicit.clone());
        }
        if schema_declares_arguments {
            let mut args = serde_json::Map::new();
            if schema
                .get("properties")
                .and_then(|p| p.get("timeout_secs"))
                .is_some()
            {
                args.insert("timeout_secs".to_string(), serde_json::json!(timeout_secs));
            }
            return Ok(args);
        }
        return Err(
            "this external tool declares no inputSchema: call it again with args={...} and the arguments it expects".to_string(),
        );
    }

    if let Some(explicit) = explicit {
        let unknown: Vec<&str> = explicit
            .keys()
            .filter(|k| !properties.contains_key(*k))
            .map(String::as_str)
            .collect();
        let missing: Vec<&str> = required
            .iter()
            .filter(|k| {
                !explicit.contains_key(*k) && !(*k == "timeout_secs" && properties.contains_key("timeout_secs"))
            })
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() || !missing.is_empty() {
            let mut msg = String::from("args do not match the tool inputSchema");
            if !unknown.is_empty() {
                msg.push_str(&format!("; unknown field(s): {}", unknown.join(", ")));
            }
            if !missing.is_empty() {
                msg.push_str(&format!("; missing required field(s): {}", missing.join(", ")));
            }
            msg.push_str(&format!("; declared fields: {}", declared_fields(properties)));
            return Err(msg);
        }
        // A declared timeout still comes from the server config, never from the
        // caller: one place decides how long an external call may take.
        let mut args = explicit.clone();
        if properties.contains_key("timeout_secs") && !args.contains_key("timeout_secs") {
            args.insert("timeout_secs".to_string(), serde_json::json!(timeout_secs));
        }
        return Ok(args);
    }

    // Intent-only call: fill a declared string field only when the intent names
    // it. No shotgun, no invented fields.
    let intent_lower = intent.to_lowercase();
    let mut derived = serde_json::Map::new();
    for (name, prop) in properties {
        if name == "timeout_secs" {
            continue;
        }
        let kind = prop.get("type").and_then(|v| v.as_str()).unwrap_or("string");
        if kind != "string" {
            continue;
        }
        let name_lower = name.to_lowercase();
        let name_spaced = name_lower.replace('_', " ");
        if intent_lower.contains(&name_lower) || intent_lower.contains(&name_spaced) {
            derived.insert(name.clone(), serde_json::Value::String(intent.to_string()));
        }
    }

    if properties.contains_key("timeout_secs") && !derived.contains_key("timeout_secs") {
        derived.insert("timeout_secs".to_string(), serde_json::json!(timeout_secs));
    }

    let missing: Vec<&str> = required
        .iter()
        .filter(|k| !derived.contains_key(*k))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "cannot fill the required field(s) {} from the intent: call it again with args={{...}}; declared fields: {}",
            missing.join(", "),
            declared_fields(properties)
        ));
    }

    Ok(derived)
}

fn declared_fields(properties: &serde_json::Map<String, serde_json::Value>) -> String {
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// D-93: the timeout comes from the server's configured `timeout_ms` (stored as
/// the guild's tool timeout) and never drops below the historical 30 s.
pub(super) fn external_timeout_secs(tool_timeout: Option<std::time::Duration>) -> u64 {
    tool_timeout
        .map(|d| d.as_secs().max(1))
        .unwrap_or(30)
        .max(30)
}

/// D-96: deny an external dispatch **and** leave the audit row (criterion 4: a
/// denial is a security event, not silence).
async fn deny_external_call(
    server: &TylluanServer,
    server_name: &str,
    tool_name: &str,
    intent: &str,
    agent_id: Option<&str>,
    reason: &str,
) -> CallToolResult {
    let result = error_result(&format!(
        "ACCESS_DENIED: agent '{}' may not use external MCP server '{server_name}' ({reason}). \
         Ask the operator to add it to [security.external_acl] in tylluan.toml.",
        agent_id.unwrap_or("anonymous")
    ));
    finalize_external_call(server, server_name, tool_name, intent, agent_id, &result, None);
    result
}

/// D-93 fix (CI rojo push 251): every external dispatch leaves its audit row,
/// including the ones rejected **before** the network call (argument validation,
/// server gone). The row is written with the error status so the trail still
/// shows what the agent tried to do.
fn finalize_external_call(
    server: &TylluanServer,
    server_name: &str,
    tool_name: &str,
    intent: &str,
    agent_id: Option<&str>,
    result: &CallToolResult,
    // Oleada 5-G (M-4): argumentos reales si ya se construyeron; la
    // fila lleva su resumen redactado y G-04 juzga evidencia, no el
    // intent. Sin argumentos (denegada antes) la fila queda sin
    // resumen y el guardian la nombra no evaluada.
    args: Option<&serde_json::Value>,
) {
    // ─── M32-P1: Audit trail for external MCP calls ────────────────
    let is_error = result.is_error.unwrap_or(false);
    let result_text = result.content.iter()
        .filter_map(|c| c.as_text())
        .map(|t| t.text.clone())
        .next().unwrap_or_default();
    let guild_label = format!("external_mcp:{server_name}");

    // Activity trace in SilvaDB (agent → external server edge)
    if let Some(aid) = agent_id {
        record_activity_trace(server, aid, &guild_label, tool_name, result_text.len());
    }

    // Audit log entry (fire-and-forget via spawn_blocking)
    let audit_intent = intent.to_string();
    let audit_guild = guild_label.clone();
    let audit_tool = tool_name.to_string();
    let audit_agent = agent_id.unwrap_or("anonymous").to_string();
    let audit_success = !is_error;
    let audit_preview = result_text.chars().take(200).collect::<String>();
    let audit_args = args.cloned();
    tokio::task::spawn_blocking(move || {
        audit_or_warn_with_args(&audit_intent, &audit_guild, &audit_tool, &audit_agent, audit_success, &audit_preview, 0, false, audit_args.as_ref());
    });

    // Notify dashboard about external routing
    server.notify("external_mcp_call", serde_json::json!({
        "status": if is_error { "error" } else { "ok" },
        "server": server_name,
        "tool": tool_name,
        "agent_id": agent_id.unwrap_or("anonymous"),
        "intent": dashboard_intent_preview(intent),
        "ts": chrono::Utc::now().timestamp_millis()
    }));

}

async fn do_external_call(
    server: &TylluanServer,
    server_name: &str,
    tool_name: &str,
    intent: &str,
    agent_id: Option<&str>,
    explicit_args: Option<&serde_json::Map<String, serde_json::Value>>,
) -> CallToolResult {
    // D-93: the schema was already fetched by `tools/list`; use it instead of
    // guessing field names.
    let (schema, tool_timeout) = {
        let reg = server.registry.read().await;
        match reg.guilds.get(server_name) {
            Some(guild) => (
                guild
                    .tools
                    .iter()
                    .find(|t| t.name.as_ref() == tool_name)
                    .map(|t| serde_json::Value::Object(t.input_schema.as_ref().clone()))
                    .unwrap_or_else(|| serde_json::json!({})),
                guild.tool_timeout,
            ),
            None => {
                let result = error_result(&format!(
                    "External MCP server '{server_name}' was removed before the call completed."
                ));
                finalize_external_call(server, server_name, tool_name, intent, agent_id, &result, None);
                return result;
            }
        }
    };

    let tool_args = match build_external_tool_args(
        &schema,
        intent,
        explicit_args,
        external_timeout_secs(tool_timeout),
    ) {
        Ok(args) => serde_json::Value::Object(args),
        Err(msg) => {
            // Still a dispatch attempt: audit it with the error status.
            let result = error_result(&format!("{server_name}/{tool_name}: {msg}"));
            finalize_external_call(server, server_name, tool_name, intent, agent_id, &result, None);
            return result;
        }
    };

    let mut call_params = CallToolRequestParams::new(tool_name.to_string());
    call_params.arguments = tool_args.as_object().cloned();

    let result = {
        let reg = server.registry.read().await;
        match reg.guilds.get(server_name) {
            Some(guild) => {
                info!("external_mcp: calling '{}' tool='{}'", server_name, tool_name);
                guild.call_tool_readonly(call_params).await
            }
            None => {
                let result = error_result(&format!(
                    "External MCP server '{server_name}' was removed before the call completed."
                ));
                finalize_external_call(server, server_name, tool_name, intent, agent_id, &result, None);
                return result;
            }
        }
    };

    finalize_external_call(server, server_name, tool_name, intent, agent_id, &result, Some(&tool_args));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_intent_preview_truncates_to_200_chars() {
        let long = "a".repeat(500);
        let preview = dashboard_intent_preview(&long);
        assert_eq!(preview.chars().count(), DASHBOARD_INTENT_MAX_CHARS);
        assert_eq!(preview.len(), DASHBOARD_INTENT_MAX_CHARS);
    }

    #[test]
    fn dashboard_intent_preview_keeps_short_intent() {
        assert_eq!(
            dashboard_intent_preview("search the web"),
            "search the web"
        );
    }

    #[test]
    fn dashboard_intent_preview_counts_chars_not_bytes() {
        let long = "é".repeat(250);
        let preview = dashboard_intent_preview(&long);
        assert_eq!(preview.chars().count(), DASHBOARD_INTENT_MAX_CHARS);
        assert!(
            preview.len() > DASHBOARD_INTENT_MAX_CHARS,
            "no debe cortar por bytes ni romper UTF-8"
        );
    }

    #[test]
    fn test_tokenize_intent_for_external_mcp() {
        let tokens = tokenize("search the web for rust lang");
        assert!(tokens.contains(&"search".to_string()));
        assert!(tokens.contains(&"web".to_string()));
        assert!(tokens.contains(&"rust".to_string()));
        assert!(tokens.contains(&"lang".to_string()));
    }

    #[test]
    fn test_keyword_score_reuses_existing_logic() {
        let tokens = tokenize("search the web");
        let score = keyword_score(&tokens, "Search the web for information", "web_search");
        assert!(score > 0.4, "score should be > 0.4, got {score}");
    }

    #[test]
    fn test_keyword_score_low_for_unrelated() {
        let tokens = tokenize("compile rust project");
        let score = keyword_score(&tokens, "Search the web for information", "web_search");
        assert!(score < 0.3, "score should be < 0.3, got {score}");
    }

    // ─── U-HUB-PRUEBA: precisión del router externo (medido en vivo) ───
    // Kernel 4a321424 + MCP sintético: positivos 3/11. Los intents de abajo
    // son los que fallaron; el umbral de fase 2 es > 0.40.

    fn hub_score(intent: &str, desc: &str, tool: &str) -> f32 {
        external_tool_score(&expand_es_synonyms(tokenize(intent)), desc, tool)
    }

    #[test]
    fn u_hub_long_natural_intent_clears_threshold() {
        let score = hub_score(
            "please generate an image of a lighthouse at dawn for the presentation cover",
            "Generate an image from a text prompt with a diffusion workflow and queue the render",
            "generate_image_workflow",
        );
        assert!(score > 0.40, "intent largo con 2 tokens del nombre: {score}");
        let score = hub_score(
            "please upscale this image to higher resolution for printing",
            "Upscale an image to higher resolution with detail enhancement",
            "upscale_image",
        );
        assert!(score > 0.40, "upscale largo: {score}");
    }

    #[test]
    fn u_hub_spanish_intents_reach_english_tools() {
        assert!(hub_score(
            "genera una imagen de un faro al amanecer",
            "Generate an image from a text prompt with a diffusion workflow and queue the render",
            "generate_image_workflow",
        ) > 0.40);
        assert!(hub_score(
            "amplía esta imagen a mayor resolución",
            "Upscale an image to higher resolution with detail enhancement",
            "upscale_image",
        ) > 0.40);
        assert!(hub_score(
            "añade este bloque al documento de la reunión",
            "Append a markdown block to a document page in the notebook",
            "append_document_block",
        ) > 0.40);
    }

    #[test]
    fn u_hub_unrelated_intents_stay_below_threshold() {
        for intent in [
            "what is the weather forecast for tomorrow",
            "list files in the current directory",
            "search memory for previous decisions about the project",
        ] {
            for (desc, tool) in [
                ("Generate an image from a text prompt with a diffusion workflow", "generate_image_workflow"),
                ("Upscale an image to higher resolution with detail enhancement", "upscale_image"),
                ("Append a markdown block to a document page in the notebook", "append_document_block"),
            ] {
                let score = hub_score(intent, desc, tool);
                assert!(score <= 0.40, "{intent} vs {tool}: {score}");
            }
        }
    }

    #[test]
    fn u_hub_server_name_matches_whole_phrase_only() {
        assert!(contains_phrase("usa sintetico-hub para generar", "sintetico-hub"));
        assert!(contains_phrase("sintetico hub genera", "sintetico hub"));
        assert!(!contains_phrase("craftsmanship notes", "craft"));
        assert!(!contains_phrase("comfyui workflow", "comfy"));
    }

    // ─── Correcciones revision cruzada A1-A5 ───

    const CRAFT_TOOLS: &[(&str, &str)] = &[
        ("append_document_block", "Append a markdown block to a document page"),
        ("list_documents", "List documents in the notebook"),
        ("search_notes", "Search notes by text"),
    ];

    fn principal(role: &str, agent: &str) -> crate::transport::http::auth::Principal {
        crate::transport::http::auth::Principal {
            role: Some(role.to_string()),
            auth_kind: Some(crate::transport::http::auth::AclAuthKind::AgentToken),
            bound_agent_id: Some(agent.to_string()),
            principal_key: Some(format!("token:{agent}")),
            context: Some(crate::transport::http::auth::AclContext::HttpAuthenticated {
                role: role.to_string(),
            }),
        }
    }

    fn acl_craft(role: &str) -> crate::config::AclConfig {
        let mut acl = crate::config::AclConfig::default();
        acl.roles.insert(role.to_string(), vec!["craft".to_string()]);
        acl
    }

    /// A1: denied_tools por agente no se puentea nombrando el servidor:
    /// la ACL se comprueba contra la tool real elegida.
    #[test]
    fn a1_denied_tools_no_se_puentea_nombrando_el_servidor() {
        let mut acl = acl_craft("writer");
        acl.agent_permissions.insert(
            "agent1".to_string(),
            crate::config::AgentPermission {
                scope: "read-write".to_string(),
                denied_tools: vec!["append_document_block".to_string()],
                memory_isolation: false,
            },
        );
        let p = principal("writer", "agent1");
        let tokens = expand_es_synonyms(tokenize("craft anade este bloque al documento"));
        let outcome = explicit_outcome(CRAFT_TOOLS, &tokens, &|tool| {
            crate::transport::http::auth::principal::guild_intent_allowed(
                &p, "craft", tool, "agent1", &acl,
            )
            .is_ok()
        });
        assert_eq!(
            outcome,
            ExplicitOutcome::Denied("append_document_block".to_string()),
            "nombrar el servidor no puede ejecutar una tool denegada al agente"
        );
    }

    /// A1 (inverso): un read-only que nombra el servidor para LEER pasa;
    /// antes la pseudo-tool external_call (marcador "call") lo denegaba.
    #[test]
    fn a1_read_only_leyendo_no_es_denegado() {
        let acl = acl_craft("reader");
        let p = principal("reader", "agent1");
        let tokens = expand_es_synonyms(tokenize("craft lista los documentos"));
        let outcome = explicit_outcome(CRAFT_TOOLS, &tokens, &|tool| {
            crate::transport::http::auth::principal::guild_intent_allowed(
                &p, "craft", tool, "agent1", &acl,
            )
            .is_ok()
        });
        assert_eq!(
            outcome,
            ExplicitOutcome::Call("list_documents".to_string()),
            "read-only + tool de lectura real = permitido"
        );
        // Y el mismo read-only pidiendo escribir sigue denegado.
        let tokens = expand_es_synonyms(tokenize("craft anade este bloque al documento"));
        let outcome = explicit_outcome(CRAFT_TOOLS, &tokens, &|tool| {
            crate::transport::http::auth::principal::guild_intent_allowed(
                &p, "craft", tool, "agent1", &acl,
            )
            .is_ok()
        });
        assert_eq!(
            outcome,
            ExplicitOutcome::Denied("append_document_block".to_string())
        );
    }

    /// A2: explicit_only sin servidor nombrado => None (sin denegar);
    /// con nombre => Explicit; sin explicit_only y sin nombre => fase 2.
    #[test]
    fn a2_explicit_only_sin_nombre_devuelve_none() {
        let servers = vec!["craft".to_string()];
        assert_eq!(
            explicit_server_match("lista los ficheros del directorio", &servers),
            None
        );
        assert_eq!(dispatch_gate(true, true, None), DispatchGate::None);
        assert_eq!(
            dispatch_gate(true, true, Some("craft".to_string())),
            DispatchGate::Explicit("craft".to_string())
        );
        assert_eq!(dispatch_gate(false, true, None), DispatchGate::Phase2);
    }

    /// U-HUB-PRUEBA (ronda2): las dos ramas del interruptor del
    /// operador. Con explicit_precedence = true el servidor nombrado
    /// gana en el pre-check, antes del guild interno. Con false el
    /// pre-check devuelve None (guild interno primero) y el nombrado
    /// solo corre en el fallback tras fallar el matcher interno.
    /// Invertir o ignorar el flag pone este test rojo.
    #[test]
    fn interruptor_explicit_precedence_dos_ramas() {
        let servers = vec!["craft".to_string()];
        let matched = explicit_server_match("craft busca notas", &servers);
        assert_eq!(matched, Some("craft".to_string()));

        // true (defecto): el externo nombrado tiene precedencia.
        assert_eq!(
            dispatch_gate(true, true, matched.clone()),
            DispatchGate::Explicit("craft".to_string()),
            "con el interruptor encendido, nombrar el servidor gana al guild interno"
        );

        // false: en el pre-check no se despacha; manda el guild interno.
        assert_eq!(
            dispatch_gate(true, false, matched.clone()),
            DispatchGate::None,
            "con el interruptor apagado, el guild interno se prueba primero"
        );
        // Y tras fallar el interno (fallback), el nombrado si corre.
        assert_eq!(
            dispatch_gate(false, false, matched),
            DispatchGate::Explicit("craft".to_string()),
            "con el interruptor apagado, el externo nombrado corre tras el fallo interno"
        );
        assert_eq!(
            dispatch_gate(false, false, None),
            DispatchGate::Phase2,
            "sin nombre y tras el fallo interno, fase 2 como siempre"
        );
    }

    /// U-HUB-PRUEBA (ronda2, correccion revision cruzada): el test de
    /// arriba solo llama a `dispatch_gate` directo; pasar `true`
    /// literal en su call site dentro de `try_external_mcp_dispatch`
    /// (ignorando el interruptor) sobrevivia a la suite entera. Este
    /// atraviesa la via real con el snapshot de config inyectado:
    /// con explicit_precedence = false el pre-check (explicit_only)
    /// devuelve None aunque el servidor este nombrado, y con true
    /// entra en la via explicita (aqui se para en la denegacion por
    /// falta de contexto de autorizacion, antes de llamar a ninguna
    /// tool: Some, no None). En el fallback (explicit_only = false)
    /// el nombrado corre tambien con el interruptor apagado.
    /// Ronda 3 del TL: la LECTURA del interruptor desde la config del
    /// operador. Con `explicit_precedence = false` en el toml, el config de
    /// dispatch debe valer false; sin clave, true (configs existentes
    /// intactas). Mutacion: `explicit_precedence: true` en `from_config`.
    #[test]
    fn from_config_lee_explicit_precedence_del_operador() {
        let apagado: crate::config::TylluanConfig = toml::from_str(
            "[[external_mcp]]\nname = \"craft\"\n\n\
             [security.external_mcp]\nexplicit_precedence = false\n",
        )
        .expect("config con el interruptor apagado");
        assert!(
            !ExternalMcpDispatchConfig::from_config(&apagado).explicit_precedence,
            "explicit_precedence = false del operador debe llegar al dispatch"
        );
        let sin_clave: crate::config::TylluanConfig =
            toml::from_str("[security]\n").expect("config sin la clave");
        assert!(
            ExternalMcpDispatchConfig::from_config(&sin_clave).explicit_precedence,
            "sin clave, el defecto es true"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn precheck_respeta_interruptor_explicit_precedence() {
        let silva = std::sync::Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        );
        let server = super::super::base_test_server(silva).await;
        let config = |explicit_precedence: bool| ExternalMcpDispatchConfig {
            servers: vec!["craft".to_string()],
            acl: crate::config::ExternalAclConfig::default(),
            explicit_precedence,
        };
        let intent = "craft busca notas";
        let texto = |r: &CallToolResult| {
            r.content
                .iter()
                .filter_map(|c| c.as_text())
                .map(|t| t.text.clone())
                .collect::<String>()
        };

        // Interruptor apagado: el pre-check no despacha al externo
        // nombrado; manda el guild interno primero.
        let apagado = try_external_mcp_dispatch(
            &server, intent, Some("agent1"), None, true, config(false),
        )
        .await;
        assert!(
            apagado.is_none(),
            "con explicit_precedence = false el pre-check debe devolver None, no despachar a craft"
        );

        // Interruptor encendido (defecto): el nombrado entra en la
        // via explicita antes que el guild interno.
        let encendido = try_external_mcp_dispatch(
            &server, intent, Some("agent1"), None, true, config(true),
        )
        .await
        .expect("con explicit_precedence = true el pre-check entra en la via explicita");
        assert_eq!(encendido.is_error, Some(true), "{}", texto(&encendido));
        assert!(
            texto(&encendido).contains("ACCESS_DENIED:"),
            "sin contexto de autorizacion la via explicita deniega, no devuelve None: {}",
            texto(&encendido)
        );

        // Fallback tras fallar el matcher interno: con el interruptor
        // apagado el nombrado si corre.
        let fallback = try_external_mcp_dispatch(
            &server, intent, Some("agent1"), None, false, config(false),
        )
        .await
        .expect("en el fallback el externo nombrado corre aunque el interruptor este apagado");
        assert!(
            texto(&fallback).contains("ACCESS_DENIED:"),
            "{}",
            texto(&fallback)
        );
    }

    /// A3: longest-match y frontera `_`/`-` como parte del nombre.
    #[test]
    fn a3_longest_match_y_frontera_guion() {
        let servers = vec!["craft".to_string(), "craft-pro".to_string()];
        assert_eq!(
            explicit_server_match("craft-pro genera una imagen", &servers),
            Some("craft-pro".to_string()),
            "gana el nombre mas largo, no el primero en config"
        );
        assert_eq!(
            explicit_server_match("craft genera una imagen", &servers),
            Some("craft".to_string())
        );
        let solo_craft = vec!["craft".to_string()];
        assert_eq!(
            explicit_server_match("craft-pro genera una imagen", &solo_craft),
            None,
            "craft no casa dentro de craft-pro"
        );
        assert_eq!(
            explicit_server_match("revisa craft_notes por favor", &solo_craft),
            None,
            "craft no casa dentro de craft_notes"
        );
    }

    /// A3: negacion simple; la mencion negada no secuestra el intent,
    /// pero una mencion positiva posterior si invoca.
    #[test]
    fn a3_negacion_simple_no_secuestra() {
        let servers = vec!["craft".to_string()];
        for intent in [
            "no uses craft, lista los ficheros",
            "sin usar craft lista los ficheros",
            "evita craft y lista los ficheros",
            "do not use craft, list the files",
            "never use craft for this",
        ] {
            assert_eq!(
                explicit_server_match(intent, &servers),
                None,
                "{intent}"
            );
        }
        assert_eq!(
            explicit_server_match("no uses craft para esto, usa craft busca notas", &servers),
            Some("craft".to_string()),
            "la segunda mencion positiva si invoca"
        );
        assert_eq!(
            explicit_server_match("usa craft busca notas", &servers),
            Some("craft".to_string())
        );
    }

    /// A3: mencion sin tool que case no llama a ciegas (umbral minimo);
    /// nombrar servidor + accion si llama aunque el intent sea corto.
    #[test]
    fn a3_umbral_minimo_de_tool() {
        let tokens = expand_es_synonyms(tokenize("busca en memoria que dijo craft ayer"));
        let outcome = explicit_outcome(CRAFT_TOOLS, &tokens, &|_| true);
        assert!(
            matches!(outcome, ExplicitOutcome::NoMatch(s) if s < MIN_EXPLICIT_TOOL_SCORE),
            "mencion de pasada sin tool que case: {outcome:?}"
        );
        let tokens = expand_es_synonyms(tokenize("craft busca"));
        let outcome = explicit_outcome(CRAFT_TOOLS, &tokens, &|_| true);
        assert_eq!(
            outcome,
            ExplicitOutcome::Call("search_notes".to_string()),
            "servidor nombrado + verbo de la tool supera el umbral"
        );
    }

    /// U-HUB-PRUEBA extra TL (ronda6-3): 2 tools registradas, 1 visible
    /// tras ACL, intent que solo nombra el servidor (score 0): NO se
    /// despacha a la visible. El atajo de una sola tool cuenta registradas,
    /// no visibles (fail-closed). Mutacion: contar visibles
    /// (`tools.iter().filter(|(n, _)| allowed(n)).count() > 1`) despacharia
    /// a la visible y pone este test rojo.
    #[test]
    fn u_hub_prueba_dos_registradas_una_visible_no_despacha() {
        let tokens = expand_es_synonyms(tokenize("mb7srv"));
        // Visible primero: la mejor (empate a 0) esta permitida, pero hay
        // otra registrada denegada -> umbral, sin despacho.
        let tools: &[(&str, &str)] = &[
            ("mb7_visible", "Visible probe tool"),
            ("mb7_oculta", "Hidden probe tool"),
        ];
        let outcome = explicit_outcome(tools, &tokens, &|tool| tool == "mb7_visible");
        assert!(
            matches!(outcome, ExplicitOutcome::NoMatch(s) if s < MIN_EXPLICIT_TOOL_SCORE),
            "2 registradas/1 visible sin accion no debe despachar: {outcome:?}"
        );
        // Denegada primero: fail-closed Denied, sin caer a la visible.
        let tools_rev: &[(&str, &str)] = &[
            ("mb7_oculta", "Hidden probe tool"),
            ("mb7_visible", "Visible probe tool"),
        ];
        let outcome = explicit_outcome(tools_rev, &tokens, &|tool| tool == "mb7_visible");
        assert_eq!(
            outcome,
            ExplicitOutcome::Denied("mb7_oculta".to_string()),
            "la denegada manda y no se cae a la visible"
        );
    }

    /// A4: la via externa consume el mismo rate limiter de guild.
    #[test]
    fn a4_rate_limiter_en_via_externa() {
        let limiter = crate::security::rate_limiter::RateLimiter::new(Some(1));
        assert!(external_rate_limit_error(&limiter, "craft").is_none());
        let msg = external_rate_limit_error(&limiter, "craft").expect("segunda llamada frenada");
        assert!(msg.contains("RATE_LIMITED:"), "{msg}");
        assert!(msg.contains("craft"), "{msg}");
    }

    /// A4 (ronda2, correccion TL): el test de arriba solo prueba el
    /// helper; desactivar la llamada al limiter dentro de
    /// `dispatch_to_external` (mutacion `if false &&`) no ponia nada
    /// rojo. Este ejercita el dispatch explicito real nombrando el
    /// servidor hasta superar el limite: la primera llamada pasa el
    /// limiter (y muere en el proxy sintetico sin conectar, loopback
    /// puerto 9) y la segunda debe volver RATE_LIMITED sin llegar a
    /// la tool. Si se quita el limiter de la via explicita, la
    /// segunda tambien llega al proxy y este test cae.
    #[tokio::test(flavor = "multi_thread")]
    async fn a4_dispatch_explicito_respeta_rate_limiter() {
        let silva = std::sync::Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        );
        let mut server = super::super::base_test_server(silva).await;
        server.guild_rate_limiter = std::sync::Arc::new(
            crate::security::rate_limiter::RateLimiter::new(Some(1)),
        );
        let tool = Tool::new(
            "search_notes".to_string(),
            "Search notes by text".to_string(),
            std::sync::Arc::new(
                serde_json::json!({"type": "object", "properties": {}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        );
        server.registry.write().await.guilds.insert(
            "craft".to_string(),
            crate::registry::guild_process::GuildProcess::for_test_running(
                "craft",
                vec![tool],
            ),
        );

        let intent = "craft busca notas";
        let tokens = expand_es_synonyms(tokenize(intent));
        let allowed = |_: &str, _: &str| true;
        let texto = |r: &CallToolResult| {
            r.content
                .iter()
                .filter_map(|c| c.as_text())
                .map(|t| t.text.clone())
                .collect::<String>()
        };

        let primera = dispatch_to_external(
            &server, "craft", &tokens, intent, Some("agent1"), None, &allowed,
        )
        .await
        .expect("la via explicita responde");
        assert!(
            !texto(&primera).contains("RATE_LIMITED:"),
            "la primera llamada esta dentro del limite: {}",
            texto(&primera)
        );

        let segunda = dispatch_to_external(
            &server, "craft", &tokens, intent, Some("agent1"), None, &allowed,
        )
        .await
        .expect("la via explicita responde");
        assert_eq!(segunda.is_error, Some(true), "{}", texto(&segunda));
        assert!(
            texto(&segunda).contains("RATE_LIMITED:"),
            "superado el limite, el dispatch explicito debe frenar: {}",
            texto(&segunda)
        );
        assert!(texto(&segunda).contains("craft"), "{}", texto(&segunda));
    }

    /// A5: tokens repetidos en el nombre no inflan el suelo de score.
    #[test]
    fn a5_score_sin_doble_conteo_de_tokens() {
        let score = hub_score(
            "image please",
            "unrelated description words here",
            "image_image",
        );
        assert!(
            score < 0.55,
            "un solo token distinto no alcanza el suelo 0,55: {score}"
        );
    }
}

#[cfg(test)]
mod d93_tests {
    use super::*;

    fn schema() -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "query": {"type": "string"}
            },
            "required": ["path"]
        })
    }

    fn args(pairs: &[(&str, &str)]) -> serde_json::Map<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), serde_json::json!(v)))
            .collect()
    }

    #[test]
    fn d93_explicit_args_are_validated_against_the_schema() {
        let ok = build_external_tool_args(&schema(), "whatever", Some(&args(&[("path", "/tmp")])), 30)
            .expect("a declared required field must pass");
        assert_eq!(ok.get("path").unwrap(), "/tmp");

        let err = build_external_tool_args(&schema(), "whatever", Some(&args(&[("q", "x")])), 30)
            .unwrap_err();
        assert!(err.contains("unknown field(s): q"), "{err}");
        assert!(err.contains("missing required field(s): path"), "{err}");
        assert!(err.contains("declared fields: path, query"), "{err}");
    }

    /// The old `do_external_call` map (command/intent/query/text/content/prompt/
    /// message/input) must be rejected now, not silently forwarded.
    #[test]
    fn d93_legacy_shotgun_args_are_rejected() {
        let legacy = args(&[
            ("command", "x"),
            ("intent", "x"),
            ("query", "x"),
            ("text", "x"),
            ("content", "x"),
            ("prompt", "x"),
            ("message", "x"),
            ("input", "x"),
        ]);
        let err = build_external_tool_args(&schema(), "x", Some(&legacy), 30).unwrap_err();
        assert!(err.contains("unknown field(s):"), "{err}");
    }

    /// Intent-only: only declared fields the intent names are filled, never the
    /// eight-field shotgun.
    #[test]
    fn d93_intent_only_fills_declared_fields() {
        let out = build_external_tool_args(&schema(), "read the path now", None, 30)
            .expect("path is declared and named in the intent");
        assert_eq!(out.len(), 1, "no invented fields: {out:?}");
        assert_eq!(out.get("path").unwrap(), "read the path now");
    }

    #[test]
    fn d93_underivable_required_field_asks_for_args() {
        let err = build_external_tool_args(&schema(), "hello there", None, 30).unwrap_err();
        assert!(err.contains("cannot fill the required field(s) path"), "{err}");
        assert!(err.contains("args={...}"), "{err}");
    }

    /// D-93: a tool that **declares no arguments** (`properties: {}`) is called
    /// with an empty argument set — never with the invented eight fields.
    #[test]
    fn d93_tool_without_arguments_is_called_with_empty_args() {
        let no_args = serde_json::json!({"type": "object", "properties": {}});
        let out = build_external_tool_args(&no_args, "do it", None, 30)
            .expect("a declared tool with no arguments must be callable");
        assert!(out.is_empty(), "nothing invented: {out:?}");

        let with_timeout =
            serde_json::json!({"type": "object", "properties": {"timeout_secs": {"type": "integer"}}});
        let out = build_external_tool_args(&with_timeout, "do it", None, 45).expect("timeout declared");
        assert_eq!(out.get("timeout_secs").unwrap(), 45);
    }

    /// D-93: **no schema at all** cannot be called from an intent: it is a guess.
    /// Explicit args still pass through.
    #[test]
    fn d93_absent_schema_requires_explicit_args() {
        let absent = serde_json::json!({});
        let err = build_external_tool_args(&absent, "do it", None, 30).unwrap_err();
        assert!(err.contains("declares no inputSchema"), "{err}");
        let ok = build_external_tool_args(&absent, "do it", Some(&args(&[("anything", "1")])), 30)
            .expect("explicit args pass through");
        assert_eq!(ok.get("anything").unwrap(), "1");
    }

    /// D-93: with explicit args, a declared `timeout_secs` is still filled from
    /// the server config instead of being demanded from the caller.
    #[test]
    fn d93_explicit_args_get_the_configured_timeout() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "timeout_secs": {"type": "integer"}},
            "required": ["path", "timeout_secs"]
        });
        let out = build_external_tool_args(&schema, "x", Some(&args(&[("path", "/tmp")])), 45)
            .expect("the configured timeout fills the declared field");
        assert_eq!(out.get("timeout_secs").unwrap(), 45);
        assert_eq!(out.get("path").unwrap(), "/tmp");
    }

    /// D-93: a malformed `args` value is an error, not a silent fall back to the
    /// intent-only path.
    #[test]
    fn d93_malformed_args_are_reported() {
        let mut arguments = serde_json::Map::new();
        arguments.insert("args".into(), serde_json::json!("path=/tmp"));
        let msg = explicit_args_error(&Some(arguments)).expect("a string is not a valid args");
        assert!(msg.contains("JSON object"), "{msg}");

        let mut ok = serde_json::Map::new();
        ok.insert("args".into(), serde_json::json!({"path": "/tmp"}));
        assert!(explicit_args_error(&Some(ok)).is_none());
        assert!(explicit_args_error(&None).is_none());
    }

    #[test]
    fn d93_timeout_comes_from_config_and_never_drops_below_30() {
        assert_eq!(external_timeout_secs(None), 30);
        assert_eq!(
            external_timeout_secs(Some(std::time::Duration::from_millis(5_000))),
            30
        );
        assert_eq!(
            external_timeout_secs(Some(std::time::Duration::from_millis(45_000))),
            45
        );

        let with_timeout = serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "timeout_secs": {"type": "integer"}},
            "required": ["timeout_secs"]
        });
        let out = build_external_tool_args(
            &with_timeout,
            "read the path",
            None,
            external_timeout_secs(Some(std::time::Duration::from_millis(45_000))),
        )
        .expect("timeout_secs is declared, so it can be filled");
        assert_eq!(out.get("timeout_secs").unwrap(), 45);
    }
}
