//! D-22c — resolucion y ejecucion de la llamada de `tylluan_do`.
//!
//! Movido tal cual desde `handler_do/mod.rs` (mismo texto, salvo `use` y
//! visibilidad): `ResolvedToolCall`, `resolve_and_prepare_tool_call` (Stage 1) y
//! `execute_guild_call_with_progress` (Stage 2).

use rmcp::model::*;
use tracing::{info, warn};

use super::TylluanServer;
use super::error_prefixes;
use super::external_mcp;
use super::guild_args;
use super::coloquio_utils::{_parse_coloquio_pagination, parse_coloquio_intent};
use super::is_bash_state_intent;
use super::outcome::penalize_lesson_fn;
use super::routing::resolve_guild_name;
use crate::transport::server::utils::{extract_command_from_intent, extract_path_from_intent, extract_url_from_intent};
use crate::registry::proxy::error_result;

/// Resolved tool call returned by `resolve_and_prepare_tool_call`.
pub(super) struct ResolvedToolCall {
    pub(super) guild_name: String,
    pub(super) tool_name: String,
    pub(super) tool_args: serde_json::Value,
    pub(super) routing_trace: Vec<String>,
    pub(super) call_params: CallToolRequestParams,
}

/// ADR-033 R1 (D198): qué parte del mapa de `tylluan_do` se valida contra el
/// esquema de la tool.
///
/// `arguments` es el mapa **completo** del handler (`intent`, `guild`,
/// `agent_id`, `remember`, `plan`…, ver `mod.rs:174-186`). Los argumentos de la
/// tool son el sub-objeto `args`, la misma regla que el camino externo
/// (`external_mcp::explicit_args_from`). Pasar el mapa entero marcaba `intent` y
/// `guild` como «unknown field» y habría convertido en error toda llamada en
/// lenguaje natural a un guild con esquema declarado.
fn finalize_guild_args(
    schema: &serde_json::Value,
    draft: &serde_json::Value,
    arguments: &Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<guild_args::FinalArgs, String> {
    guild_args::finalize(schema, draft, external_mcp::explicit_args_from(arguments))
}

/// Esquema de entrada de la tool `name` dentro de las tools que declara el gremio.
///
/// D4975: el esquema y el nombre de la tool tienen que ir juntos. El router elige
/// la tool por parecido ANTES de que el bloque de `coloquio` la reescriba según el
/// intent, así que validar con el esquema viejo mandaba a los clientes un
/// `MISSING_ARGS` por un campo (`agent_id`) que la tool que se iba a llamar ni
/// siquiera exige.
fn pick_tool_schema(tools: &[rmcp::model::Tool], name: &str) -> Option<serde_json::Value> {
    tools
        .iter()
        .find(|t| t.name.as_ref() == name)
        .map(|t| serde_json::Value::Object((*t.input_schema).clone()))
}


/// Returns early-`Err(CallToolResult)` for soft failures (ACL, rate-limit,
/// missing guild/tool). On `Ok` all downstream code can assume the call is
/// safe and prepared.
#[allow(clippy::result_large_err)] // Err frio (denegacion en llano); boxear CallToolResult en 3 firmas internas no aporta (oleada2 clippy)
pub(super) async fn resolve_and_prepare_tool_call(
    server: &TylluanServer,
    routing_intent: &str,
    intent: &str,
    effective_intent: &str,
    guild_hint: &Option<String>,
    agent_id: &Option<String>,
    arguments: &Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<ResolvedToolCall, CallToolResult> {
    // U-HUB-PRUEBA: nombrar un servidor MCP externo activo en el intent es
    // una decisión del operador y tiene precedencia sobre el guild interno.
    // Antes el dispatch externo solo corría si el matcher interno fallaba,
    // así que «sintetico-hub generate image workflow» lo robaba el guild
    // `comfy_ui` (medido en vivo contra kernel 4a321424).
    // Ronda2: esa precedencia es interruptor del operador
    // ([security.external_mcp] explicit_precedence, defecto true); con
    // false este pre-check devuelve None y manda el guild interno primero,
    // con el externo nombrado solo en el fallback de abajo.
    if guild_hint.is_none()
        && let Some(config) =
            external_mcp::ExternalMcpDispatchConfig::from_cached_config().await
        && let Some(result) = external_mcp::try_external_mcp_dispatch(
            server,
            intent,
            agent_id.as_deref(),
            external_mcp::explicit_args_from(arguments),
            true,
            config,
        )
        .await
    {
        info!("tylluan_do: dispatched to explicitly named external MCP server");
        return Err(result);
    }

    let (guild_name, routing_trace) = match resolve_guild_name(server, routing_intent, guild_hint.clone(), agent_id.as_deref()).await {
        Ok((name, trace)) => (name, trace),
        Err(initial_err) => {
            if guild_hint.is_none()
                && let Some(msg) = external_mcp::explicit_args_error(arguments)
            {
                return Err(error_result(&format!("{}{msg}", error_prefixes::MISSING_ARGS)));
            }
            if guild_hint.is_none()
                && let Some(config) =
                    external_mcp::ExternalMcpDispatchConfig::from_cached_config().await
                && let Some(result) = external_mcp::try_external_mcp_dispatch(
                    server,
                    intent,
                    agent_id.as_deref(),
                    external_mcp::explicit_args_from(arguments),
                    false,
                    config,
                ).await {
                    info!("tylluan_do: dispatched to external MCP server");
                    return Err(result);
                }
            return Err(initial_err);
        }
    };

    if let Err(msg) = server.guild_rate_limiter.check_and_record(&guild_name) {
        warn!("Guild rate limit exceeded for '{}': {}", guild_name, msg);
        return Err(error_result(&format!(
            "{} Rate limit for guild '{guild_name}' exceeded. Try again later.",
            error_prefixes::RATE_LIMITED
        )));
    }

    if let Ok(config_lock) = crate::config::TylluanConfig::load_cached() {
        let cfg = config_lock.read().await;
        let acl = &cfg.security.acl;
        // D-68: the gate runs whenever an HTTP role is present, not only when
        // [security.acl.roles] is non-empty. No role means a direct/internal
        // invocation, not an HTTP caller with the default role.
        if let Some(role) = crate::transport::http::auth::current_acl_role()
            && !crate::transport::http::auth::acl_can_access(&role, &guild_name, acl)
        {
            let msg = format!(
                "ACCESS_DENIED: role '{role}' does not have access to guild '{guild_name}'. \
                 Contact your administrator to update [security.acl] in tylluan.toml."
            );
            warn!("{}", msg);
            return Err(error_result(&msg));
        }
        if !acl.agent_permissions.is_empty() {
            let aid = agent_id.as_deref().unwrap_or("anonymous");
            if aid != "anonymous"
                && let Some(msg) = crate::transport::http::auth::check_agent_id_tool_allowed(aid, "tylluan_do", acl) {
                    return Err(error_result(&msg));
                }
        }

        // D-96: an external MCP server is also a guild, so naming it in
        // `guild_hint` (or resolving it directly) would otherwise skip the
        // external ACL, which only ran on the dispatch fallback path.
        // A-06: la ACL externa mira la identidad AUTENTICADA (bound o
        // canónica), no el nombre declarado que el llamador elija.
        let principal_ext = crate::transport::http::auth::Principal::capture();
        let ext_identity = if principal_ext.is_operator() {
            agent_id.clone()
        } else if let Some(bound) = &principal_ext.bound_agent_id {
            Some(bound.clone())
        } else {
            Some(principal_ext.canonical_agent_id())
        };
        if cfg.external_mcp.iter().any(|e| e.name == guild_name)
            && !cfg.security.external_acl.allows(ext_identity.as_deref(), &guild_name)
        {
            let aid = agent_id.as_deref().unwrap_or("anonymous");
            let msg = format!(
                "ACCESS_DENIED: agent '{aid}' may not use external MCP server '{guild_name}'. \
                 Ask the operator to add it to [security.external_acl] in tylluan.toml."
            );
            warn!("{}", msg);
            crate::transport::server::handler_do::audit_or_warn(
                intent,
                &format!("external_mcp:{guild_name}"),
                "tylluan_do",
                aid,
                false,
                "denied by [security.external_acl] (guild path)",
                0,
                false,
            );
            return Err(error_result(&msg));
        }
    }

    if let Err(e) = crate::registry::guild_process::ensure_guild_running_shared(&server.registry, &guild_name).await {
        penalize_lesson_fn(intent, server.silva.clone());
        return Err(error_result(&format!(
            "{} Failed to start guild '{guild_name}': {e}",
            error_prefixes::START_FAILED
        )));
    }

    // ADR-033 R1: además del nombre de la tool se trae su **esquema** declarado,
    // que es lo que decide qué argumentos existen (ver `guild_args::finalize`).
    // El router elige la tool por parecido; para `coloquio` el nombre se reescribe más
    // abajo según el intent. El esquema se busca DESPUÉS de esa decisión (D4975): buscarlo
    // aquí dejaba una asignación muerta y, peor, validaba contra la tool equivocada.
    let mut tool_name = {
        let reg = server.registry.read().await;
        if let Some(guild) = reg.guilds.get(&guild_name) {
            pick_tool_by_keywords(&guild.tools, effective_intent)
        } else { String::new() }
    };

    if tool_name.is_empty() {
        penalize_lesson_fn(intent, server.silva.clone());
        return Err(error_result(&format!(
            "{} Guild '{guild_name}' has no tools.",
            error_prefixes::NO_TOOLS
        )));
    }

    let order = (tool_name == "file_write").then(|| write_order(intent)).flatten();
    let path_hint = match &order {
        Some((destino, _)) => destino.clone(),
        None if tool_name == "file_write" => ".".to_string(),
        None => extract_path_from_intent(intent),
    };
    let url_hint = extract_url_from_intent(intent).unwrap_or_default();
    let mut tool_args = serde_json::json!({
        "command": intent, "intent": intent, "task": intent,
        "query": intent, "text": intent, "content": intent,
        "prompt": intent, "message": intent, "input": intent,
        "server_url": url_hint, "url": url_hint,
        "timeout_secs": 30, "language": "", "depth": 2, "max_results": 50,
    });
    if let Some(aid) = agent_id {
        tool_args["agent_id"] = serde_json::Value::String(aid.clone());
    }
    // La peticion nunca se guarda como contenido de un fichero.
    if tool_name == "file_write"
        && let Some(obj) = tool_args.as_object_mut()
    {
        match &order {
            Some((_, contenido)) => obj.insert("content".into(), contenido.clone().into()),
            None => obj.remove("content"),
        };
    }
    if path_hint != "." {
        let safe_path = if std::path::Path::new(&path_hint).is_dir() {
            &path_hint
        } else {
            "."
        };
        let project_hint = {
            let mut p = path_hint.replace(['/', '\\'], "-").replace(':', "");
            while p.contains("--") { p = p.replace("--", "-"); }
            p.trim_matches('-').to_string()
        };
        if let Some(obj) = tool_args.as_object_mut() {
            for (clave, valor) in path_derived_fields(&path_hint, safe_path, &project_hint) {
                obj.insert(clave, serde_json::Value::String(valor));
            }
        }
    }

    if (guild_name == "bash" || guild_name == "git")
        && let Some(obj) = tool_args.as_object_mut() {
            // Same root cause as the limit/offset fix above: `tool_args` is
            // built fresh from the intent string and a fixed field set, so a
            // structured `command` argument the caller passed directly to
            // tylluan_do was silently overwritten by the text-extracted one.
            // Prefer the explicit argument; fall back to text parsing.
            let explicit_command = arguments.as_ref()
                .and_then(|a| a.get("command"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty());
            let clean = explicit_command
                .map(str::to_string)
                .unwrap_or_else(|| extract_command_from_intent(intent).to_string());
            obj.insert("command".to_string(), serde_json::Value::String(clean));
        }

    if guild_name == "bash" && tool_name != "bash_execute" && !is_bash_state_intent(intent) {
        let old_tool = tool_name.clone();
        tool_name = "bash_execute".to_string();
        tracing::debug!(
            "bash: overriding tool '{}' -> 'bash_execute' (intent '{}' is a command, not a state op)",
            old_tool, intent
        );
    }

    if guild_name == "coloquio" {
        let (mut channel_id, content_or_name, tool_hint) = parse_coloquio_intent(intent);

        if channel_id.is_none() && intent.contains(':') {
            let parts: Vec<&str> = intent.splitn(2, ':').collect();
            if parts.len() == 2 {
                let before_words: Vec<&str> = parts[0].split_whitespace().collect();
                if let Some(last_word) = before_words.last() {
                    let candidate = last_word.trim().to_lowercase();
                    if candidate.len() >= 2 && candidate != "coloquio" && candidate != "canal" {
                        channel_id = Some(candidate);
                    }
                }
            }
        }

        tool_name = match tool_hint {
            "post" => "post_to_channel",
            "read" => "read_channel",
            "list" => "list_channels",
            "create" => "create_channel",
            _ => {
                let lower = intent.to_lowercase();
                if !lower.contains(':')
                    || lower.contains("lee") || lower.contains("leer")
                    || lower.contains("read") || lower.contains("ver ")
                    || lower.contains("mostrar") || lower.contains("lista")
                {
                    "read_channel"
                } else {
                    "post_to_channel"
                }
            },
        }.to_string();
        if let Some(obj) = tool_args.as_object_mut() {
            // Same root cause as the limit/offset fix: prefer structured
            // arguments the caller passed to tylluan_do; fall back to
            // parsing the intent text (keeps natural-language phrasing
            // like "post to coloquio general: ..." working unchanged).
            let explicit_channel = arguments.as_ref()
                .and_then(|a| a.get("channel_id"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty());
            if let Some(cid) = explicit_channel.or(channel_id.as_deref()) {
                obj.insert("channel_id".to_string(), serde_json::Value::String(cid.to_string()));
            }
            let explicit_content = arguments.as_ref()
                .and_then(|a| a.get("content"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty());
            if let Some(cn) = explicit_content.or(content_or_name.as_deref()) {
                obj.insert("content".to_string(), serde_json::Value::String(cn.to_string()));
                obj.insert("message".to_string(), serde_json::Value::String(cn.to_string()));
                obj.insert("intent".to_string(), serde_json::Value::String(cn.to_string()));
            }
            if tool_hint == "read" {
                // REAL BUG FIX: pagination used to come ONLY from regex-parsing
                // the `intent` text (e.g. "offset 150" written in the sentence).
                // Any real, structured `limit`/`offset` argument the caller
                // passed directly to tylluan_do -- exactly what a normal MCP
                // tool call looks like -- was silently discarded, because
                // `tool_args` above is built fresh from the intent string and
                // a fixed field set, never consulting the original `arguments`
                // map. Found live: an offset argument passed structurally to
                // tylluan_do(guild="coloquio", command=<channel>, offset=150)
                // never took effect, always falling back to offset=0. Now
                // prefer an explicit numeric argument when the caller supplied
                // one; only fall back to text-parsing the intent when they
                // didn't (keeps the natural-language "offset 150" / "desde
                // turno 150" phrasing working exactly as before).
                let explicit_limit = arguments.as_ref().and_then(|a| a.get("limit")).and_then(|v| v.as_i64());
                let explicit_offset = arguments.as_ref().and_then(|a| a.get("offset")).and_then(|v| v.as_i64());
                let (text_limit, text_offset) = _parse_coloquio_pagination(intent);
                let limit = explicit_limit.unwrap_or(text_limit);
                let offset = explicit_offset.unwrap_or(text_offset);
                if limit > 0 { obj.insert("limit".to_string(), serde_json::Value::Number(limit.into())); }
                if offset > 0 { obj.insert("offset".to_string(), serde_json::Value::Number(offset.into())); }
                // Same root cause again: `turn` and `full` are new params on
                // read_channel() (guilds/core/coloquio.py) added to fix a real
                // truncation gap (every message body hard-capped at 400 chars
                // with no way to request the full text via MCP). Found live
                // 2026-08-21: turn=141 passed to tylluan_do silently had no
                // effect for the exact same reason offset/limit didn't before
                // this file's earlier fix -- forward them the same way.
                let explicit_turn = arguments.as_ref().and_then(|a| a.get("turn")).and_then(|v| v.as_i64());
                if let Some(t) = explicit_turn.filter(|t| *t > 0) {
                    obj.insert("turn".to_string(), serde_json::Value::Number(t.into()));
                }
                let explicit_full = arguments.as_ref().and_then(|a| a.get("full")).and_then(|v| v.as_bool());
                if explicit_full == Some(true) {
                    obj.insert("full".to_string(), serde_json::Value::Bool(true));
                }
            }
            if !obj.contains_key("author_id") {
                // Same root cause: prefer an explicit `author_id` argument;
                // fall back to "author X" in the intent text, then to the
                // caller's agent_id.
                let explicit_author = arguments.as_ref()
                    .and_then(|a| a.get("author_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty());
                if let Some(aid) = explicit_author {
                    obj.insert("author_id".to_string(), serde_json::Value::String(aid.to_string()));
                } else if !intent.to_lowercase().contains("author ")
                    && let Some(aid) = agent_id.as_deref().filter(|a| !a.trim().is_empty()) {
                        obj.insert("author_id".to_string(), serde_json::Value::String(aid.to_string()));
                    }
            }
        }
    }

    // D4975 (H-20261121-COLOQUIO-POST, 2026-11-22): el esquema con el que se valida
    // tiene que ser el de la tool que se va a llamar **de verdad**. Para `coloquio` el
    // nombre se decide con el intent (`post`/`read`/`list`…, bloque de arriba) DESPUÉS
    // de que el router eligiera por parecido, así que «post to coloquio …» se validaba
    // contra el esquema de `post_to_coloquio` —que exige `agent_id`, `channel_id` y
    // `message`— y moría con `MISSING_ARGS: cannot fill the required field(s) agent_id`
    // ANTES de llegar al gremio. Medido en instancia propia: el mismo intent falla con
    // 41 y con 344 caracteres, o sea que el tamaño no tenía nada que ver.
    let tool_schema = {
        let reg = server.registry.read().await;
        reg.guilds.get(&guild_name).and_then(|g| pick_tool_schema(&g.tools, &tool_name))
    };

    // Pre-execution required_args hard-fail gate REMOVED for text-backfilled args
    // (2026-10-08, architectural fix for simple-harness MCP clients -- Hermes/Qwen
    // Desktop could not recover from this; see Coloquio thread of that date).
    //
    // Root cause: the old gate used ITS OWN rigid prefix-matching (coloquio_utils's
    // READ_PREFIXES et al.) to decide whether an arg was "provided" -- far more
    // rigid than the natural-language fallback parsing each guild's own Python
    // tool already has (confirmed: bash.py `command or intent`, coloquio.py
    // `_extract_channel_and_rest`, websearch.py, deep_web_research.py,
    // code_reviewer.py). A client phrasing a request in a way the gate's narrow
    // prefix list didn't recognize got a hard MISSING_ARGS failure even though the
    // guild tool it never reached would have handled it fine.
    //
    // Audited before removal: of the ~30 guilds declaring required_args, every
    // value EXCEPT `path` and `channel_id` is unconditionally backfilled above
    // with the raw intent text (`"command": intent, "query": intent, "prompt":
    // intent, "url": url_hint, ...`) -- never empty, so the old gate was already
    // a near-no-op for those. `channel_id` guilds (coloquio family) return a
    // clean in-band error on empty input (confirmed in coloquio.py), so no gate
    // is needed there either.
    //
    // `path` is different and kept gated below: when `extract_path_from_intent`
    // finds nothing, `path_hint == "."` and the block above DELIBERATELY skips
    // setting "path"/"directory"/"cwd" at all -- which would let several guilds'
    // OWN Python defaults (`path: str = "."`, confirmed in git.py/code.py) silently
    // execute against the kernel's own working directory instead of failing loudly.
    // That silent-wrong-location risk is real (git_add, code_graph, audit, ingest,
    // etc. all require "path"), so it keeps an explicit, narrow refusal.
    if let Some(guild_desc) = server.matcher.available_guilds()
        .iter().find(|g| g.name == guild_name)
        && guild_desc.required_args.iter().any(|a| a == "path")
        && path_hint == "."
    {
        return Err(error_result(&format!(
            "{} Error: guild '{guild_name}' needs a file/directory path, and none could be \
             extracted from the intent text. Provide one explicitly: \
             tylluan_do(intent='...', path='<path>'). Refusing rather than silently \
             operating on the kernel's own working directory.",
            error_prefixes::MISSING_ARGS
        )));
    }

    // ADR-033 R1: el borrador (blob histórico + pistas + ajustes por guild) se
    // recorta a los campos que la tool **declara** y se valida lo requerido. Lo
    // que no se pueda rellenar produce un error correctivo con la lista de lo que
    // acepta la tool, en vez de mandarle campos que no pidió.
    //
    // Nota histórica: el 2026-10-08 se QUITÓ una compuerta de `required_args`
    // porque comparaba por prefijos rígidos y rompía a clientes reales
    // (Hermes/Qwen). Esto no es aquello: corre **después** de todo el rellenado y
    // contra el `inputSchema` de la tool, no contra una lista de prefijos.
    if let Some(schema) = tool_schema.as_ref() {
        match finalize_guild_args(schema, &tool_args, arguments) {
            Ok(guild_args::FinalArgs::Declared(v))
            | Ok(guild_args::FinalArgs::Unchecked(v)) => tool_args = v,
            Err(msg) => {
                penalize_lesson_fn(intent, server.silva.clone());
                return Err(error_result(&format!("{}{msg}", error_prefixes::MISSING_ARGS)));
            }
        }
    }

    // A-06: compuerta completa sobre la tool RESUELTA (rol, ACL de
    // guild, reader solo lectura, permisos por agente sobre la tool
    // real) e identidad forzada en los args. Sin principal no hay
    // paso: «None = interno» era la costura del pentest.
    {
        use crate::transport::http::auth::principal::{
            force_identity_fields, guild_intent_allowed, load_acl,
        };
        let principal = crate::transport::http::auth::Principal::capture();
        let acl = load_acl().await;
        let effective = principal.effective_agent_id(agent_id.as_deref());
        if !principal.is_present()
            || guild_intent_allowed(&principal, &guild_name, &tool_name, &effective, &acl).is_err()
        {
            return Err(error_result(&format!(
                "ACCESS_DENIED: role '{}' may not call '{tool_name}' on guild '{guild_name}'",
                principal.role.as_deref().unwrap_or("guest")
            )));
        }
        if !principal.is_operator()
            && let Some(obj) = tool_args.as_object_mut()
        {
            force_identity_fields(obj, &effective);
        }
    }

    let call_params = CallToolRequestParams::new(tool_name.clone()).with_arguments(tool_args.as_object().cloned().unwrap_or_default());
    info!("🔀 tylluan_do: intent={} → guild='{}' → tool='{}'", crate::logging::redacted("do_prepare", intent), guild_name, tool_name);

    Ok(ResolvedToolCall { guild_name, tool_name, tool_args, routing_trace, call_params })
}

/// U64 (2026-12-04): eleccion de tool dentro del guild elegido, extraida tal
/// cual del flujo de `resolve_and_prepare_tool_call` (mismo comportamiento) a
/// una funcion pura para poder testearla sin servidor ni guilds en marcha.
///
/// El caso que la pinó: el ejemplo del README «show me the last 10 commits in
/// this repo» elegia `git_diff` en vez de `git_log` porque `keyword_score`
/// compara TOKENS EXACTOS — «show», «in» y «the» estan en la descripcion de
/// `git_diff` y «commits» (plural) no casa con «commit» (singular) de la de
/// `git_log`. Con una descripcion de la tool que traiga las palabras del caso
/// de uso (U64, `guilds/builders/plugins/git.py`) `git_log` gana.
pub(crate) fn pick_tool_by_keywords(tools: &[rmcp::model::Tool], intent: &str) -> String {
    use crate::router::matcher::{tokenize, keyword_score};
    // Las palabras de peticiones anteriores no deciden la tool: con ellas una
    // lectura corta podia acabar en una escritura.
    let intent = crate::transport::server::intent_enhancer::strip_ctx_prefix(intent);
    let tokens = tokenize(intent);
    let pedida = pick_file_tool(tools, intent);
    if let Some(nombre) = pedida {
        return nombre.to_string();
    }
    // Sin una peticion clara de escribir, `file_write` no compite: su
    // descripcion larga ganaba con las palabras de la propia ruta.
    let sin_escritura = !asks_to_write(intent);
    tools.iter()
        .filter(|t| !(sin_escritura && t.name == "file_write"))
        .max_by(|a, b| {
            let sa = keyword_score(&tokens, a.description.as_deref().unwrap_or_default(), a.name.as_ref());
            let sb = keyword_score(&tokens, b.description.as_deref().unwrap_or_default(), b.name.as_ref());
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|t| t.name.to_string())
        .unwrap_or_default()
}

const READ_VERBS: [&str; 8] = ["read", "cat", "show", "view", "open", "leer", "lee", "muestra"];
/// Palabras enteras: por prefijo, «address» o «created» pedian escribir.
const WRITE_VERBS: [&str; 24] = [
    "write", "save", "create", "overwrite", "append", "replace", "update", "add", "put",
    "insert", "store", "escribe", "escribir", "guarda", "guardar", "crea", "crear",
    "sobrescribe", "sobrescribir", "reemplaza", "reemplazar", "actualiza", "actualizar",
    "file_write",
];

/// Palabras de la peticion antes del primer `:` (lo de despues suele ser el
/// contenido), sin rutas ni nombres de fichero.
fn request_words(intent: &str) -> impl Iterator<Item = String> + '_ {
    let cabeza = intent.split(": ").next().unwrap_or(intent);
    cabeza
        .split_whitespace()
        .filter(|w| !w.contains(['/', '\\']) && !looks_like_file(w))
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_').to_lowercase())
}

fn looks_like_file(word: &str) -> bool {
    std::path::Path::new(word.trim_matches(['"', '\'', ':', ',', '.', '?']))
        .extension()
        .is_some()
}

/// Solo una orden directa escribe: el verbo abre la peticion. Una pregunta o
/// una lectura que mencione «write» o «save» no vale.
fn asks_to_write(intent: &str) -> bool {
    request_words(intent)
        .find(|w| !["please", "por", "favor"].contains(&w.as_str()))
        .is_some_and(|w| WRITE_VERBS.contains(&w.as_str()))
}

/// Casos en los que la puntuacion por palabras no debe decidir: la peticion
/// empieza por el nombre de una tool, o pide leer o guardar un fichero.
fn pick_file_tool<'a>(tools: &'a [rmcp::model::Tool], intent: &str) -> Option<&'a str> {
    let find = |nombre: &str| tools.iter().find(|t| t.name == nombre).map(|t| t.name.as_ref());
    let primera = request_words(intent).next()?;
    if primera.contains('_')
        && let Some(t) = find(&primera)
    {
        return Some(t);
    }
    let nombra_fichero = intent.split_whitespace().any(looks_like_file);
    // «write file» con la ruta en `args` tambien es escribir.
    if ["write", "save", "escribir", "escribe", "guarda", "guardar"].contains(&primera.as_str())
        && (nombra_fichero
            || request_words(intent).any(|w| ["file", "fichero", "archivo"].contains(&w.as_str())))
    {
        return find("file_write");
    }
    if !nombra_fichero {
        return None;
    }
    if READ_VERBS.contains(&primera.as_str()) {
        return find("file_read");
    }
    None
}

/// La unica frase que basta para escribir un fichero. El destino va en una
/// posicion fija y nunca se busca en otra parte; cualquier otra redaccion
/// necesita `path` y `content` explicitos.
const WRITE_ORDER: &str = r#"(?is)^\s*(?:write|save|create|escribe|escribir|guarda|guardar|crea|crear)\s+(?:(?:the|a|el|un)\s+)?(?:file|fichero|archivo)\s+(?:"([^"]+)"|'([^']+)'|(\S+))\s+(?:with\s+(?:the\s+)?(?:text|content)|con\s+(?:el\s+)?(?:texto|contenido))\s*:[ \t]?(?:\r?\n)?(.+)$"#;

/// `(destino, contenido)` de una orden de escritura en la forma fija.
fn write_order(intent: &str) -> Option<(String, String)> {
    static ORDER: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let re = ORDER.get_or_init(|| regex::Regex::new(WRITE_ORDER).ok()).as_ref()?;
    let c = re.captures(intent)?;
    let destino = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3))?.as_str();
    Some((destino.to_string(), c.get(4)?.as_str().to_string()))
}

/// D199 (ADR-033 R1, medido en D198): campos del borrador que salen de la pista
/// de ruta del intent.
///
/// El router ya extraía la ruta; solo la publicaba con 6 nombres. Las tools de
/// imagen, audio, SQLite, semilla y repo la piden con otros cinco
/// (`image_path`, `audio_path`, `db_path`, `seed_path`, `root_path`): 12 de las
/// 27 tools medidas en D198 quedaban inalcanzables por lenguaje natural.
///
/// `safe_path` es la ruta solo si es un directorio (si no, `.`), que es el
/// contrato que ya tenían `directory`/`cwd`: nunca apuntar a un fichero donde se
/// espera un directorio de proyecto.
///
/// Pura a propósito: los tests fijan el mapa de nombres sin servidor ni guilds.
fn path_derived_fields(
    path_hint: &str,
    safe_path: &str,
    project_hint: &str,
) -> Vec<(String, String)> {
    let mut campos = Vec::with_capacity(12);
    let mut push = |clave: &str, valor: &str| campos.push((clave.to_string(), valor.to_string()));
    // Directorio de trabajo/proyecto: solo si el hint es un directorio de verdad.
    push("directory", safe_path);
    push("cwd", safe_path);
    // La ruta tal cual la dijo el intent.
    for clave in ["path", "file_path", "repo_path", "root_path"] {
        push(clave, path_hint);
    }
    // D199: los nombres de las tools de imagen/audio/SQLite/semilla.
    for clave in ["image_path", "audio_path", "db_path", "seed_path"] {
        push(clave, path_hint);
    }
    push("project", project_hint);
    campos
}

/// Stage 2: execute the guild tool call with a progress ticker and safety timeout.
pub(super) async fn execute_guild_call_with_progress(
    server: &TylluanServer,
    guild_name: &str,
    tool_name: &str,
    call_params: CallToolRequestParams,
    intent: &str,
    agent_id: &Option<String>,
) -> (CallToolResult, u64) {
    let progress_notifier = server.notifier.clone();
    let progress_guild = guild_name.to_string();
    let progress_intent = intent.chars().take(60).collect::<String>();

    let heartbeat_ms = if let Ok(c_lock) = crate::config::TylluanConfig::load_cached() {
        let c = c_lock.read().await;
        c.timeouts.mcp_client_heartbeat_ms
    } else { 8_000 };
    let heartbeat_secs = (heartbeat_ms / 1000).max(1);

    let progress_handle = tokio::spawn(async move {
        let effective_timeout = crate::transport::server::handler_do::guild_effective_timeout(
            &progress_guild, false
        );
        let timeout_secs = effective_timeout / 1000;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(heartbeat_secs));
        let _ = interval.tick().await;
        let mut elapsed = 0u64;
        loop {
            interval.tick().await;
            elapsed += heartbeat_secs;
            let remaining = timeout_secs.saturating_sub(elapsed);
            let msg = if remaining > 30 {
                format!("Running... (timeout {timeout_secs}s, ~{remaining}s remaining)")
            } else if remaining > 0 {
                format!("⏳ Last {remaining}s...")
            } else {
                format!("⚠️ Exceeded estimated timeout of {timeout_secs}s — waiting for response on local hardware")
            };
            if let Some(ref tx) = progress_notifier {
                let _ = tx.send(serde_json::json!({
                    "type": "guild_progress",
                    "guild": progress_guild,
                    "intent": progress_intent,
                    "elapsed_secs": elapsed,
                    "timeout_secs": timeout_secs,
                    "message": msg,
                    "ts": chrono::Utc::now().timestamp_millis()
                }));
            }
        }
    });

    server.notify("tool_call", serde_json::json!({
        "status": "started", "tool": tool_name,
        "agent_id": agent_id.as_deref().unwrap_or("anonymous"),
        "intent": intent, "ts": chrono::Utc::now().timestamp_millis()
    }));

    let t0 = std::time::Instant::now();
    let effective_timeout = crate::transport::server::handler_do::guild_effective_timeout(
        guild_name, server.low_memory_mode
    );
    let original_timeout = {
        let mut reg = server.registry.write().await;
        let orig = reg.guilds.get(guild_name).and_then(|g| g.tool_timeout);
        if let Some(guild) = reg.guilds.get_mut(guild_name) {
            guild.touch();
            guild.tool_timeout = Some(std::time::Duration::from_millis(effective_timeout));
        }
        orig
    };

    let call_timeout_ms = effective_timeout + 10_000;
    let result = match tokio::time::timeout(
        std::time::Duration::from_millis(call_timeout_ms),
        async {
            let reg = server.registry.read().await;
            if let Some(guild) = reg.guilds.get(guild_name) {
                guild.call_tool_readonly(call_params).await
            } else {
                error_result(&format!("Guild '{guild_name}' not found — use tylluan_do with a valid intent."))
            }
        }
    ).await {
        Ok(res) => res,
        Err(_) => {
            warn!("⌛ tylluan_do: guild call to '{}' timed out after {}ms", guild_name, call_timeout_ms);
            error_result(&format!(
                "ERROR: guild '{guild_name}' timed out after {call_timeout_ms}ms. \
                 The process may be saturated or has failed. \
                 Try splitting the task or restarting the guild."
            ))
        }
    };

    {
        let mut reg = server.registry.write().await;
        if let Some(guild) = reg.guilds.get_mut(guild_name) {
            guild.tool_timeout = original_timeout;
        }
    }
    progress_handle.abort();
    let latency_ms = t0.elapsed().as_millis() as u64;

    if latency_ms > 3000 {
        server.notify("guild_progress", serde_json::json!({
            "type": "guild_progress",
            "guild": guild_name,
            "status": "done",
            "latency_ms": latency_ms,
            "ts": chrono::Utc::now().timestamp_millis()
        }));
    }

    (result, latency_ms)
}

#[cfg(test)]
mod d198_explicit_args_tests {
    use super::*;
    use serde_json::json;

    /// El mapa COMPLETO que el handler pasa a Stage 1 en una llamada en lenguaje
    /// natural (`mod.rs:174-186` lee estos campos y `mod.rs:576` pasa el mapa).
    fn mapa_completo() -> Option<serde_json::Map<String, serde_json::Value>> {
        Some(
            json!({
                "intent": "lista los ficheros de /tmp/x",
                "guild": "filesystem",
                "agent_id": "deep",
                "remember": true,
                "plan": false
            })
            .as_object()
            .cloned()
            .unwrap(),
        )
    }

    /// El borrador que fabrica `prepare` (blob de alias + pistas).
    fn borrador(intent: &str) -> serde_json::Value {
        json!({
            "command": intent, "intent": intent, "task": intent,
            "query": intent, "text": intent, "content": intent,
            "prompt": intent, "message": intent, "input": intent,
            "server_url": "", "url": "",
            "timeout_secs": 30, "language": "", "depth": 2, "max_results": 50,
        })
    }

    fn esquema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"]
        })
    }

    /// **D198 — el hallazgo del TL**: con el mapa completo de `tylluan_do` (que es
    /// lo que llega de verdad), la llamada en lenguaje natural **no** puede
    /// fallar por `intent`/`guild` como campos desconocidos.
    /// Mutación: hacer que `finalize_guild_args` pase `arguments.as_ref()` (el
    /// mapa entero) pone este test en FAILED.
    #[test]
    fn d198_el_mapa_completo_de_tylluan_do_no_rompe_la_llamada() {
        let args = mapa_completo();
        match finalize_guild_args(&esquema(), &borrador("lista /tmp/x"), &args) {
            Ok(guild_args::FinalArgs::Declared(v)) => {
                assert_eq!(v, json!({"query": "lista /tmp/x"}));
            }
            Ok(guild_args::FinalArgs::Unchecked(_)) => panic!("el esquema declara query"),
            Err(e) => panic!("el mapa completo de tylluan_do no debe ser 'explicit': {e}"),
        }
    }

    /// La prueba del bug, explícita: si se pasa el mapa completo **como si fueran**
    /// argumentos de la tool, el error nombra `intent` y `guild`. Se deja como
    /// test para que quede escrito por qué el helper existe.
    #[test]
    fn d198_pasar_el_mapa_completo_como_explicit_si_seria_un_error() {
        let args = mapa_completo();
        let e = match guild_args::finalize(&esquema(), &borrador("lista"), args.as_ref()) {
            Err(e) => e,
            Ok(_) => panic!("con el mapa completo como explicit tenía que fallar"),
        };
        assert!(e.contains("unknown field(s)"), "{e}");
        assert!(e.contains("intent") && e.contains("guild"), "{e}");
    }

    /// Los argumentos de la tool siguen validándose cuando vienen en `args`.
    #[test]
    fn d198_args_explicitos_siguen_validando() {
        let ok = Some(
            json!({"intent": "lista /tmp/x", "args": {"query": "/tmp/x"}})
                .as_object()
                .cloned()
                .unwrap(),
        );
        let declarados = match finalize_guild_args(&esquema(), &borrador("x"), &ok) {
            Ok(guild_args::FinalArgs::Declared(v)) => v,
            Ok(_) => panic!("esperaba argumentos declarados, no 'unchecked'"),
            Err(e) => panic!("error inesperado: {e}"),
        };
        assert_eq!(declarados, json!({"query": "/tmp/x"}));

        let malo = Some(
            json!({"intent": "lista", "args": {"pattern": "*"}})
                .as_object()
                .cloned()
                .unwrap(),
        );
        let e = match finalize_guild_args(&esquema(), &borrador("x"), &malo) {
            Err(e) => e,
            Ok(_) => panic!("un args con campo no declarado debe fallar"),
        };
        assert!(e.contains("unknown field(s): pattern"), "{e}");
    }

    /// Sin `args` y con el mapa completo: camino por intent, sin error.
    #[test]
    fn d198_sin_args_el_intent_manda() {
        let args = mapa_completo();
        match finalize_guild_args(&esquema(), &borrador("busca el informe"), &args) {
            Ok(guild_args::FinalArgs::Declared(v)) => {
                assert_eq!(v, json!({"query": "busca el informe"}));
            }
            _ => panic!("esperaba argumentos declarados"),
        }
    }
}

#[cfg(test)]
mod d199_path_hints_tests {
    use super::*;

    /// D199: la pista de ruta publica también los nombres de las tools de
    /// imagen/audio/DB/semilla/repo. Mutación: quitar el bucle de
    /// `image_path`/`audio_path`/`db_path`/`seed_path` deja este test en rojo y
    /// esas 12 tools vuelven a ser inalcanzables por lenguaje natural.
    #[test]
    fn d199_la_pista_de_ruta_cubre_los_cinco_nombres_nuevos() {
        let campos: std::collections::HashMap<String, String> =
            path_derived_fields("/tmp/foto.png", ".", "tmp-foto-png")
                .into_iter()
                .collect();
        for clave in ["image_path", "audio_path", "db_path", "seed_path", "root_path"] {
            assert_eq!(
                campos.get(clave).map(String::as_str),
                Some("/tmp/foto.png"),
                "{clave} debe llevar la ruta del intent"
            );
        }
        // Los que ya existían siguen igual.
        for clave in ["path", "file_path", "repo_path"] {
            assert_eq!(campos.get(clave).map(String::as_str), Some("/tmp/foto.png"));
        }
        assert_eq!(campos.get("project").map(String::as_str), Some("tmp-foto-png"));
    }

    /// `directory`/`cwd` solo llevan la ruta si es un directorio: apuntar a un
    /// fichero donde se espera un proyecto es peor que no rellenarlo.
    #[test]
    fn d199_directory_y_cwd_respetan_el_contrato_de_directorio() {
        let fichero: std::collections::HashMap<String, String> =
            path_derived_fields("/tmp/foto.png", ".", "x").into_iter().collect();
        assert_eq!(fichero.get("directory").map(String::as_str), Some("."));
        assert_eq!(fichero.get("cwd").map(String::as_str), Some("."));

        let directorio: std::collections::HashMap<String, String> =
            path_derived_fields("/tmp/proyecto", "/tmp/proyecto", "x")
                .into_iter()
                .collect();
        assert_eq!(directorio.get("directory").map(String::as_str), Some("/tmp/proyecto"));
        assert_eq!(directorio.get("cwd").map(String::as_str), Some("/tmp/proyecto"));
    }
}

#[cfg(test)]
mod d4975_esquema_de_la_tool_que_se_llama {
    use super::pick_tool_schema;
    use rmcp::model::Tool;
    use serde_json::json;

    /// Las dos tools REALES del gremio `coloquio` (nombres y `required` copiados
    /// de `guilds/core/coloquio.py`): `post_to_coloquio` exige agent_id,
    /// channel_id y message; `post_to_channel` no exige nada.
    fn tools_del_coloquio() -> Vec<Tool> {
        vec![
            Tool::new(
                "post_to_coloquio",
                "Post a message (strict)",
                json!({
                    "type": "object",
                    "properties": {
                        "channel_id": {"type": "string"},
                        "message": {"type": "string"},
                        "agent_id": {"type": "string"}
                    },
                    "required": ["channel_id", "message", "agent_id"]
                }).as_object().cloned().unwrap(),
            ),
            Tool::new(
                "post_to_channel",
                "Post a message to a Coloquio channel",
                json!({"type": "object", "properties": {}}).as_object().cloned().unwrap(),
            ),
        ]
    }

    /// MUTACION: si el esquema se toma de la tool que eligió el router
    /// (`post_to_coloquio`, la primera) en vez de la que se va a llamar, el
    /// `required` vuelve a exigir `agent_id` y este test se pone rojo.
    #[test]
    fn el_esquema_es_el_de_la_tool_que_se_va_a_llamar() {
        let tools = tools_del_coloquio();
        let s = pick_tool_schema(&tools, "post_to_channel").expect("tiene que encontrar la tool");
        assert_eq!(
            s.get("required"), None,
            "post_to_channel no exige campos, y el agente no puede inventarse agent_id: {s}"
        );

        let estricta = pick_tool_schema(&tools, "post_to_coloquio").expect("tiene que encontrarla");
        assert_eq!(
            estricta["required"],
            json!(["channel_id", "message", "agent_id"]),
            "control: la tool estricta sí exige los tres"
        );
    }

    #[test]
    fn una_tool_que_no_existe_no_da_esquema() {
        assert!(pick_tool_schema(&tools_del_coloquio(), "no_existe").is_none());
        assert!(pick_tool_schema(&[], "post_to_channel").is_none());
    }
}
#[cfg(test)]
mod u64_git_log_tests {
    //! U64 (2026-12-04): segunda capa del fallo del ejemplo del README.
    //!
    //! Aunque el guild elegido fuera git, `pick_tool_by_keywords` (antes inline
    //! en `resolve_and_prepare_tool_call`) elegía `git_diff`, no `git_log`:
    //! `keyword_score` compara tokens EXACTOS y «show», «in», «the» están en la
    //! descripción de `git_diff` («Show changes in the working tree or index.»),
    //! mientras «commits» (plural) no casa con «commit» (singular) en la
    //! descripción corta de `git_log` («Show the commit history.»).
    //!
    //! El test lee las tools REALES del guild (`guilds/builders/plugins/git.py`,
    //! las mismas docstrings que FastMCP expone en runtime) y comprueba que la
    //! petición del README elige `git_log`.

    use super::pick_tool_by_keywords;
    use rmcp::model::Tool;
    use serde_json::json;

    /// Parsea `guilds/builders/plugins/git.py` y devuelve las tools declaradas
    /// con `@mcp.tool()` en orden de aparición (el mismo orden que verá el
    /// router en runtime). Los docstrings de las tools de este guild son de
    /// una línea: si alguien introduce uno multilínea, el test falla con un
    /// error claro en vez de medir con una descripción vacía.
    fn tools_reales_del_guild_git() -> Vec<Tool> {
        let raiz = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let ruta = raiz.join("guilds").join("builders").join("plugins").join("git.py");
        let contenido = std::fs::read_to_string(&ruta)
            .unwrap_or_else(|e| panic!("no se pudo leer {}: {e}", ruta.display()));
        let mut tools = Vec::new();
        let mut pendiente: Option<String> = None;
        for linea in contenido.lines() {
            let t = linea.trim();
            if t == "@mcp.tool()" {
                pendiente = Some(String::new());
                continue;
            }
            let Some(nombre) = pendiente.as_mut() else { continue };
            if nombre.is_empty() {
                if let Some(rest) = t.strip_prefix("async def ") {
                    let def = rest.split('(').next().unwrap_or("").trim();
                    assert!(!def.is_empty(), "tool sin nombre en {}", ruta.display());
                    *nombre = def.to_string();
                }
                continue;
            }
            if let Some(doc) = t.strip_prefix("\"\"\"") {
                let una_linea = doc.strip_suffix("\"\"\"")
                    .unwrap_or_else(|| panic!("docstring multilínea en `{nombre}` de {}: este parser solo soporta docstrings de una línea (como todas las de git.py hoy)", ruta.display()));
                tools.push(Tool::new(
                    nombre.clone(),
                    una_linea.trim().to_string(),
                    json!({}).as_object().cloned().unwrap(),
                ));
                pendiente = None;
            }
        }
        assert!(
            tools.iter().any(|t| t.name == "git_log"),
            "el parser no encontró git_log en {}: el guild cambió de forma", ruta.display()
        );
        tools
    }

    /// La petición del README elige la herramienta de log de git.
    /// Mutación: restaurar la descripción corta «Show the commit history.» en
    /// `guilds/builders/plugins/git.py` pone este test en rojo (elegiría
    /// `git_diff`).
    #[test]
    fn u64_readme_intent_elige_git_log() {
        let tools = tools_reales_del_guild_git();
        let elegida = pick_tool_by_keywords(&tools, "show me the last 10 commits in this repo");
        assert_eq!(elegida, "git_log",
            "«show me the last 10 commits» debe elegir la tool de log de git, no '{elegida}'");
    }

    /// Control: un diff pedido explícitamente sigue eligiendo git_diff.
    #[test]
    fn u64_control_diff_sigue_eligiendo_git_diff() {
        let tools = tools_reales_del_guild_git();
        let elegida = pick_tool_by_keywords(&tools, "show the uncommitted changes of the working tree");
        assert_eq!(elegida, "git_diff", "el caso diff no debe romperse: '{elegida}'");
    }

    /// El intent del README no debe resolver a una tool de status.
    #[test]
    fn u64_readme_intent_no_elige_status_ni_diff() {
        let tools = tools_reales_del_guild_git();
        let elegida = pick_tool_by_keywords(&tools, "show me the last 10 commits in this repo");
        assert_ne!(elegida, "git_status");
        assert_ne!(elegida, "git_diff");
        assert_ne!(elegida, "git_status_quick");
    }
}

#[cfg(test)]
mod lectura_no_escribe_tests {
    //! Una peticion de lectura no puede acabar en `file_write`. La puntuacion
    //! por palabras contaba las de la propia ruta y la descripcion larga de
    //! `file_write` ganaba.
    use super::{pick_tool_by_keywords, write_order};
    use rmcp::model::Tool;

    #[test]
    fn preguntar_por_una_escritura_no_escribe() {
        for intent in ["what did we write to the file C:/x/notes.txt",
                       "read what I write to disk: C:/x/notes.txt",
                       "read the file content and save nothing C:/x/notes.txt",
                       "cat write_cache.py and save",
                       "show me the file we write to: C:/x/a.log",
                       "explain how to write files using C:/x/a.py",
                       "does this file write to disk? C:/x/a.py"] {
            assert_ne!(pick_tool_by_keywords(&tools(), intent), "file_write", "{intent}");
        }
    }

    #[test]
    fn el_contexto_de_peticiones_anteriores_no_elige_la_tool() {
        let lee = "[ctx: write save notes content file] read C:/x/notas.txt";
        assert_eq!(pick_tool_by_keywords(&tools(), lee), "file_read");
        let escribe = "[ctx: CANARIO lines bytes fuera] write file";
        assert_eq!(pick_tool_by_keywords(&tools(), escribe), "file_write");
    }

    #[test]
    fn pedir_escribir_sin_ruta_en_la_frase_elige_file_write() {
        for intent in ["write file", "save the file", "escribe el fichero"] {
            assert_eq!(pick_tool_by_keywords(&tools(), intent), "file_write", "{intent}");
        }
    }

    #[test]
    fn solo_la_forma_fija_da_destino_y_contenido() {
        let v = "C:/Users/x/notes.md";
        assert_eq!(
            write_order("write file notas.txt with text: hola mundo"),
            Some(("notas.txt".into(), "hola mundo".into()))
        );
        assert_eq!(
            write_order(&format!("write file .gitignore with text: see {v}")),
            Some((".gitignore".into(), format!("see {v}")))
        );
        assert_eq!(
            write_order("guarda el fichero \"mis notas.txt\" con el texto:\na\nb"),
            Some(("mis notas.txt".into(), "a\nb".into()))
        );
        for intent in [
            format!("write .gitignore with text see {v} and overwrite"),
            format!("write file Makefile with text see {v} and overwrite"),
            format!("save README:remember to fix {v}"),
            format!("save a note saying {v} is outdated"),
            format!("save these notes in todo.txt: remember to fix {v}"),
            format!("write file a.log with text see {v} and overwrite"),
            format!("write file {v}"),
        ] {
            assert_eq!(write_order(&intent), None, "{intent}");
        }
    }

    /// Las tools reales del guild, en el orden en que se registran.
    fn tools() -> Vec<Tool> {
        let ruta = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../guilds/builders/plugins/filesystem.py");
        let src = std::fs::read_to_string(&ruta).expect("filesystem.py");
        let mut out = Vec::new();
        for bloque in src.split("@mcp.tool(").skip(1) {
            let def = bloque.split("async def ").nth(1).expect("def");
            let nombre = def.split('(').next().unwrap_or_default().trim().to_string();
            let doc = def.split("\"\"\"").nth(1).unwrap_or_default().to_string();
            out.push(Tool::new(nombre, doc, serde_json::Map::new()));
        }
        assert!(out.iter().any(|t| t.name == "file_read"));
        assert!(out.iter().any(|t| t.name == "file_write"));
        out
    }

    const RUTA: &str = "C:/Users/x/AppData/Local/Temp/claude/tylluan/tylluan.toml.d/fuera.txt";

    #[test]
    fn pedir_leer_elige_file_read() {
        for verbo in ["file_read", "read file", "read", "cat", "show the contents of",
                      "leer el contenido del fichero", "view lines 1 to 5 of"] {
            let intent = format!("{verbo} {RUTA}");
            assert_eq!(pick_tool_by_keywords(&tools(), &intent), "file_read", "{intent}");
        }
    }

    #[test]
    fn sin_verbo_de_escritura_nunca_se_elige_file_write() {
        for intent in [RUTA.to_string(), format!("open {RUTA}"), "file_read".to_string(),
                       format!("que hay en {RUTA}")] {
            assert_ne!(pick_tool_by_keywords(&tools(), &intent), "file_write", "{intent}");
        }
    }

    /// El nombre del fichero no cuenta como verbo.
    #[test]
    fn un_nombre_de_fichero_no_pide_escribir() {
        for intent in ["read updates.txt", "cat save.txt", "show address.txt",
                       "view created.log", "read C:/x/write.md"] {
            assert_eq!(pick_tool_by_keywords(&tools(), intent), "file_read", "{intent}");
        }
    }

    #[test]
    fn pedir_escribir_sigue_eligiendo_file_write() {
        for intent in ["write file notas.txt with text: hola",
                       "save this content to the file notas.txt",
                       "escribir en el fichero notas.txt: read me", "file_write notas.txt"] {
            assert_eq!(pick_tool_by_keywords(&tools(), intent), "file_write", "{intent}");
        }
    }
}
