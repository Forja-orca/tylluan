//! # Guild Catalog
//!
//! Auto-discovered from `guilds/` directory structure.
//! Scans for `.py` files with FastMCP servers at startup.
//! Zero-config for new guilds — just put a `.py` file in the right directory.

use serde::{Deserialize, Serialize};
use crate::config::GuildWeight;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Describes a guild that the kernel can load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuildDescriptor {
    /// Unique guild name (e.g., "bash", "git", "docker")
    pub name: String,
    /// Human-readable description for semantic matching
    pub description: String,
    /// Python module path (e.g., "guilds.builders.plugins.bash")
    pub module_path: String,
    /// Guild category
    pub category: GuildCategory,
    /// Explicit trigger phrases for high-confidence routing
    pub trigger_phrases: Vec<String>,
    /// Pre-computed embedding vector (set at runtime when semantic feature is enabled)
    #[serde(skip)]
    pub embedding: Option<Vec<f32>>,
    /// Words that penalize routing to this guild (anti-keywords).
    /// If any query token matches, the keyword score is reduced by 0.3.
    /// Replaces BUG-02 hardcoded penalty in matcher.rs.
    #[serde(default)]
    pub negative_keywords: Vec<String>,
    /// Guild weight for timeout assignment (Light=15s, Medium=60s, Heavy=180s)
    #[serde(default)]
    pub weight: GuildWeight,
    /// Arguments required by this guild's primary tools.
    /// Before calling the guild, tylluan_do checks that these keys have
    /// non-empty values in tool_args. If missing, returns a clear error.
    /// Agents should provide these explicitly for reliable routing.
    #[serde(default)]
    pub required_args: Vec<String>,
    /// Capability declarations parsed from the Python guild file.
    /// Each guild may declare CAPABILITIES = {...} at module level.
    /// Values: process_execution (bool), filesystem_scope (vec), network_hosts (vec).
    /// Null if the guild doesn't declare capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
    /// M40-P1: Recommended permissions required by this guild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// M40-P1: Estimated execution cost (e.g., "local_zero_cost", "heavy_gpu").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost: Option<String>,
    /// M40-P1: Side effects triggered by this guild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub side_effects: Vec<String>,
    /// M40-P1: Example intent invocations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
    /// M40-P1: Preconditions required before execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preconditions: Vec<String>,
    /// M40-P1: Method to verify execution success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    /// M40-P1: Rollback strategy if execution fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<String>,
    /// M40 Discoverability: Individual FastMCP tool functions exposed by this guild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum GuildCategory {
    Core,
    Builder,
    Scholar,
    Watcher,
}

impl std::fmt::Display for GuildCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuildCategory::Core => write!(f, "core"),
            GuildCategory::Builder => write!(f, "builder"),
            GuildCategory::Scholar => write!(f, "scholar"),
            GuildCategory::Watcher => write!(f, "watcher"),
        }
    }
}

/// Guild implementations that exist on disk but are intentionally not routable.
/// Keep the source file for historical/spike purposes without advertising it to
/// the semantic matcher or runtime registry.
///
/// D-159 (TL, F1): sin entradas. `vision_moondream` era la unica y se borro
/// junto a `download_gemma4` porque no estaban en el catalogo usable y bajaban
/// pesos de HuggingFace. El mecanismo se queda: es la puerta para el proximo
/// spike que no deba anunciarse.
const EXCLUDED_GUILDS: &[&str] = &[];

/// Overrides for guilds that need explicit weight or required_args
/// not inferrable from the Python file alone.
fn guild_overrides() -> HashMap<&'static str, (GuildWeight, Vec<&'static str>)> {
    let mut m = HashMap::new();
    m.insert("bash", (GuildWeight::Heavy, vec!["command"]));
    m.insert("filesystem", (GuildWeight::Medium, vec![]));
    m.insert("memory", (GuildWeight::Light, vec!["content"]));
    m.insert("vision", (GuildWeight::Medium, vec!["path"]));
    m.insert("knowledge", (GuildWeight::Medium, vec!["command"]));
    m.insert("code_analysis", (GuildWeight::Heavy, vec!["command"]));
    m.insert("deep_analysis", (GuildWeight::Heavy, vec!["query"]));
    m.insert("deep_web_research", (GuildWeight::Heavy, vec!["query"]));
    m.insert("ingest", (GuildWeight::Medium, vec!["path"]));
    m.insert("git", (GuildWeight::Heavy, vec!["command"]));
    m.insert("docker", (GuildWeight::Heavy, vec!["command"]));
    m.insert("coloquio", (GuildWeight::Medium, vec!["channel_id"]));
    m.insert("websearch", (GuildWeight::Heavy, vec!["query"]));
    m.insert("repo_import", (GuildWeight::Medium, vec!["url"]));
    m.insert("search", (GuildWeight::Heavy, vec!["query"]));
    m.insert("browser", (GuildWeight::Heavy, vec!["url"]));
    m.insert("code", (GuildWeight::Heavy, vec!["path"]));
    m.insert("code_graph", (GuildWeight::Heavy, vec!["path"]));
    m.insert("database", (GuildWeight::Heavy, vec!["url"]));
    m.insert("comfy_ui", (GuildWeight::Heavy, vec!["prompt"]));
    m.insert("n8n_bridge", (GuildWeight::Medium, vec![]));
    m.insert("scrapling", (GuildWeight::Heavy, vec!["url"]));
    m.insert("pdf", (GuildWeight::Medium, vec!["path"]));
    m.insert("code_reviewer", (GuildWeight::Medium, vec!["command"]));
    m.insert("formatter", (GuildWeight::Medium, vec!["path"]));
    m.insert("data_tools", (GuildWeight::Medium, vec!["path"]));
    m.insert("ast_surgeon", (GuildWeight::Light, vec!["command"]));
    m.insert("audio_tools", (GuildWeight::Medium, vec!["path"]));
    m.insert("ffmpeg_tools", (GuildWeight::Medium, vec!["path"]));
    m.insert("screenshot_tools", (GuildWeight::Light, vec!["path"]));
    m.insert("clipboard_tools", (GuildWeight::Light, vec!["path"]));
    m.insert("local_llm_proxy", (GuildWeight::Medium, vec!["command"]));
    m.insert("llama_backend", (GuildWeight::Heavy, vec!["prompt"]));
    m.insert("seed_tools", (GuildWeight::Light, vec![]));
    m.insert("biome_warden", (GuildWeight::Medium, vec!["query"]));
    m.insert("coordinator", (GuildWeight::Heavy, vec!["intent"]));
    m.insert("audit", (GuildWeight::Heavy, vec!["path"]));
    m.insert("cron_scheduler", (GuildWeight::Light, vec!["command"]));
    m.insert("sequential_thinking", (GuildWeight::Medium, vec!["prompt"]));
    m.insert("coloquio_digest", (GuildWeight::Medium, vec!["channel_id"]));
    // Fixed 2026-10-08: whats_new(agent_id, query, intent, command, limit) in
    // coloquio.py has no channel_id param at all -- it operates across every
    // channel for the caller's own unread cursor. The previous entry here
    // demanded an argument the tool doesn't accept, found while auditing this
    // table for the handler_do required_args gate removal.
    m.insert("whats_new", (GuildWeight::Light, vec![]));
    m.insert("council", (GuildWeight::Medium, vec!["query"]));
    m.insert("mcp_bridge", (GuildWeight::Light, vec![]));
    m.insert("monitor", (GuildWeight::Light, vec![]));
    m.insert("system_metrics", (GuildWeight::Light, vec![]));
    m
}

fn dir_to_category(dir_name: &str) -> GuildCategory {
    match dir_name {
        "builders" => GuildCategory::Builder,
        "scholars" => GuildCategory::Scholar,
        "wardens" => GuildCategory::Core,
        "watchers" => GuildCategory::Watcher,
        _ => GuildCategory::Core,
    }
}

/// Map file stem to guild name for files where FastMCP name differs from filename.
fn name_override(stem: &str) -> Option<&'static str> {
    let name = match stem {
        "scrapling_web" => "scrapling",
        _ => return None,
    };
    Some(name)
}

fn description_override(name: &str) -> Option<&'static str> {
    Some(match name {
        "bash" => "Command execution with the user's privileges: read-only inspection commands by default; interpreters, build tools and git only with explicit operator opt-in (TYLLUAN_BASH_ALLOW_INTERPRETERS=1), which makes it a full shell",
        "filesystem" => "List files, find files, listar archivos, read and write files, find and list directories, search files, show directory contents",
        "memory" => "Store and retrieve knowledge from long-term memory",
        // U64: «repo» entra en la desc porque el ejemplo del README
        // («...the last 10 commits in this repo») solo comparte con git los
        // tokens «commits» y «repo»; sin «repo» empata con filesystem
        // (que captura «show») y el orden alfabetico del catalogo gana.
        "git" => "Git source control: status, diff, log, commits, checkout, branches, repo history",
        "docker" => "Docker container management and database services",
        "system_metrics" => "System health metrics: CPU, memory, disk usage",
        "monitor" => "Real-time system monitoring: CPU, memory, disk, network, top processes",
        "sandbox" => "Isolated execution sandbox for untrusted or experimental code",
        "code_analysis" => "Static analysis and code quality checks",
        "deep_analysis" => "Deep code analysis and architectural understanding",
        "deep_web_research" => "Multi-source web research and content gathering",
        "knowledge" => "Knowledge graph triple extraction and entity recognition",
        "ingest" => "Ingest documents and code into memory",
        "vision" => "Image analysis and OCR using vision models",
        "browser" => "Web browser automation with CDP protocol",
        "code" => "Code modification and generation across languages",
        "database" => "Database query and schema management",
        "search" => "Semantic and keyword search across indexed content",
        "pdf" => "PDF document reading and text extraction",
        "websearch" => "Web search engine queries and result fetching",
        "repo_import" => "Repository import missions: create (quarantined, inert phase 1), list and inspect",
        "code_reviewer" => "Code review and quality checks",
        "coloquio" => "Coloquio multi-agent conversation channels",
        "mcp_bridge" => "External MCP server integration bridge",
        "code_graph" => "Code dependency graph and structure analysis",
        "comfy_ui" => "Image generation via ComfyUI workflow",
        "n8n_bridge" => "n8n workflow automation trigger and management",
        "scrapling" => "Web scraping and content extraction from URLs",
        "data_tools" => "JSON, YAML, CSV data manipulation tools",
        "formatter" => "Code formatter: Ruff, Prettier, Rustfmt",
        "sequential_thinking" => "Step-by-step reasoning and analysis",
        "coloquio_digest" => "Coloquio channel digest and summary",
        "whats_new" => "Unread messages and updates from channels",
        "night_reasoner" => "Nightly reasoning + Gemma-4-E2B coordinator: route_intent, reason_about, analyze_feedback",
        "llama_backend" => "Local LLM inference via llama.cpp subprocess with GGUF models",
        "seed_tools" => "Tier 1 cold-start seed export and import for SilvaDB",
        "council" => "Multi-voice decision making and tradeoff analysis",
        "ast_surgeon" => "AST manipulation and code transformation",
        "audio_tools" => "Audio file processing and conversion",
        "ffmpeg_tools" => "FFmpeg multimedia processing tools",
        "screenshot_tools" => "Screen capture and screenshot utilities",
        "clipboard_tools" => "Clipboard read and write utilities",
        "local_llm_proxy" => "Local LLM inference proxy and requests",
        "biome_warden" => "Biome code quality linting and formatting",
        "audit" => "Security audit and system integrity checks",
        "cron_scheduler" => "Scheduled task and cron job management",
        "coordinator" => "Orchestrate multi-step tasks: research then implement, do X then Y, first do A then do B, plan and execute",
        _ => return None,
    })
}

fn name_to_description(name: &str) -> String {
    if let Some(desc) = description_override(name) {
        return desc.to_string();
    }
    let words: Vec<String> = name.split('_')
        .map(|w| match w {
            "ui" => "UI".to_string(),
            "mcp" => "MCP".to_string(),
            "llm" => "LLM".to_string(),
            "api" => "API".to_string(),
            "n8n" => "n8n".to_string(),
            "pdf" => "PDF".to_string(),
            "ast" => "AST".to_string(),
            "ner" => "NER".to_string(),
            "ocr" => "OCR".to_string(),
            "t2i" => "T2I".to_string(),
            "i2i" => "I2I".to_string(),
            "coloquio" => "Coloquio conversation".to_string(),
            "cron" => "Cron scheduled".to_string(),
            "biome" => "Biome code quality".to_string(),
            other => other.to_string(),
        })
        .collect();
    let desc = words.join(" ");
    if desc.len() > 10 { desc } else { format!("{name} guild tools") }
}

/// Extract trigger phrases from a guild's Python file by scanning for
/// "Use for:" lines in module docstrings, including continuation lines.
fn extract_trigger_phrases(content: &str) -> Vec<String> {
    let mut phrases = Vec::new();
    // Lexer-lite over triple-quoted strings: every `"""`/`'''` delimiter toggles
    // open/close state (Python semantics), including mid-line closes
    // (`('full', ...)."""`) and SQL-style strings (`execute("""...""", (args))`).
    // A line-based toggle desyncs on the SQL cases and silences whole guilds
    // (audit.py: 17 triggers -> 0 with a naive mid-line-close rule).
    let mut open_quote: Option<&'static str> = None;
    let mut collecting = false;
    let mut pending = String::new();

    for line in content.lines() {
        let mut pos = 0usize;
        // `loop` (not `while`) so empty lines still reach the terminator-flush
        // in feed_trigger_content — a blank line ends a Use-for list.
        loop {
            let slice = &line[pos..];
            let next = match (slice.find("\"\"\""), slice.find("'''")) {
                (Some(a), Some(b)) if a <= b => Some((a, "\"\"\"")),
                (Some(_), Some(b)) => Some((b, "'''")),
                (Some(a), None) => Some((a, "\"\"\"")),
                (None, Some(b)) => Some((b, "'''")),
                (None, None) => None,
            };
            match next {
                Some((p, d)) => {
                    if open_quote.is_some() {
                        feed_trigger_content(&slice[..p], &mut collecting, &mut pending, &mut phrases);
                    }
                    if open_quote == Some(d) {
                        open_quote = None;
                        if collecting {
                            for phrase in pending.split(',') {
                                let p = phrase.trim().to_string();
                                if !p.is_empty() { phrases.push(p); }
                            }
                            pending.clear();
                            collecting = false;
                        }
                    } else if open_quote.is_none() {
                        open_quote = Some(d);
                    }
                    // else: foreign delimiter inside an open string -> literal
                    // text, no toggle.
                    pos += p + d.len();
                }
                None => {
                    if open_quote.is_some() {
                        feed_trigger_content(slice, &mut collecting, &mut pending, &mut phrases);
                    }
                    break;
                }
            }
        }
    }
    // flush if docstring never closed
    if collecting {
        for phrase in pending.split(',') {
            let p = phrase.trim().to_string();
            if !p.is_empty() { phrases.push(p); }
        }
    }
    phrases
}

/// Feed one stretch of open-string text into the Use-for collector.
fn feed_trigger_content(
    text: &str,
    collecting: &mut bool,
    pending: &mut String,
    phrases: &mut Vec<String>,
) {
    let trimmed = text.trim();
    if let Some(use_for_pos) = trimmed.find("Use for:") {
        let use_for = trimmed[use_for_pos + 8..].trim();
        pending.push_str(use_for);
        *collecting = true;
    } else if *collecting {
        if trimmed.is_empty()
            || trimmed.starts_with("Args:")
            || trimmed.starts_with("Returns:")
            || trimmed.starts_with("Raises:")
        {
            for phrase in pending.split(',') {
                let p = phrase.trim().to_string();
                if !p.is_empty() { phrases.push(p); }
            }
            pending.clear();
            *collecting = false;
        } else {
            pending.push(' ');
            pending.push_str(trimmed);
        }
    }
}

/// Extract guild name from `mcp = FastMCP("name")` or similar pattern.
fn extract_guild_name(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(start) = trimmed.find("FastMCP(") {
            let after = &trimmed[start + 8..];
            if let Some(end) = after.find(&[')', '\n'][..]) {
                let inner = &after[..end];
                let name = inner.trim_matches(&['"', '\''][..]);
                if !name.is_empty() && !name.contains(|c: char| c.is_whitespace()) {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

/// ¿La línea empieza con una comilla triple (docstring Python)? Se comprueba en
/// bytes para no incrustar secuencias de comillas en el propio fuente.
fn starts_with_triple_quote(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.starts_with(&[0x22, 0x22, 0x22]) || bytes.starts_with(&[0x27, 0x27, 0x27])
}

/// Quita un comentario `# ...` de una linea de Python (solo fuera de cadenas).
fn strip_python_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Acumula en `out` el contenido de un bloque `CAPABILITIES = {...}` contando
/// llaves (ignorando las que están dentro de cadenas) e **incluyendo la llave de
/// cierre**. Devuelve `true` cuando el bloque queda cerrado.
fn push_capabilities_block(code: &str, out: &mut String, depth: &mut i32) -> bool {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in code.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                out.push(ch);
            }
            '{' => {
                *depth += 1;
                out.push(ch);
            }
            '}' => {
                *depth -= 1;
                out.push(ch);
                if *depth <= 0 {
                    return true;
                }
            }
            _ => out.push(ch),
        }
    }
    false
}

/// U96: quita las comas finales de un bloque Python acumulado (solo fuera de
/// cadenas): una `,` seguida solo de whitespace y de `]` o `}` no es JSON.
fn drop_trailing_commas(block: &str) -> String {
    let mut out = String::with_capacity(block.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let chars: Vec<char> = block.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                out.push(ch);
            }
            ',' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && (chars[j] == ']' || chars[j] == '}') {
                    // coma final antes de ] o }: se descarta (U96)
                } else {
                    out.push(ch);
                }
            }
            _ => out.push(ch),
        }
        i += 1;
    }
    out
}

/// U96b (F1): convierte `True`/`False`/`None` DESNUDOS fuera de cadenas en
/// `true`/`false`/`null` de JSON. El `.replace("True", "true")` legado era
/// ciego y corrompia tambien los valores de texto que contenian esas palabras
/// (REV-U96 F1: `"description": "True y False son keywords"` pasaba a
/// `"true y false son keywords"`). Los limites de palabra son naturales: se
/// captura la palabra completa y solo se mapea si es exactamente un literal
/// de Python. Dentro de cadenas (con escapes) no se toca nada.
fn replace_python_literals(block: &str) -> String {
    let mut out = String::with_capacity(block.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let chars: Vec<char> = block.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                out.push(ch);
                i += 1;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                match word.as_str() {
                    "True" => out.push_str("true"),
                    "False" => out.push_str("false"),
                    "None" => out.push_str("null"),
                    _ => out.push_str(&word),
                }
            }
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Extract CAPABILITIES dict from a Python guild file.
///
/// D-35(a): antes, la linea con la llave de cierre se descartaba (el `break`
/// ocurria antes de anadirla), asi que cualquier declaracion multilinea quedaba
/// truncada y `serde_json` devolvia `None` (vision y websearch nunca llegaban a
/// `check_capabilities`). Ahora se acumulan los caracteres del bloque contando
/// llaves fuera de cadenas e incluyendo el `}` final; los comentarios `#`
/// (tambien con llaves dentro) se ignoran fuera de cadenas. Se sigue soportando
/// el dict de una linea y la conversion `True`/`False`/`None` de Python a JSON.
///
/// U96: tolera coma final antes de `]`/`}` (con whitespace intermedio) y
/// comentarios en la linea inicial; si la declaracion existe y no se puede
/// leer, falla en voz alta (`tracing::error!`) y devuelve el marcador
/// fail-closed [`CAPABILITIES_UNREADABLE_KEY`] — nunca None, que es como se
/// perdio el control de exec_tools de browser. Sin declaracion, None
/// (comportamiento historico: guild sin CAPABILITIES no se enforce).
///
/// U96b (REV-U96 F1/F2): la conversion de literales Python a JSON es ahora
/// sensible a cadenas (los valores de texto con True/False/None ya no se
/// corrompen) y se retiran los reemplazos legado de coma-llave, redundantes
/// con drop_trailing_commas y corruptores de cadenas.
/// B13 (revisión ciclo 2): marcador de declaración presente pero
/// ilegible. Viaja como capabilities PRESENTES y `enforce_capabilities`
/// bloquea la guild con error en llano: una errata en la declaración de
/// seguridad ya no se convierte en ausencia de declaración (permiso
/// total). El operador puede arreglar la declaración, quitarla si la
/// guild no declara nada, o apagar el enforcement entero con
/// `[security] capabilities_enforce = false`.
pub const CAPABILITIES_UNREADABLE_KEY: &str = "__unreadable_declaration__";

/// B13: `CAPABILITIES = {}` declara «nada»: presente y restrictivo
/// (sin ejecución y sin rutas), no «sin capabilities». Las
/// herramientas sin ejecución ni argumentos de ruta siguen trabajando.
fn empty_capabilities() -> serde_json::Value {
    serde_json::json!({"process_execution": false, "filesystem_scope": []})
}

pub fn extract_capabilities(content: &str) -> Option<serde_json::Value> {
    match extract_capabilities_checked(content) {
        Ok(v) => v,
        Err(detail) => {
            tracing::error!(
                "CAPABILITIES declarado pero ilegible: la guild queda BLOQUEADA por                  capabilities (fail-closed), no sin enforcement. {detail}"
            );
            Some(serde_json::json!({CAPABILITIES_UNREADABLE_KEY: true}))
        }
    }
}

/// Como `extract_capabilities`, pero Err(detalle) cuando existe la declaracion
/// y no parsea; Ok(None) cuando no hay declaracion.
fn extract_capabilities_checked(content: &str) -> Result<Option<serde_json::Value>, String> {
    let mut started = false;
    let mut depth = 0i32;
    let mut json = String::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if starts_with_triple_quote(trimmed) {
            continue;
        }
        if !started {
            let Some(pos) = trimmed.find("CAPABILITIES") else {
                continue;
            };
            // Declaración a nivel de módulo: la línea empieza por
            // CAPABILITIES. Un comentario o una cadena que la mencione
            // (`# CAPABILITIES = {}` de ejemplo) no es declaración y no
            // debe bloquear/restringir la guild.
            let before_ok = pos == 0;
            let after_keyword = &trimmed[pos + 12..];
            let after_ok = !after_keyword
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            if !before_ok || !after_ok {
                continue;
            }
            let after_keyword = after_keyword.trim();
            // `CAPABILITIES = ...` o con anotación `CAPABILITIES: dict = ...`.
            let rest = if let Some(rest) = after_keyword.strip_prefix('=') {
                rest
            } else if after_keyword.starts_with(':') {
                match after_keyword.find('=') {
                    Some(eq) => &after_keyword[eq + 1..],
                    None => continue,
                }
            } else {
                continue;
            };
            let rest = rest.trim();
            let Some(body) = rest.strip_prefix('{') else {
                // B13: declaración presente pero no-dict (`None`, lista,
                // string, errata): ilegible, nunca «sin declaración».
                return Err(format!(
                    "CAPABILITIES no es un dict: {rest:?}; declara un dict                      (process_execution/filesystem_scope/exec_tools) o quita la línea"
                ));
            };
            // U96: comentario tras la coma en la linea inicial (`CAPABILITIES = {  # ...`)
            let body = strip_python_comment(body);
            started = true;
            depth = 1;
            json.push('{');
            if push_capabilities_block(body, &mut json, &mut depth) {
                break;
            }
        } else {
            let code = strip_python_comment(trimmed);
            if code.trim().is_empty() {
                continue;
            }
            if push_capabilities_block(code, &mut json, &mut depth) {
                break;
            }
        }
    }

    if json.is_empty() {
        return Ok(None);
    }
    if json.chars().filter(|c| !c.is_whitespace()).collect::<String>() == "{}" {
        // B13: `{}` es declaración presente y restrictiva.
        return Ok(Some(empty_capabilities()));
    }

    // U96b: conversion unica sensible a cadenas. F1: True/False/None solo
    // fuera de cadenas (replace_python_literals). F2: se retiran los
    // reemplazos legado .replace(",}", "}") y .replace(", }", "}") —
    // drop_trailing_commas ya quita las comas antes de ]/} fuera de cadenas,
    // y los reemplazos legado corrompian cadenas con esas secuencias (REV-U96).
    let json_str = replace_python_literals(&drop_trailing_commas(&json));
    serde_json::from_str(&json_str)
        .map(Some)
        .map_err(|e| format!("{e}; bloque acumulado: {json_str}"))
}

/// Extract individual tool names declared via `@mcp.tool` / `@app.tool` / `@tool` in Python guild files.
fn extract_subtools(content: &str) -> Vec<String> {
    let mut tools = Vec::new();
    let mut expect_def = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.contains("@mcp.tool") || trimmed.contains("@app.tool") || trimmed.starts_with("@tool") {
            expect_def = true;
            continue;
        }
        if expect_def {
            if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
                if let Some(name_part) = trimmed.split("def ").nth(1)
                    && let Some(func_name) = name_part.split('(').next()
                {
                    let name = func_name.trim();
                    if !name.is_empty() && !name.starts_with('_') && !tools.contains(&name.to_string()) {
                        tools.push(name.to_string());
                    }
                }
                expect_def = false;
            } else if !trimmed.starts_with('@') && !trimmed.is_empty() {
                expect_def = false;
            }
        }
    }

    tools
}

/// Scan the guilds directory and auto-discover all guilds.
/// Returns descriptors derived from file paths and docstrings.
pub fn scan_guilds_directory(guilds_root: &Path) -> Vec<GuildDescriptor> {
    let overrides = guild_overrides();
    let mut descriptors = Vec::new();

    let entries = match std::fs::read_dir(guilds_root) {
        Ok(e) => e,
        Err(_) => return descriptors,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() { continue; }
        let category_dir = path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();

        let plugins_dir = path.join("plugins");
        let search_dir = if plugins_dir.is_dir() { plugins_dir } else { path.clone() };

        if let Ok(files) = std::fs::read_dir(&search_dir) {
            for file_entry in files.flatten() {
                let file_path = file_entry.path();
                if file_path.extension().and_then(|e| e.to_str()) != Some("py") {
                    continue;
                }

                let file_stem = file_path.file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");

                if file_stem.starts_with('_') { continue; }

                let content = std::fs::read_to_string(&file_path).unwrap_or_default();
                if extract_guild_name(&content).is_none() { continue; }
                let guild_name = name_override(file_stem).unwrap_or(file_stem).to_string();
                if EXCLUDED_GUILDS.contains(&guild_name.as_str()) {
                    continue;
                }
                let trigger_phrases = extract_trigger_phrases(&content);

                let module_path = if search_dir.ends_with("plugins") {
                    format!("guilds.{category_dir}.plugins.{file_stem}")
                } else {
                    format!("guilds.{category_dir}.{file_stem}")
                };

                let description = name_to_description(&guild_name);
                let (weight, req_args) = overrides
                    .get(guild_name.as_str())
                    .cloned()
                    .unwrap_or((GuildWeight::Medium, vec![]));
                let required_args: Vec<String> = req_args.into_iter().map(String::from).collect();

                let capabilities = extract_capabilities(&content);

                let permissions = match guild_name.as_str() {
                    "bash" => vec!["process_execution".to_string(), "filesystem_write".to_string()],
                    "filesystem" | "git" | "code" => vec!["filesystem_write".to_string()],
                    "docker" => vec!["container_admin".to_string(), "process_execution".to_string()],
                    _ => vec![],
                };
                let side_effects = match guild_name.as_str() {
                    "bash" | "filesystem" | "git" => vec!["file_mutation".to_string()],
                    "docker" => vec!["container_state_change".to_string()],
                    _ => vec![],
                };
                let estimated_cost = match weight {
                    GuildWeight::Light => Some("local_zero_cost".to_string()),
                    GuildWeight::Medium => Some("light_cpu".to_string()),
                    GuildWeight::Heavy => Some("heavy_compute".to_string()),
                };

                // M40-P3: rollback spec is a real contract, not a checkbox.
                // Format: "undo_tool(param_from_result)". scheduler.schedule
                // returns the schedule_id as its raw result text, so
                // cancel_schedule(schedule_id) can be driven from it. Guilds
                // without a reversible operation stay `None` (honest minimal
                // report, no invented metadata).
                let rollback = match guild_name.as_str() {
                    "scheduler" => Some("cancel_schedule(schedule_id)".to_string()),
                    _ => None,
                };
                let subtools = extract_subtools(&content);
                descriptors.push(GuildDescriptor {
                    name: guild_name,
                    description,
                    module_path,
                    category: dir_to_category(&category_dir),
                    trigger_phrases,
                    embedding: None,
                    negative_keywords: vec![],
                    required_args,
                    weight,
                    capabilities,
                    permissions,
                    estimated_cost,
                    side_effects,
                    examples: vec![],
                    preconditions: vec![],
                    verification: Some("status_check_or_exit_code".to_string()),
                    rollback,
                    subtools,
                });
            }
        }
    }

    descriptors
}

/// Returns the guild catalog auto-discovered from the filesystem.
///
/// Resolution order lives in [`guild_root_candidates`] (T-DSH-1, piloto DSH
/// 2026-10-19 — see `docs/internal/IMPL_piloto_dsh_2026-10-19.md`): the old
/// inline heuristic silently yielded an empty catalog whenever the running
/// executable sat outside the repo (external `CARGO_TARGET_DIR`), because
/// its only fallback walked up from `current_exe()`.
static CATALOG_CACHE: OnceLock<Vec<GuildDescriptor>> = OnceLock::new();

pub fn builtin_catalog() -> Vec<GuildDescriptor> {
    CATALOG_CACHE.get_or_init(|| {
        let env_root = std::env::var_os("TYLLUAN_REPO_ROOT").map(PathBuf::from);
        let cwd = std::env::current_dir().unwrap_or_default();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));

        let candidates = guild_root_candidates(&cwd, exe_dir.as_deref(), env_root.as_deref());
        // First candidate that really contains a `guilds/` directory wins.
        // When none does (installed binary with no checkout visible), keep
        // the previous behavior: scan the last candidate anyway, which
        // yields an empty catalog.
        let guilds_dir = candidates
            .iter()
            .find(|root| root.join("guilds").is_dir())
            .or_else(|| candidates.last())
            .map(|root| root.join("guilds"))
            .unwrap_or_else(|| PathBuf::from("guilds"));

        let mut catalog = scan_guilds_directory(&guilds_dir);
        catalog.sort_by(|a, b| a.name.cmp(&b.name));
        catalog
    }).clone()
}

/// Capacidades declaradas por guild (solo las que declaran), cacheadas
/// una vez: el guardián del doctor las consulta por foto y clonar el
/// catálogo entero de descriptores en cada diagnose era coste puro.
pub fn builtin_capabilities(
) -> &'static std::collections::BTreeMap<String, serde_json::Value> {
    static CAPS_CACHE: OnceLock<std::collections::BTreeMap<String, serde_json::Value>> =
        OnceLock::new();
    CAPS_CACHE.get_or_init(|| {
        builtin_catalog()
            .into_iter()
            .filter_map(|d| d.capabilities.map(|caps| (d.name, caps)))
            .collect()
    })
}

/// Roots to probe, in priority order, for a directory containing `guilds/`:
///
/// 1. `TYLLUAN_REPO_ROOT` when the env var is set — explicit override; an
///    env root without a `guilds/` directory is probed first but skipped by
///    the caller's existence check (it never hijacks resolution).
/// 2. The process working directory and its parent — production runs from
///    the repo root, and `cargo test` sets the CWD to the crate directory,
///    so the parent probe keeps that case working. Order preserved from the
///    pre-T-DSH-1 implementation on purpose.
/// 3. The executable's directory walked up 6 levels — binaries built
///    *inside* the repo (`repo/target/debug/…`).
/// 4. Compile-time anchor `env!("CARGO_MANIFEST_DIR")` + `../..` (the repo
///    root as seen from `crates/tylluan-kernel`). This is what keeps the
///    catalog resolving when the executable sits *outside* the repo — e.g.
///    `cargo test` with an external `CARGO_TARGET_DIR`, where the old
///    exe-based walk-up found nothing and the catalog came back empty
///    (41 false test failures, piloto DSH 2026-10-19).
///
/// Pure candidate list — no filesystem access — so tests can pin the order
/// with simulated paths; resolution itself is the caller's
/// `candidate.join("guilds").is_dir()` check.
fn guild_root_candidates(
    cwd: &Path,
    exe_dir: Option<&Path>,
    env_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(root) = env_root {
        candidates.push(root.to_path_buf());
    }

    candidates.push(cwd.to_path_buf());
    if let Some(parent) = cwd.parent() {
        candidates.push(parent.to_path_buf());
    }

    if let Some(dir) = exe_dir {
        let mut candidate = dir.to_path_buf();
        for _ in 0..6 {
            candidates.push(candidate.clone());
            match candidate.parent() {
                Some(parent) => candidate = parent.to_path_buf(),
                None => break,
            }
        }
    }

    // crates/tylluan-kernel → two levels up is the repo root, baked in at
    // compile time. Same anchoring pattern already used by this module's
    // own tests (`repo_root` via CARGO_MANIFEST_DIR).
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."),
    );

    candidates
}

/// Root that actually contains `guilds/`, resolved exactly like
/// `builtin_catalog()` does.
///
/// P1 installer (TL order 2026-11-10): a release install puts the kernel in
/// `<install>/bin` and the Python guilds in `<install>/bin/guilds`, and the
/// operator starts it from whatever directory their shell happens to be in.
/// The cwd-based `setup::find_workspace_root()` then lands somewhere without
/// `guilds/`, so every spawn died on "ghost guild … missing" while the router
/// catalog — which already probes the executable's directory — looked fine.
/// Spawning has to use the same answer as the catalog, or the two disagree.
///
/// `fallback` is returned untouched when no candidate qualifies, so a caller
/// that passes a deliberate path keeps its previous behavior.
pub fn guilds_root(fallback: &Path) -> PathBuf {
    let env_root = std::env::var_os("TYLLUAN_REPO_ROOT").map(PathBuf::from);
    let cwd = std::env::current_dir().unwrap_or_default();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()));
    pick_guilds_root(
        &guild_root_candidates(&cwd, exe_dir.as_deref(), env_root.as_deref()),
        fallback,
    )
}

/// Pure half of `guilds_root`: the first candidate with a real `guilds/`
/// directory, else `fallback`.
fn pick_guilds_root(candidates: &[PathBuf], fallback: &Path) -> PathBuf {
    candidates
        .iter()
        .find(|root| root.join("guilds").is_dir())
        .cloned()
        .unwrap_or_else(|| fallback.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    // U11: objetivos de propiedad (fuzzing ligero en CI via proptest, ya
    // dev-dependency y ya corre en el job lib). El parser de CAPABILITIES
    // consume ficheros Python de guilds: entrada arbitraria nunca debe
    // panicar, y un dict generado debe sobrevivir ida y vuelta.
    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]

        #[test]
        fn u11_extract_capabilities_arbitrario_no_panica(
            s in proptest::string::string_regex(".{0,400}").unwrap()
        ) {
            let _ = extract_capabilities_checked(&s);
            let _ = extract_capabilities(&s);
        }

        #[test]
        fn u11_extract_capabilities_ida_y_vuelta(
            exec in proptest::bool::ANY,
            hosts in proptest::collection::vec("[a-z]{1,12}\\.example:[0-9]{2,5}", 0..4),
            scope in proptest::collection::vec("[a-z/]{1,16}", 0..3),
        ) {
            let hosts_py = hosts.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
            let scope_py = scope.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
            let src = format!(
                "CAPABILITIES = {{\n    \"process_execution\": {},\n    \"network_hosts\": [{}],\n    \"filesystem_scope\": [{}],\n}}\n",
                if exec { "True" } else { "False" }, hosts_py, scope_py
            );
            let parsed = extract_capabilities(&src).expect("dict generado debe parsear");
            proptest::prop_assert_eq!(parsed["process_execution"].as_bool(), Some(exec));
            proptest::prop_assert_eq!(
                parsed["network_hosts"].as_array().map(|a| a.len()),
                Some(hosts.len())
            );
            proptest::prop_assert_eq!(
                parsed["filesystem_scope"].as_array().map(|a| a.len()),
                Some(scope.len())
            );
        }
    }

    /// P1 installer: el registro de guilds tiene que resolver `guilds/` igual
    /// que el catalogo (cwd -> directorio del ejecutable -> ancla de
    /// compilacion). Antes usaba solo el cwd y una instalacion limpia arrancaba
    /// con todos los guilds como "ghost guild ... missing".
    #[test]
    fn p1_pick_guilds_root_prefiere_el_candidato_con_guilds() {
        let dir = tempfile::tempdir().unwrap();
        let sin_guilds = dir.path().join("bin");
        let con_guilds = dir.path().join("install");
        std::fs::create_dir_all(&sin_guilds).unwrap();
        std::fs::create_dir_all(con_guilds.join("guilds")).unwrap();

        assert_eq!(
            pick_guilds_root(&[sin_guilds.clone(), con_guilds.clone()], &sin_guilds),
            con_guilds,
            "gana el primer candidato que tiene guilds/"
        );

        std::fs::remove_dir_all(con_guilds.join("guilds")).unwrap();
        assert_eq!(
            pick_guilds_root(&[sin_guilds.clone(), con_guilds], &sin_guilds),
            sin_guilds,
            "sin candidato valido se devuelve el fallback, no una ruta inventada"
        );
    }

    #[test]
    fn extract_capabilities_handles_multiline_singleline_and_comments() {
        let single = "CAPABILITIES = {\"process_execution\": True}\n";
        let parsed = extract_capabilities(single).expect("dict de una linea");
        assert_eq!(parsed["process_execution"], serde_json::json!(true));

        let multiline = "CAPABILITIES = {\n    \"process_execution\": False,\n    \"filesystem_scope\": [\"/\"],\n    \"network_hosts\": [],\n}\n";
        let parsed = extract_capabilities(multiline).expect("dict multilinea");
        assert_eq!(parsed["process_execution"], serde_json::json!(false));
        assert_eq!(parsed["filesystem_scope"][0], serde_json::json!("/"));
        assert_eq!(parsed["network_hosts"], serde_json::json!([]));

        let commented = "CAPABILITIES = {\n    # comentario con llaves { } que no cuentan\n    \"process_execution\": False,  # sin ejecucion\n    \"network_hosts\": [\"127.0.0.1:32700\"],\n}\n";
        let parsed = extract_capabilities(commented).expect("dict multilinea con comentarios");
        assert_eq!(parsed["process_execution"], serde_json::json!(false));
        assert_eq!(parsed["network_hosts"][0], serde_json::json!("127.0.0.1:32700"));

        assert!(extract_capabilities("OTRA_COSA = 1").is_none());
        // B13: {} ya no es «sin capabilities» (ver test b13 de abajo).
        assert!(extract_capabilities("CAPABILITIES = {}").is_some());
    }

    // U96 (ROJO antes del fix): coma final antes de `]` en una lista, vista en
    // guilds/core/browser.py (PR 61). Hoy `extract_capabilities` devuelve None
    // en silencio y se pierde el control de exec_tools.
    #[test]
    fn u96_coma_final_antes_de_corchete_en_lista() {
        let src = "CAPABILITIES = {\n    \"exec_tools\": [\"browser_navigate\", \"search_web\",],\n    \"process_execution\": False,\n}\n";
        let parsed = extract_capabilities(src).expect("coma final antes de ] debe parsear (U96)");
        assert_eq!(parsed["exec_tools"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["process_execution"], serde_json::json!(false));
    }

    // U96 (ROJO antes del fix): comentario tras la coma en la linea inicial
    // (`CAPABILITIES = {  # ...`) — hoy el comentario se mete al JSON y falla.
    #[test]
    fn u96_comentario_en_la_linea_inicial_tras_la_llave() {
        let src = "CAPABILITIES = {  # declaracion\n    \"process_execution\": True,  # sin ejecucion\n}\n";
        let parsed = extract_capabilities(src).expect("comentario en la linea inicial debe parsear (U96)");
        assert_eq!(parsed["process_execution"], serde_json::json!(true));
    }

    // U96: coma final antes de `]` con el corchete en la linea siguiente.
    #[test]
    fn u96_coma_final_antes_de_corchete_en_linea_siguiente() {
        let src = "CAPABILITIES = {\n    \"network_hosts\": [\n        \"x:443\",\n    ],\n}\n";
        let parsed = extract_capabilities(src).expect("coma final antes de ] en linea aparte debe parsear (U96)");
        assert_eq!(parsed["network_hosts"][0], serde_json::json!("x:443"));
    }

    // U96: declaracion presente pero ilegible -> Err en el checked + error loud
    // (tracing) en el wrapper; nunca None silencioso. Mutacion: quitar el
    // tracing::error! del wrapper hace fallar este test.
    #[test]
    fn u96_declarado_roto_falla_en_voz_alta() {
        use std::sync::{Arc, Mutex};

        struct Buf(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let buf2 = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || Buf(buf2.clone()))
            .with_max_level(tracing::Level::ERROR)
            .finish();

        let broken = "CAPABILITIES = {\n    \"process_execution\": Verdadero,\n}\n";
        assert!(extract_capabilities_checked(broken).is_err());
        assert!(extract_capabilities_checked("OTRA_COSA = 1").unwrap().is_none());
        let r = tracing::subscriber::with_default(subscriber, || extract_capabilities(broken));
        // B13: ilegible = marcador fail-closed presente, nunca None.
        assert_eq!(
            r.as_ref().and_then(|v| v.get(CAPABILITIES_UNREADABLE_KEY)),
            Some(&serde_json::json!(true))
        );
        let logged = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
        assert!(
            logged.contains("CAPABILITIES declarado pero ilegible"),
            "debe loguear en voz alta; log capturado: {logged}"
        );
    }

    // U96b (REV-U96 F1): los valores de texto con True/False/None sobreviven
    // intactos — el .replace ciego legado los corrompia.
    #[test]
    fn u96b_texto_con_true_false_none_intacto() {
        let src = "CAPABILITIES = {\n    \"description\": \"True y False son keywords, None tampoco\",\n}\n";
        let parsed = extract_capabilities(src).expect("parsea");
        assert_eq!(
            parsed["description"].as_str(),
            Some("True y False son keywords, None tampoco"),
            "F1: el texto con True/False/None debe sobrevivir intacto; obtener: {}",
            parsed["description"]
        );
    }

    // U96b (REV-U96 F2): `,}` y `, }` dentro de cadenas sobreviven intactos —
    // los reemplazos legado los corrompi (y eran redundantes).
    #[test]
    fn u96b_coma_llave_en_cadena_intacta() {
        let src = "CAPABILITIES = {\n    \"r\": \"x,}\",\n    \"s\": \"y, }\",\n}\n";
        let parsed = extract_capabilities(src).expect("parsea");
        assert_eq!(parsed["r"].as_str(), Some("x,}"), "F2: coma-llave en cadena intacta");
        assert_eq!(parsed["s"].as_str(), Some("y, }"), "F2: coma-espacio-llave en cadena intacta");
    }

    // U96b: fuera de cadenas, los True/False/None desnudos siguen pasando a
    // true/false/null de JSON.
    #[test]
    fn u96b_literal_python_fuera_de_cadena_se_convierte() {
        let src = "CAPABILITIES = {\n    \"a\": True,\n    \"b\": False,\n    \"c\": None,\n}\n";
        let parsed = extract_capabilities(src).expect("parsea");
        assert_eq!(parsed["a"], serde_json::json!(true));
        assert_eq!(parsed["b"], serde_json::json!(false));
        assert!(parsed["c"].is_null(), "None -> null; obtener: {}", parsed["c"]);
    }

    #[test]
    fn b13_catalogo_vacio_o_ilegible_no_es_sin_capabilities() {
        // {} en sus grafías: presente y restrictivo, no None.
        for src in [
            "CAPABILITIES = {}\n",
            "CAPABILITIES = { }\n",
            "CAPABILITIES = {\n}\n",
            "CAPABILITIES: dict = {}\n",
        ] {
            let caps = extract_capabilities(src).expect("{} debe dar capabilities presentes");
            assert_eq!(caps["process_execution"], serde_json::json!(false), "{src:?}");
            assert_eq!(caps["filesystem_scope"], serde_json::json!([]), "{src:?}");
        }
        // Ilegible/no-dict: marcador fail-closed presente, nunca None.
        for src in [
            "CAPABILITIES = None\n",
            "CAPABILITIES = []\n",
            "CAPABILITIES = \"ninguna\"\n",
            "CAPABILITIES = {\"process_execution\": Verdadero}\n",
            "CAPABILITIES = {\"process_execution\": False\n", // sin cerrar
        ] {
            let caps = extract_capabilities(src).expect("ilegible debe dar marcador presente");
            assert_eq!(
                caps[CAPABILITIES_UNREADABLE_KEY],
                serde_json::json!(true),
                "{src:?}"
            );
        }
        // Legítimo intacto: sin declaración sigue None (histórico) y la
        // declaración válida parsea igual; un uso no es declaración.
        assert!(extract_capabilities("OTRA_COSA = 1\n").is_none());
        assert!(extract_capabilities("x = CAPABILITIES\n").is_none());
        assert!(extract_capabilities("MY_CAPABILITIES = {}\n").is_none());
        assert!(extract_capabilities("# CAPABILITIES = {}\n").is_none());
        let ok = extract_capabilities("CAPABILITIES = {\"process_execution\": True}\n")
            .expect("válida");
        assert_eq!(ok["process_execution"], serde_json::json!(true));
    }

    #[test]
    fn test_catalog_not_empty() {
        let catalog = builtin_catalog();
        // All guilds auto-discovered from guilds/ directory
        // Count should match number of .py files with FastMCP servers
        assert!(catalog.len() >= 35, "Expected at least 35 guilds, got {}", catalog.len());
        // Verify critical guilds are present
        let names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"bash"), "bash guild missing");
        assert!(names.contains(&"filesystem"), "filesystem guild missing");
        assert!(names.contains(&"memory"), "memory guild missing");
    }

    /// T-DSH-1 (piloto DSH 2026-10-19): pin the candidate order for the
    /// `guilds/` directory — explicit env override first, then cwd/parent
    /// (the production order, deliberately unchanged), then the exe
    /// walk-up, then the compile-time CARGO_MANIFEST_DIR anchor last.
    /// Simulated paths only; no filesystem access needed for the order.
    #[test]
    fn test_guild_root_candidates_order_env_first_anchor_last() {
        let candidates = guild_root_candidates(
            Path::new("/sim/cwd/inside"),
            Some(Path::new("/sim/external-target/debug/deps")),
            Some(Path::new("/sim/env-root")),
        );
        assert_eq!(
            candidates.first().map(|p| p.as_path()),
            Some(Path::new("/sim/env-root")),
            "TYLLUAN_REPO_ROOT must be probed first"
        );
        assert_eq!(
            candidates.get(1).map(|p| p.as_path()),
            Some(Path::new("/sim/cwd/inside")),
            "cwd must keep its pre-T-DSH-1 production position"
        );
        assert_eq!(
            candidates.get(2).map(|p| p.as_path()),
            Some(Path::new("/sim/cwd")),
            "cwd's parent must come right after cwd (cargo test sets CWD to the crate dir)"
        );
        assert_eq!(
            candidates.get(3).map(|p| p.as_path()),
            Some(Path::new("/sim/external-target/debug/deps")),
            "the exe walk-up must start at the executable's directory"
        );

        let anchor = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        assert_eq!(
            candidates.last().map(|p| p.as_path()),
            Some(anchor.as_path()),
            "the compile-time anchor must be the final fallback"
        );
        // And it must actually resolve inside this checkout — that is exactly
        // what an external CARGO_TARGET_DIR run depends on.
        assert!(
            anchor.join("guilds").is_dir(),
            "manifest anchor does not resolve to this repo: {anchor:?}"
        );
    }

    /// T-DSH-1: with neither cwd nor the executable sitting inside a repo
    /// (external `CARGO_TARGET_DIR` — the piloto failure where 41 catalog
    /// tests saw an empty guild list), resolution must still land on the
    /// compile-time anchor. `TYLLUAN_REPO_ROOT` wins when it exists and
    /// must not hijack when its `guilds/` is missing.
    #[test]
    fn test_resolve_guilds_root_external_exe_falls_back_to_anchor() {
        let anchor = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let tmp = tempfile::tempdir().unwrap();
        let fake_repo = tmp.path().join("fake-repo");
        std::fs::create_dir_all(fake_repo.join("guilds")).unwrap();
        let nowhere = tmp.path().join("nowhere");
        let external_exe = tmp
            .path()
            .join("external-target")
            .join("debug")
            .join("deps");

        // Same resolution the cache performs: first candidate holding guilds/.
        let resolve =
            |cwd: &Path, exe: Option<&Path>, env: Option<&Path>| -> Option<PathBuf> {
                guild_root_candidates(cwd, exe, env)
                    .into_iter()
                    .find(|root| root.join("guilds").is_dir())
            };

        // Env override wins when it points at a real repo root.
        assert_eq!(
            resolve(&nowhere, Some(&external_exe), Some(&fake_repo)).as_deref(),
            Some(fake_repo.as_path())
        );

        // No repo visible from cwd/exe (exe outside the repo): the anchor saves it.
        assert_eq!(
            resolve(&nowhere, Some(&external_exe), None).as_deref(),
            Some(anchor.as_path())
        );

        // Env set but bogus (no guilds/ under it): probed first yet never hijacks.
        let bogus = tmp.path().join("not-a-repo");
        std::fs::create_dir_all(&bogus).unwrap();
        assert_eq!(
            resolve(&nowhere, None, Some(&bogus)).as_deref(),
            Some(anchor.as_path())
        );
    }

    #[test]
    fn test_core_guilds_present() {
        // Auto-discovered guilds get their category from their guilds/ subdirectory.
        // Builders/ → Builder, Scholars/ → Scholar, Wardens/ → Core, Watchers/ → Watcher.
        let catalog = builtin_catalog();
        let names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"bash"), "bash guild missing from catalog");
        assert!(names.contains(&"filesystem"), "filesystem guild missing from catalog");
        assert!(names.contains(&"memory"), "memory guild missing from catalog");
    }

    #[test]
    fn test_no_duplicate_names() {
        let catalog = builtin_catalog();
        let mut names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), catalog.len(), "Duplicate guild names found");
    }

    #[test]
    fn test_all_have_descriptions() {
        let catalog = builtin_catalog();
        for guild in &catalog {
            assert!(!guild.description.is_empty(), "Guild '{}' has empty description", guild.name);
            assert!(guild.description.len() > 10, "Guild '{}' description too short", guild.name);
        }
    }

    #[test]
    fn test_all_module_paths_in_guilds() {
        // All implementations live under guilds/ or are external MCPs
        let catalog = builtin_catalog();
        for guild in &catalog {
            assert!(
                guild.module_path.starts_with("guilds.") || guild.module_path.starts_with("external:"),
                "Guild '{}' has wrong module_path '{}'",
                guild.name, guild.module_path
            );
        }
    }

    #[test]
    fn test_excluded_guilds_are_not_routable() {
        let catalog = builtin_catalog();
        for excluded in EXCLUDED_GUILDS {
            assert!(
                !catalog.iter().any(|guild| guild.name == *excluded),
                "Excluded guild '{excluded}' must not appear in the routable catalog"
            );
        }
    }

    #[test]
    fn test_post_mvp_guilds_present() {
        let catalog = builtin_catalog();
        let names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"git"));
        assert!(names.contains(&"docker"));
        assert!(names.contains(&"monitor"));
        assert!(names.contains(&"system_metrics"));
    }

    #[test]
    fn test_new_guilds_present() {
        let catalog = builtin_catalog();
        let names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        // GLiNER NER triple extraction
        assert!(names.contains(&"knowledge"), "knowledge guild missing from catalog");
        // JSON/YAML/CSV data manipulation
        assert!(names.contains(&"data_tools"), "data_tools guild missing from catalog");
        // Ruff/Prettier/Rustfmt auto-formatter
        assert!(names.contains(&"formatter"), "formatter guild missing from catalog");
    }

    #[test]
    fn test_browser_in_catalog() {
        // browser re-enabled (now uses CDP instead of Playwright - no external dependencies)
        let catalog = builtin_catalog();
        let names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"browser"), "browser should be enabled - uses CDP, no Playwright needed");
    }

    #[test]
    fn test_extract_trigger_phrases_knowledge() {
        let path = std::path::Path::new("guilds/scholars/plugins/knowledge.py");
        let content = if path.exists() {
            std::fs::read_to_string(path).unwrap()
        } else {
            std::fs::read_to_string("../../guilds/scholars/plugins/knowledge.py").unwrap()
        };
        eprintln!("knowledge.py size: {} bytes, has Use for: {}", content.len(), content.contains("Use for:"));
        // Find the Use for: line and dump context
        if let Some(pos) = content.find("Use for:") {
            let start = pos.saturating_sub(200);
            let end = (pos + 300).min(content.len());
            eprintln!("--- Context around Use for: ---");
            eprintln!("{:?}", &content[start..end]);
            eprintln!("--- End context ---");
        }
        let result = extract_trigger_phrases(&content);
        eprintln!("knowledge file result: {result:?}");
        assert!(!result.is_empty(), "Should extract phrases from knowledge.py");
    }

    #[test]
    fn test_extract_trigger_phrases_midline_docstring_close() {
        // Regression: a docstring closing mid-line (`('full', ...)."""`) must end
        // the docstring, or every subsequent open/close flips parity and later
        // Use-for blocks fall "outside" (this silenced coloquio.py and comfy_ui.py).
        let content = r#"
def _parse_full(text: str) -> bool:
    """Detect an explicit request for untruncated message bodies
    ('full', 'completo', 'sin truncar')."""
    return bool(text)

@mcp.tool()
def read_channel(channel_id: str = "") -> str:
    """Read messages from a Coloquio channel.
    Use for: lee el canal coloquio, unread messages
    """
    return ""
"#;
        let result = extract_trigger_phrases(content);
        assert!(result.contains(&"lee el canal coloquio".to_string()), "got {result:?}");
        assert!(result.contains(&"unread messages".to_string()), "got {result:?}");
        assert_eq!(result.len(), 2, "got {result:?}");
    }

    #[test]
    fn test_extract_trigger_phrases_sql_strings_preserve_parity() {
        // audit.py pattern: SQL triple-quoted strings with code after the closing
        // quotes (`""", (` / `""")`) must not desync docstring parity — the naive
        // mid-line-close rule zeroed audit's 17 triggers.
        let content = r#"
def log_call() -> str:
    """Log a tool call.
    Use for: log audit, registrar auditoria.
    """
    cursor.execute("""
        INSERT INTO t VALUES (1)
    """, (
        1,
    ))
    return ""

@mcp.tool()
def stats() -> str:
    """Get audit statistics.
    Use for: audit stats, estadisticas auditoria.
    """
    return ""
"#;
        let result = extract_trigger_phrases(content);
        assert!(result.contains(&"log audit".to_string()), "got {result:?}");
        assert!(result.contains(&"registrar auditoria.".to_string()), "got {result:?}");
        assert!(result.contains(&"audit stats".to_string()), "got {result:?}");
        assert!(result.contains(&"estadisticas auditoria.".to_string()), "got {result:?}");
        assert_eq!(result.len(), 4, "got {result:?}");
    }

    #[test]
    fn test_coloquio_and_comfy_ui_have_trigger_phrases() {
        // Anti-relapse: both files close docstrings mid-line and used to parse
        // to ZERO triggers while the other 16 trigger-bearing guilds were fine.
        let catalog = builtin_catalog();
        for name in ["coloquio", "comfy_ui"] {
            let g = catalog
                .iter()
                .find(|g| g.name == name)
                .unwrap_or_else(|| panic!("{name} guild missing from catalog"));
            assert!(
                !g.trigger_phrases.is_empty(),
                "{name} should have trigger phrases, got {:?}",
                g.trigger_phrases
            );
        }
        let coloquio = catalog.iter().find(|g| g.name == "coloquio").unwrap();
        assert!(
            coloquio.trigger_phrases.iter().any(|p| p.contains("unread messages")),
            "coloquio must expose its 'unread messages' Use-for phrase, got {:?}",
            coloquio.trigger_phrases
        );
        let dwr = catalog.iter().find(|g| g.name == "deep_web_research").unwrap();
        for phrase in ["estado del arte", "compila un reporte", "investiga"] {
            assert!(
                dwr.trigger_phrases.iter().any(|p| p == phrase),
                "deep_web_research must expose the Spanish Use-for phrase {phrase:?}, got {:?}",
                dwr.trigger_phrases
            );
        }
    }

    #[test]
    fn test_knowledge_guild_has_trigger_phrases() {
        let catalog = builtin_catalog();
        let knowledge = catalog.iter().find(|g| g.name == "knowledge").expect("knowledge guild missing");
        assert!(!knowledge.trigger_phrases.is_empty(), "knowledge guild should have trigger phrases, got {:?}", knowledge.trigger_phrases);
    }

    #[test]
    fn test_dump_trigger_phrases() {
        let catalog = builtin_catalog();
        for g in &catalog {
            eprintln!("{}: desc={:?} triggers sample={:?}", g.name, g.description, g.trigger_phrases.iter().take(5).collect::<Vec<_>>());
        }
    }

    #[test]
    fn test_debug_git_routing() {
        use crate::router::matcher::{GuildMatcher, keyword_score, tokenize};
        let catalog = builtin_catalog();
        let matcher = GuildMatcher::new(catalog.clone());
        let query = "check git status";
        let q_lower = query.to_lowercase();
        let result = matcher.match_guild(query, None, 0.3, None);
        eprintln!("Result for '{query}': {result:?}");
        // Manually check scores for key guilds
        let tokens = tokenize(query);
        for g in &catalog {
            if g.name == "git" || g.name == "filesystem" || g.name == "bash" {
                let trig = if g.trigger_phrases.iter().any(|t| q_lower.contains(t)) { 0.5 } else { 0.0 };
                let kw = keyword_score(&tokens, &g.description, &g.name);
                eprintln!("  {}: kw={:.3} trig={:.1} total={:.3}", g.name, kw, trig, (kw + trig) * 0.45);
            }
        }
    }

    /// ANTI-REGRESSION: Every Python MCP guild must have a catalog entry.
    ///
    /// HOW TO UPDATE THIS TEST:
    /// - Added a new guild .py?  → Add its name to KNOWN_GUILDS below AND add a GuildDescriptor above.
    /// - Deleted a guild .py?   → Remove from KNOWN_GUILDS AND remove the GuildDescriptor.
    /// - File is a utility (no FastMCP server)?  → Add to NOT_GUILDS instead.
    ///
    /// This test exists because guilds have been implemented and silently dead (total_calls=0)
    /// because catalog.rs was never updated. One list = one place to check.
    #[test]
    fn test_every_guild_file_is_in_catalog() {
        // All Python files under guilds/ that expose a FastMCP server.
        // Internal helpers/utilities go in NOT_GUILDS instead.
        const KNOWN_GUILDS: &[&str] = &[
            // guilds/core/
            "audit", "bash", "browser", "code", "code_analysis", "code_graph", "code_reviewer",
            "coloquio", "coloquio_digest", "comfy_ui", "data_tools", "database", "deep_analysis", "deep_web_research",
            "docker", "filesystem", "formatter", "git", "ingest", "knowledge",
            "mcp_bridge", "memory", "monitor", "n8n_bridge", "night_reasoner", "llama_backend", "seed_tools", "pdf", "scrapling", "search",
            "sequential_thinking", "system_metrics", "vision", "websearch", "repo_import",
            // V1 Port — guilds/builders/plugins/, guilds/watchers/plugins/, guilds/wardens/plugins/, guilds/scholars/plugins/
            "audio_tools", "ffmpeg_tools", "screenshot_tools", "clipboard_tools",
            "local_llm_proxy", "cron_scheduler", "coordinator", "biome_warden", "ast_surgeon", "scheduler",
            // NOTE: sandbox.py exists but is experimental — add here when it's production-ready.
        ];

        // Python files under guilds/ that are NOT MCP servers (utilities, helpers, bridges).
        // If you find a guild with total_calls=0, check if it's listed here by mistake.
        const NOT_GUILDS: &[&str] = &[
            "__init__", "_security", "memory_bridge", "sandbox", "silva_utils", "utils",
        ];

        let catalog = builtin_catalog();
        let catalog_names: std::collections::HashSet<&str> =
            catalog.iter().map(|g| g.name.as_str()).collect();

        let mut missing_from_catalog: Vec<&str> = Vec::new();
        let mut missing_from_known: Vec<&str> = Vec::new();

        // Every known, routable guild must be in catalog. Excluded spike files
        // remain covered by the filesystem audit but must not be advertised.
        for &guild in KNOWN_GUILDS {
            if !EXCLUDED_GUILDS.contains(&guild) && !catalog_names.contains(guild) {
                missing_from_catalog.push(guild);
            }
        }

        // Every catalog entry must be in KNOWN_GUILDS (catch phantom entries)
        // Entries with module_path starting with "external:" are external MCP guilds (no .py file)
        let known_set: std::collections::HashSet<&str> = KNOWN_GUILDS.iter().copied().collect();
        let not_guild_set: std::collections::HashSet<&str> = NOT_GUILDS.iter().copied().collect();
        for guild in &catalog {
            let name = guild.name.as_str();
            if guild.module_path.starts_with("external:") {
                continue; // external MCP guild — no .py file needed
            }
            if !known_set.contains(name) && !not_guild_set.contains(name) {
                missing_from_known.push(name);
            }
        }

        assert!(
            missing_from_catalog.is_empty(),
            "Guild files exist but have NO catalog entry — tylluan_do cannot route to them!\n\
             Add GuildDescriptor entries for: {missing_from_catalog:?}\n\
             (Or move to NOT_GUILDS if they are utilities, not MCP servers)"
        );

        assert!(
            missing_from_known.is_empty(),
            "Catalog has entries with no corresponding guild file — possible typo or deleted guild!\n\
             Remove or rename: {missing_from_known:?}"
        );
    }

    /// ANTI-REGRESSION: Every catalog guild must actually be *registered* somewhere
    /// at startup, not just described in catalog.rs.
    ///
    /// `test_every_guild_file_is_in_catalog` above only checks that a guild has a
    /// `GuildDescriptor` — it says nothing about whether `tylluan_do` can ever reach
    /// it. This exact gap shipped to production twice:
    ///   1. "docker" — had a catalog entry, was never added to main.rs's lazy guild
    ///      registration, so tylluan_do answered "Unknown guild: docker".
    ///   2. "night_reasoner" / "llama_backend" — same pattern.
    ///
    /// A guild becomes reachable at runtime through exactly one of two paths in
    /// main.rs:
    ///   - `registry::guild_list::LAZY_GUILDS` (on-demand registration loop), or
    ///   - `tylluan.toml`'s `[guilds.core] always_on` list (always-on loop).
    ///
    /// This test fails if a catalog guild is in neither. To prove it actually
    /// catches the bug class above: temporarily delete the "docker" entry from
    /// `LAZY_GUILDS` in registry/guild_list.rs and re-run this test — it must fail.
    #[test]
    fn test_lazy_or_always_on_guilds_are_registered() {
        use crate::registry::guild_list::LAZY_GUILDS;

        // Mirrors tylluan.toml's [guilds.core] always_on list (kept in sync by hand,
        // same pattern as NOT_GUILDS above). If you edit always_on in tylluan.toml,
        // update this list too, or this test will (correctly) start failing for
        // whichever guild drifted.
        const ALWAYS_ON_GUILDS: &[&str] = &[
            "bash", "filesystem", "monitor", "system_metrics", "vision", "knowledge",
            "comfy_ui", "coloquio", "websearch", "deep_web_research", "code_graph",
            "scrapling", "scheduler",
        ];

        // "vision_moondream" vivio aqui como spike no enrutable (superado por la
        // migracion SmolVLM2 de vision.py) y D-159 lo borro: bajaba pesos de
        // HuggingFace y no estaba en el catalogo usable. Si vuelve un spike, va a
        // EXCLUDED_GUILDS, no a guilds.v2, LAZY_GUILDS ni always_on.
        //
        // "n8n_bridge" lives under guilds/core (not a v1-port gremio directory) and
        // is being wired via registry::guild_list::LAZY_GUILDS in a separate change.
        // Left excluded here until that lands so this test doesn't fail on a gap
        // that belongs to that other change.
        const V2_GREMIO_ONLY_GUILDS: &[&str] = &["n8n_bridge"];

        // sandbox.py is real and extract_guild_name() succeeds on it (so it shows up
        // in builtin_catalog(), which scans the filesystem), but it's explicitly
        // experimental — see the "NOTE: sandbox.py..." comment in KNOWN_GUILDS above
        // and its presence in NOT_GUILDS in test_every_guild_file_is_in_catalog.
        const EXPERIMENTAL_GUILDS: &[&str] = &["sandbox"];

        let lazy_names: std::collections::HashSet<&str> =
            LAZY_GUILDS.iter().map(|(name, _, _)| *name).collect();
        let always_on_set: std::collections::HashSet<&str> =
            ALWAYS_ON_GUILDS.iter().copied().collect();
        let v2_only_set: std::collections::HashSet<&str> =
            V2_GREMIO_ONLY_GUILDS.iter().copied().collect();
        let experimental_set: std::collections::HashSet<&str> =
            EXPERIMENTAL_GUILDS.iter().copied().collect();

        // Third registration path: `[guilds.v2]` gremios, read for real off disk
        // rather than hand-mirrored into a const — a hardcoded list here would
        // silently rot the moment someone edits the gremios without touching this
        // test, which defeats the point of a guardrail.
        // CARGO_MANIFEST_DIR is crates/tylluan-kernel, so the repo root is two
        // levels up. `tylluan.toml` is gitignored (user-local runtime config, may
        // not exist on a fresh checkout or in CI), so fall back to the checked-in
        // `tylluan.example.toml` template, which is kept in sync with it.
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let real_toml = repo_root.join("tylluan.toml");
        let example_toml = repo_root.join("tylluan.example.toml");
        let toml_path = if real_toml.exists() { &real_toml } else { &example_toml };
        let toml_content = std::fs::read_to_string(toml_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", toml_path.display()));
        let config: crate::config::TylluanConfig = toml::from_str(&toml_content)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", toml_path.display()));

        let v2_registered_names: std::collections::HashSet<String> = config
            .guilds
            .v2
            .as_ref()
            .map(|v2| {
                v2.gremios
                    .iter()
                    .flat_map(|g| g.plugins.iter())
                    .map(|plugin| plugin.trim_end_matches(".py").to_string())
                    .collect()
            })
            .unwrap_or_default();

        let catalog = builtin_catalog();
        let mut unreachable: Vec<&str> = Vec::new();
        for guild in &catalog {
            let name = guild.name.as_str();
            if guild.module_path.starts_with("external:") {
                continue; // external MCP guilds are registered via config.external_mcp, not lazy/always_on
            }
            if v2_only_set.contains(name) || experimental_set.contains(name) {
                continue; // known separate gap / experimental, see comments above
            }
            if lazy_names.contains(name) || always_on_set.contains(name) {
                continue;
            }
            if v2_registered_names.contains(name) {
                continue; // reachable via tylluan.toml's [guilds.v2] gremios, verified against the real file above
            }
            unreachable.push(name);
        }

        assert!(
            unreachable.is_empty(),
            "Catalog guild(s) have no GuildDescriptor path to runtime registration —\n\
             tylluan_do will answer \"Unknown guild\" for these even though they pass\n\
             test_every_guild_file_is_in_catalog: {unreachable:?}\n\
             Fix: add each to registry::guild_list::LAZY_GUILDS (on-demand), to\n\
             tylluan.toml's [guilds.core] always_on list (+ mirror it into\n\
             ALWAYS_ON_GUILDS above), or to a gremio's `plugins` list under\n\
             tylluan.toml's [guilds.v2]."
        );
    }

    /// Regression guard for the MD-3 harness finding (2026-09-30): a
    /// LAZY_GUILDS entry whose hardcoded module path no longer exists on disk
    /// used to win the "first registration wins" race against [guilds.v2] and
    /// every lazy spawn died with "MCP handshake FAILED" (reproduced isolated
    /// by benchmarks/benchmark_md3_decomposed_accuracy.py; masked in
    /// production by the persisted registry.json). main.rs now resolves the
    /// module path from the catalog first, but this test keeps the hardcoded
    /// fallback list itself honest: every entry must resolve to a real .py,
    /// either via its catalog descriptor or via its legacy path.
    #[test]
    fn test_lazy_guilds_module_paths_resolve_to_real_files() {
        use crate::registry::guild_list::LAZY_GUILDS;

        // CARGO_MANIFEST_DIR is crates/tylluan-kernel; repo root is two up.
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let catalog = builtin_catalog();
        let by_name: std::collections::HashMap<&str, &str> = catalog
            .iter()
            .map(|d| (d.name.as_str(), d.module_path.as_str()))
            .collect();

        for (name, legacy_module, _) in LAZY_GUILDS.iter().copied() {
            let catalog_path_ok = by_name
                .get(name)
                .map(|mp| repo_root.join(mp.replace('.', "/") + ".py").exists())
                .unwrap_or(false);
            let legacy_path_ok = repo_root
                .join(legacy_module.replace('.', "/") + ".py")
                .exists();
            assert!(
                catalog_path_ok || legacy_path_ok,
                "LAZY_GUILDS entry '{name}' points to '{legacy_module}' which does not \
                 exist on disk, and no catalog descriptor provides an alternative \
                 module path — lazy spawn would fail with \"MCP handshake FAILED\" \
                 (MD-3 harness finding, 2026-09-30). Move the plugin back, or fix \
                 the path, or remove the entry if the guild is v2-only."
            );
        }
    }
}
