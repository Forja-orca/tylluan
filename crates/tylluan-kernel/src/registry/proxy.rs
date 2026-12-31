//! # MCP Proxy
//!
//! Connects the TylluanNexus kernel to Python guild subprocesses using the
//! MCP protocol (JSON-RPC over stdio). Uses `rmcp` as an MCP **client** to
//! communicate with the child process, which runs as an MCP **server**.
//!
//! ## Flow
//!
//! ```text
//! IDE Client                  TylluanNexus Kernel                  Python Guild
//! ─────────── call_tool ───►  TylluanServer                        bash.py
//!                             │                                  (FastMCP server)
//!                             ▼                                  │
//!                             McpProxy                           │
//!                             │  uses Peer<RoleClient>           │
//!                             ├── list_all_tools() ──────────►   │
//!                             │◄── [bash_execute, ...] ──────    │
//!                             ├── call_tool(args) ───────────►   │
//!                             │◄── CallToolResult ───────────    │
//! ◄── CallToolResult ────────┘
//! ```

use crate::config::TimeoutsConfig;
use crate::registry::tools::enrich_tool;
use anyhow::{Context, Result};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, Tool, ContentBlock,
};
use rmcp::service::{Peer, RoleClient, RunningService, serve_client};
use rmcp::transport::child_process::TokioChildProcess;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex};
use tokio::time::timeout;
use tracing::{info, debug, error, warn};

/// A proxy connection to a single Python guild subprocess.
/// Holds the rmcp RunningService and provides list_tools/call_tool.
pub struct McpProxy {
    /// Name of the guild this proxy connects to
    guild_name: String,
    /// The rmcp running service (holds the event loop)
    service: RunningService<RoleClient, ()>,
    /// Tool call timeout in seconds
    tool_call_timeout: u64,
}

/// D-109: el stderr de un guild ya no se hereda (eso abría una consola visible en
/// Windows y, cuando el kernel no tiene consola, el error se perdía). Se escribe en
/// `data/logs/guilds/<guild>.err`, con **techo de tamaño**: un guild que muere y se
/// relanza en bucle no puede llenar el disco (review par de @hermes, T2830-b).
fn guild_stderr_sink(guild_name: &str) -> std::process::Stdio {
    const MAX_BYTES: u64 = 5 * 1024 * 1024;
    let dir = crate::config::data_dir().join("logs").join("guilds");
    if std::fs::create_dir_all(&dir).is_err() {
        return std::process::Stdio::null();
    }
    let safe: String = guild_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let path = dir.join(format!("{safe}.err"));
    // Techo: al pasar de 5 MiB se rota a `.err.1` (una sola generación; el detalle
    // interesa para el diagnóstico inmediato, no como histórico).
    if std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join(format!("{safe}.err.1")));
    }
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => std::process::Stdio::from(f),
        Err(_) => std::process::Stdio::null(),
    }
}

/// Extrae los **módulos de guild** que aparecen en una línea de comandos.
///
/// Soporta las dos formas que produce el spawn real:
/// - `python -m guilds.core.vision`  → `guilds.core.vision`
/// - una ruta `.../guilds/core/vision.py` → `guilds/core/vision.py`
///
/// Devuelve el módulo tal cual (sin normalizar), para que el llamador compare
/// segmentos completos.
fn modulos_de_guild(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Forma `-m guilds.a.b`
    for (i, _) in cmd.match_indices("guilds.") {
        let resto = &cmd[i + "guilds.".len()..];
        let modulo: String = resto
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
            .collect();
        if !modulo.is_empty() {
            out.push(format!("guilds.{modulo}"));
        }
    }
    // Forma de ruta `guilds/a/b.py` (con `\` o `/`)
    let norm = cmd.replace('\\', "/");
    for (i, _) in norm.match_indices("guilds/") {
        let resto = &norm[i + "guilds/".len()..];
        let ruta: String = resto
            .chars()
            .take_while(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')
            })
            .collect();
        if !ruta.is_empty() {
            out.push(format!("guilds/{ruta}"));
        }
    }
    out
}

/// ¿La línea de comandos corresponde a **este** guild, por nombre **exacto**?
///
/// Antes se decidía con `cmd_lower.contains(nombre)`, una **subcadena** sobre toda
/// la línea. Con `kill_abandoned_child` ejecutándose **al arrancar cada guild** y
/// con la `cmd()` ya legible (D-119), eso mataba guilds sanos por colisión de
/// subcadena: `code` ⊂ `code_analysis`/`code_graph`/`codebase_memory`/
/// `gmp-code-assist`, `search` ⊂ `websearch`/`deep_web_research`, `memory` ⊂
/// `codebase_memory`, `scheduler` ⊂ `cron_scheduler`, `git` ⊂ `GitKraken`,
/// `coloquio` ⊂ `coloquio_digest`. **11 pares reales**, señalados por el TL.
///
/// Ahora se compara el **último segmento del módulo** con el nombre del guild (o con
/// su variante con guiones bajos), nunca una subcadena.
pub(crate) fn cmd_matches_guild_exact(cmd: &str, guild_name: &str) -> bool {
    let objetivo = guild_name.to_lowercase();
    let objetivo_guion_bajo = objetivo.replace('-', "_");
    // Alias histórico: el módulo real es `guilds.core.scrapling_web` y el guild se
    // llama `scrapling`. Es una equivalencia declarada, no una coincidencia.
    let alias = if guild_name.eq_ignore_ascii_case("scrapling") {
        Some("scrapling_web".to_string())
    } else {
        None
    };

    for modulo in modulos_de_guild(cmd) {
        let normalizado = modulo.replace('\\', "/");
        // OJO: `rsplit` sobre '.' Y '/' a la vez devolvía `"py"` en la forma de ruta
        // (`guilds/core/vision.py`). Hay que quedarse con la hoja del camino y
        // quitarle la extensión ANTES de mirar puntos.
        let hoja = if normalizado.contains('/') {
            normalizado
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim_end_matches(".py")
        } else {
            normalizado.rsplit('.').next().unwrap_or("")
        };
        let ultimo = hoja.to_lowercase();
        if ultimo == objetivo || ultimo == objetivo_guion_bajo {
            return true;
        }
        if let Some(ref a) = alias
            && &ultimo == a
        {
            return true;
        }
    }
    false
}

impl McpProxy {
    /// La conexion con el proceso de la guild esta cerrada.
    pub fn is_closed(&self) -> bool {
        self.service.is_closed() || self.service.is_transport_closed()
    }

    /// Spawn a generic MCP process and establish MCP connection.
    ///
    /// This:
    /// 1. Launches the provided command as a child process
    /// 2. Connects via MCP stdio protocol (JSON-RPC)
    /// 3. Completes the MCP initialize handshake
    /// 4. Returns a proxy ready for list_tools/call_tool
    ///
    /// ANTI-ORPHAN: If the handshake fails, the child process is killed
    /// to prevent zombie processes consuming RAM on user hardware.
    pub async fn spawn(
        guild_name: &str,
        mut command: Command,
        timeouts: &TimeoutsConfig,
    ) -> Result<Self> {
        info!("⚙️  McpProxy: spawning '{}'...", guild_name);

        // T-DSH-106: un guild stdio no debe tener dos procesos vivos. Si un
        // proxy anterior se perdió sin pasar por shutdown() (timeout de
        // handshake, Arc::try_unwrap fallido en kill(), re-registro del guild),
        // su proceso queda huérfano y este spawn crearía un duplicado. Limpiar
        // antes de lanzar mantiene la relación 1 proxy ↔ 1 proceso.
        Self::kill_abandoned_child(guild_name);

        // Ensure stderr is piped so we can capture errors, and stdout/stdin for MCP
        info!("🔧 McpProxy: creating TokioChildProcess for '{}'...", guild_name);
        
        // Configure common pipes
        command
            .stdout(std::process::Stdio::piped())
            .stdin(std::process::Stdio::piped())
            .stderr(guild_stderr_sink(guild_name));

        // Windows: sin este flag cada spawn de un guild abre una CONSOLA VISIBLE.
        // Medido en vivo el 2026-11-05: dos guilds muriendo y relanzándose en cada
        // llamada (~30 s) inundaban la pantalla de terminales Python. Con
        // CREATE_NO_WINDOW el proceso corre igual pero sin ventana; el error se
        // conserva porque stderr va a un fichero (ver `guild_stderr_sink`).
        #[cfg(windows)]
        {
            // tokio::process::Command expone creation_flags de forma inherente.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        // Create TokioChildProcess - this internally MUST handle spawning
        let child_process = TokioChildProcess::new(command)
            .with_context(|| {
                error!("❌ TokioChildProcess::new() FAILED for guild '{}'", guild_name);
                format!("Failed to spawn guild '{guild_name}' subprocess.")
            })?;

        info!("🔧 McpProxy: TokioChildProcess created for '{}'", guild_name);

        // Connect as MCP client — this performs the initialize handshake
        let handler = ();
        info!("🔌 McpProxy: calling serve_client for '{}'...", guild_name);
        
        // ANTI-ORPHAN: We don't have the PID handle (rmcp hides it), 
        // so we must use a reactive cleanup if the handshake fails.
        let service = match timeout(
            Duration::from_secs(timeouts.handshake_secs),
            serve_client(handler, child_process)
        ).await {
            Ok(Ok(service)) => service,
            Ok(Err(e)) => {
                error!("❌ MCP handshake FAILED for guild '{}': {}. Cleaning up orphans...", guild_name, e);
                Self::kill_abandoned_child(guild_name);
                return Err(anyhow::anyhow!(
                    "MCP handshake failed with guild '{guild_name}': {e}. Is the server a valid MCP stdio server?"
                ));
            }
            Err(_) => {
                error!("❌ Handshake TIMEOUT for guild '{}'. Cleaning up orphans...", guild_name);
                Self::kill_abandoned_child(guild_name);
                return Err(anyhow::anyhow!(
                    "Handshake timeout after {}s with guild '{}'.",
                    timeouts.handshake_secs, guild_name
                ));
            }
        };

        let server_info = service.peer_info();
        info!(
            "✅ McpProxy: connected to '{}' (server: {} v{})",
            guild_name,
            server_info.as_ref().map(|i| i.server_info.name.as_str()).unwrap_or("?"),
            server_info.as_ref().map(|i| i.server_info.version.as_str()).unwrap_or("?")
        );

        if let Err(e) = crate::process_isolation::isolate_guild_process(guild_name, 20) {
            warn!("⚠️ Could not apply CPU isolation to '{}': {}", guild_name, e);
        }

        Ok(Self {
            guild_name: guild_name.to_string(),
            service,
            tool_call_timeout: timeouts.tool_call_secs,
        })
    }

    /// Decide whether a process snapshot is an orphan of `guild_name`.
    ///
    /// T-DSH-106: extraído de `kill_abandoned_child` para poder testearlo sin
    /// lanzar procesos. Antes, la rama "proceso Python de una sesión previa"
    /// sólo mataba procesos con <10 MB de RSS (`memory_kb < 10000`); los
    /// guilds de inferencia sanos (p.ej. `llama_backend`, ~80 MB) quedaban
    /// fuera y se acumulaban si su proxy se perdía. Ahora, si el comando
    /// corresponde **exactamente** al módulo `guilds.<...>.<name>`, se
    /// considera orfandad aunque tenga memoria alta.
    fn is_guild_orphan(
        cmd: &str,
        exe_name: &str,
        parent_is_self: bool,
        // D-120: ¿sigue vivo el padre de este proceso?
        parent_alive: bool,
        memory_kb: u64,
        guild_name: &str,
    ) -> bool {
        let cmd_lower = cmd.to_lowercase();
        let pattern_lower = guild_name.replace('-', "_").to_lowercase();
        // TL (revisión clase A, T2922): comparación EXACTA del módulo, no subcadena.
        // Se aplica a las DOS estrategias de abajo, no solo a la 2.
        if !cmd_matches_guild_exact(cmd, guild_name) {
            return false;
        }
        // Strategy 1: direct child of this kernel — any memory size.
        if parent_is_self {
            return true;
        }
        // Strategy 2: stale Python guild process from a previous session.
        // Low-memory stubs are killed as before; a process whose module path
        // matches the guild exactly is also an orphan even if it is a healthy
        // ~80 MB inference guild.
        if exe_name.to_lowercase().contains("python") {
            // T6462: los guilds externos (external_mcp) se lanzan por RUTA
            // (`guilds/dupguild.py`), no por modulo con puntos; sin la forma
            // con barras sus nietos huerfanos nunca se recogen (repro vivo
            // 2026-12-10: sobreviven a stop y a los respawns).
            let cmd_norm = cmd_lower.replace('\\', "/");
            let exact_module = cmd_norm.contains(&format!("guilds.core.{pattern_lower}"))
                || cmd_norm.contains(&format!("guilds.{pattern_lower}"))
                || cmd_norm.contains(&format!("guilds.{pattern_lower}."))
                || cmd_norm.contains(&format!("guilds/{pattern_lower}.py"));
            // D-120 (riesgo que señaló dsh en T2863 antes de que esto despierte):
            // el patrón medido de un guild sano es kernel -> python padre -> python
            // hijo con la MISMA línea de comandos. Sin esta guarda, `exact_module`
            // convertía a ese nieto sano en "huérfano" y el matador se lo llevaba.
            // La estrategia 2 es para procesos de una sesión anterior: si el padre
            // está vivo, no es de una sesión anterior.
            if parent_alive {
                return false;
            }
            return memory_kb < 10_000 || exact_module;
        }
        false
    }

    /// Reactive orphan cleanup: Find and kill any Python processes launched by this kernel
    /// that are associated with the guild name but failed to complete handshake.
    /// Enhanced to also clean stale processes from previous sessions.
    pub(crate) fn kill_abandoned_child(guild_name: &str) {
        let mut sys = sysinfo::System::new();
        // D-119: sin `ProcessRefreshKind::everything()` la `cmd()` llega vacía y
        // este anti-huérfano no mataba nada nunca (mismo fallo que el aislamiento).
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::everything(),
        );
        
        let self_pid = std::process::id();
        let mut killed_count = 0;

        for (pid, process) in sys.processes() {
            let cmd = process.cmd().iter()
                .map(|s| s.to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join(" ");
            let exe_name = process.exe().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let parent_is_self = process
                .parent()
                .map(|parent_pid| parent_pid.as_u32() == self_pid)
                .unwrap_or(false);
            let memory_kb = process.memory() / 1024;
            let parent_alive = process
                .parent()
                .map(|parent_pid| sys.process(parent_pid).is_some())
                .unwrap_or(false);
            if Self::is_guild_orphan(&cmd, &exe_name, parent_is_self, parent_alive, memory_kb, guild_name) {
                info!(
                    "🧹 [P0] Anti-Orphan: Killing PID {} (parent_is_kernel={}, {} KB) for '{}'",
                    pid, parent_is_self, memory_kb, guild_name
                );
                process.kill();
                killed_count += 1;
            }
        }
        
        if killed_count == 0 {
            debug!("🧹 [P0] Anti-Orphan: No orphan processes found for '{}'.", guild_name);
        } else {
            // NOTE(reaping): sysinfo.kill() sends SIGKILL/TerminateProcess but does NOT
            // reap (wait) the child handle. Full reaping requires access to the
            // tokio::process::Child handle owned by TokioChildProcess inside the rmcp
            // service. The service.cancel() call in shutdown() is expected to drop that
            // handle, triggering OS-level cleanup. This warn log documents the gap so it
            // is visible in production logs rather than silent.
            tracing::warn!("🧹 Anti-orphan killed {} process(es) for guild '{}' — OS handle reaping delegated to rmcp service drop", killed_count, guild_name);
        }
    }


    /// Get the MCP peer for sending requests to the guild.
    fn peer(&self) -> &Peer<RoleClient> {
        self.service.peer()
    }

    /// List all tools exposed by this guild.
    pub async fn list_tools(&self) -> Result<Vec<Tool>> {
        debug!("📋 McpProxy: listing tools from '{}'", self.guild_name);
        let tools = timeout(
            Duration::from_secs(self.tool_call_timeout),
            self.peer().list_all_tools()
        ).await
        .map_err(|_| anyhow::anyhow!("Timeout listing tools from guild '{}' after {}s", self.guild_name, self.tool_call_timeout))?
        .with_context(|| format!(
            "Failed to list tools from guild '{}'",
            self.guild_name
        ))?;

        info!(
            "📋 McpProxy: guild '{}' exposes {} tools",
            self.guild_name,
            tools.len()
        );

        // Enrich tools with Tylluan metadata before returning them
        let enriched_tools = tools.into_iter().map(enrich_tool).collect();
        
        Ok(enriched_tools)
    }

    /// Forward a tool call to this guild and return the result.
    pub async fn call_tool(&self, params: CallToolRequestParams) -> Result<CallToolResult> {
        debug!(
            "🔧 McpProxy: forwarding '{}' to guild '{}'",
            params.name, self.guild_name
        );
        
        let result = timeout(
            Duration::from_secs(self.tool_call_timeout),
            self.peer().call_tool(params.clone())
        ).await
        .map_err(|_| {
            error!("⏱️ Guild '{}' timed out after {}s for tool '{}'", self.guild_name, self.tool_call_timeout, params.name);
            anyhow::anyhow!(
                "Guild '{}' timeout: tool '{}' exceeded {}s limit. Guild may be overloaded or unresponsive. Try again or check guild status.",
                self.guild_name, params.name, self.tool_call_timeout
            )
        })
        .with_context(|| {
            error!("❌ Tool call '{}' failed in guild '{}'", params.name, self.guild_name);
            format!("Tool call '{}' failed in guild '{}'", params.name, self.guild_name)
        })?;

        result.map_err(|e| anyhow::anyhow!("Guild '{}' internal error: {:?}", self.guild_name, e))
    }

    /// Health check: verify guild is responsive.
    /// Returns Ok(true) if guild responds to a ping, Err otherwise.
    pub async fn health_check(&self) -> Result<bool> {
        let ping_params = CallToolRequestParams::new("ping");
        
        match timeout(
            Duration::from_secs(5),
            self.peer().call_tool(ping_params)
        ).await {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(e)) => {
                warn!("Guild '{}' health check failed: {}", self.guild_name, e);
                Err(anyhow::anyhow!("Guild '{}' is not responsive: {}", self.guild_name, e))
            }
            Err(_) => {
                warn!("Guild '{}' health check timed out", self.guild_name);
                Err(anyhow::anyhow!("Guild '{}' timed out during health check", self.guild_name))
            }
        }
    }

    /// Gracefully shut down the proxy and kill the child process.
    pub async fn shutdown(self) -> Result<()> {
        info!("🛑 McpProxy: shutting down guild '{}'", self.guild_name);
        let _ = self.service.cancel().await;
        Self::kill_abandoned_child(&self.guild_name);
        Ok(())
    }
}

/// Create an error CallToolResult for returning errors to the client.
pub fn error_result(message: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("❌ Error: {message}"))])
}

// ─── HTTP/SSE MCP CLIENT ──────────────────────────────────────────────────────

/// MCP client that communicates with a remote server over HTTP Streamable MCP
/// (POST /messages, JSON-RPC, with optional Mcp-Session-Id header).
pub struct HttpMcpProxy {
    client: reqwest::Client,
    /// Full endpoint URL (e.g. "https://mcp.example.com/messages")
    endpoint: String,
    guild_name: String,
    /// Returned by the server after initialize (2025-06-18 spec)
    session_id: Option<String>,
    tool_call_timeout: Duration,
    request_id: AtomicU32,
}

impl HttpMcpProxy {
    /// Connect to a remote MCP server, perform the initialize handshake,
    /// and return (proxy, discovered_tools).
    pub async fn connect(
        guild_name: &str,
        base_url: &str,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> Result<(Self, Vec<Tool>)> {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        use std::str::FromStr;

        let mut header_map = HeaderMap::new();
        header_map.insert("content-type", HeaderValue::from_static("application/json"));
        header_map.insert("accept", HeaderValue::from_static("application/json, text/event-stream"));
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (HeaderName::from_str(k), HeaderValue::from_str(v)) {
                header_map.insert(name, val);
            } else {
                warn!("⚠️ HTTP MCP '{}': skipping invalid header '{}'", guild_name, k);
            }
        }

        let tool_timeout = Duration::from_millis(timeout_ms);
        let client = reqwest::Client::builder()
            .default_headers(header_map)
            .timeout(tool_timeout * 3)
            // U02 (muro MCP): sin redirects — un 30x de un host de la lista
            // a otro host evadira el muro (TL T8445 hallazgo 2).
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Failed to build HTTP client for external MCP")?;

        // Normalize endpoint: append /messages if not already present
        // Enhanced for n8n: don't append if it contains mcp-server or mcp-session
        let endpoint = {
            let base = base_url.trim_end_matches('/');
            if base.ends_with("/messages") || base.ends_with("/mcp") || base.contains("/mcp-server/") {
                base.to_string()
            } else {
                format!("{base}/messages")
            }
        };

        let request_id = AtomicU32::new(1);

        // ── Initialize handshake ──
        info!("🌐 HttpMcpProxy: connecting to '{}' → {}", guild_name, endpoint);
        let init_id = request_id.fetch_add(1, Ordering::SeqCst);
        let init_body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialize",
            "id": init_id,
            "params": {
                "protocolVersion": "2024-11-05",
                "clientInfo": { "name": "tylluan-nexus", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "tools": {} }
            }
        });

        let init_resp = tokio::time::timeout(
            tool_timeout,
            client.post(&endpoint).json(&init_body).send(),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Initialize timeout for HTTP MCP '{guild_name}'"))??;

        let session_id = init_resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let is_sse = init_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.contains("text/event-stream"))
            .unwrap_or(false);

        let init_json: serde_json::Value = if is_sse {
            // Read first chunk and extract 'data: {JSON}'
            use futures_util::StreamExt;
            let mut stream = init_resp.bytes_stream();
            let mut first_event = String::new();
            // C-05: acumular hasta fin de evento con cota dura.
            while !first_event.contains("\n\n") {
                match stream.next().await {
                    Some(chunk_result) => {
                        let chunk = chunk_result.map_err(|e| anyhow::anyhow!("SSE stream error: {e}"))?;
                        if first_event.len() + chunk.len() > 16 * 1024 * 1024 {
                            return Err(anyhow::anyhow!("SSE init event exceeds 16 MiB for '{guild_name}'"));
                        }
                        first_event.push_str(&String::from_utf8_lossy(&chunk));
                    }
                    None => break,
                }
            }
            
            // Standard SSE format: data: {...}\n\n
            let json_str = first_event
                .lines()
                .find(|l| l.starts_with("data: "))
                .map(|l| &l[6..])
                .ok_or_else(|| anyhow::anyhow!("Missing 'data:' in SSE init response for '{guild_name}'. Raw: {first_event}"))?;
            
            serde_json::from_str(json_str).map_err(|e| {
                anyhow::anyhow!("SSE JSON parse error for '{guild_name}': {e} (raw: {json_str})")
            })?
        } else {
            // C-05: respuesta acotada por chunks (un guild comprometido
            // o un DNS secuestrado no puede OOMear el kernel).
            crate::security::limits::read_json_capped(init_resp, 16 * 1024 * 1024).await.map_err(|e| {
                anyhow::anyhow!("Initialize response parse error for '{guild_name}': {e}")
            })?
        };

        if let Some(err) = init_json.get("error") {
            return Err(anyhow::anyhow!(
                "MCP initialize error from '{guild_name}': {err}"
            ));
        }

        // ── Send initialized notification (no response expected) ──
        let notif_body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        let mut notif_req = client.post(&endpoint).json(&notif_body);
        if let Some(sid) = &session_id {
            notif_req = notif_req.header("mcp-session-id", sid);
        }
        let _ = notif_req.send().await;

        let proxy = Self {
            client,
            endpoint,
            guild_name: guild_name.to_string(),
            session_id,
            tool_call_timeout: tool_timeout,
            request_id,
        };

        // ── Discover tools ──
        let tools = proxy.list_tools().await?;
        info!("📦 HTTP guild '{}' connected: {} tools", guild_name, tools.len());

        Ok((proxy, tools))
    }

    /// Send a JSON-RPC request and return the `result` field.
    async fn jsonrpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let id = self.request_id.fetch_add(1, Ordering::SeqCst);
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "id": id,
            "params": params
        });

        let mut req = self.client.post(&self.endpoint).json(&body);
        if let Some(sid) = &self.session_id {
            req = req.header("mcp-session-id", sid);
        }

        let resp = tokio::time::timeout(self.tool_call_timeout, req.send())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Timeout calling '{}' on HTTP MCP '{}'",
                    method,
                    self.guild_name
                )
            })??;

        if !resp.status().is_success() {
            return Err(anyhow::anyhow!(
                "HTTP {} calling '{}' on '{}'",
                resp.status(),
                method,
                self.guild_name
            ));
        }

        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.contains("text/event-stream"))
            .unwrap_or(false);

        let json: serde_json::Value = if is_sse {
            use futures_util::StreamExt;
            let mut stream = resp.bytes_stream();
            let mut first_event = String::new();
            while !first_event.contains("\n\n") {
                match stream.next().await {
                    Some(chunk_result) => {
                        let chunk = chunk_result.map_err(|e| anyhow::anyhow!("SSE stream error during '{method}': {e}"))?;
                        if first_event.len() + chunk.len() > 16 * 1024 * 1024 {
                            return Err(anyhow::anyhow!("SSE event exceeds 16 MiB calling '{method}' on '{}'", self.guild_name));
                        }
                        first_event.push_str(&String::from_utf8_lossy(&chunk));
                    }
                    None => break,
                }
            }
            
            let json_str = first_event
                .lines()
                .find(|l| l.starts_with("data: "))
                .map(|l| &l[6..])
                .ok_or_else(|| anyhow::anyhow!("Missing 'data:' in SSE response for '{}' call to '{}'. Raw: {}", method, self.guild_name, first_event))?;
            
            serde_json::from_str(json_str).map_err(|e| {
                anyhow::anyhow!("SSE JSON parse error for '{}' call to '{}': {} (raw: {})", method, self.guild_name, e, json_str)
            })?
        } else {
            crate::security::limits::read_json_capped(resp, 16 * 1024 * 1024).await.map_err(|e| {
                anyhow::anyhow!(
                    "Response parse error calling '{}' on '{}': {}",
                    method,
                    self.guild_name,
                    e
                )
            })?
        };

        if let Some(err) = json.get("error") {
            return Err(anyhow::anyhow!(
                "MCP error calling '{}' on '{}': {}",
                method,
                self.guild_name,
                err
            ));
        }

        Ok(json["result"].clone())
    }

    pub async fn list_tools(&self) -> Result<Vec<Tool>> {
        let result = self.jsonrpc("tools/list", serde_json::json!({})).await?;
        let tools_val = result.get("tools").ok_or_else(|| {
            anyhow::anyhow!("tools/list response missing 'tools' for '{}'", self.guild_name)
        })?;
        serde_json::from_value::<Vec<Tool>>(tools_val.clone()).map_err(|e| {
            anyhow::anyhow!("Tool parse error for '{}': {}", self.guild_name, e)
        })
    }

    pub async fn call_tool(&self, params: CallToolRequestParams) -> Result<CallToolResult> {
        let result = self
            .jsonrpc(
                "tools/call",
                serde_json::json!({
                    "name": params.name,
                    "arguments": params.arguments.unwrap_or_default()
                }),
            )
            .await?;

        // Try direct deserialization first (handles camelCase isError etc.)
        if let Ok(r) = serde_json::from_value::<CallToolResult>(result.clone()) {
            return Ok(r);
        }

        // Fallback: manual construction
        let is_error = result
            .get("isError")
            .or_else(|| result.get("is_error"))
            .and_then(|v| v.as_bool());
        let content: Vec<ContentBlock> = result
            .get("content")
            .and_then(|c| serde_json::from_value(c.clone()).ok())
            .unwrap_or_else(|| vec![ContentBlock::text(result.to_string())]);

        Ok({ let mut __r = CallToolResult::success(content); __r.is_error = is_error; __r })
    }
}

// ─── CLASSIC SSE MCP CLIENT ──────────────────────────────────────────────────
//
// Classic SSE MCP lifecycle:
//   1. GET  {sse_url}  → persistent event stream (server sends JSON-RPC responses)
//   2. POST {post_url}?sessionId=XXX → send requests to the server
//
// This is fundamentally different from HTTP Streamable (request/response).
// A background task owns the stream; call_tool() uses a oneshot channel
// keyed by JSON-RPC id to correlate requests with responses.

/// Pending call registry: maps JSON-RPC request id → oneshot sender.
type PendingCalls = Arc<Mutex<HashMap<u32, oneshot::Sender<serde_json::Value>>>>;

pub struct SseMcpProxy {
    client: reqwest::Client,
    /// POST endpoint for sending requests (e.g. "http://host/messages")
    post_url: String,
    guild_name: String,
    /// Session id extracted from the SSE endpoint on connect
    session_id: String,
    tool_call_timeout: Duration,
    request_id: AtomicU32,
    /// In-flight calls waiting for a response event from the stream
    pending: PendingCalls,
    /// Shutdown signal for the background stream listener
    _shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl SseMcpProxy {
    /// Connect to a Classic SSE MCP server:
    ///   1. Open GET {sse_url} → receive the `endpoint` event with session URL
    ///   2. Perform initialize handshake via POST
    ///   3. Spawn background listener task
    ///   4. Return (proxy, discovered_tools)
    pub async fn connect(
        guild_name: &str,
        sse_url: &str,
        post_url: &str,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> Result<(Self, Vec<Tool>)> {
        use futures_util::StreamExt;
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        use std::str::FromStr;

        let tool_timeout = Duration::from_millis(timeout_ms);

        let validate_url = |url_str: &str| -> Result<()> {
            if let Ok(url) = reqwest::Url::parse(url_str)
                && url.scheme() == "http"
                    && let Some(host) = url.host_str()
                        && host != "127.0.0.1" && host != "localhost" && host != "::1" {
                            return Err(anyhow::anyhow!(
                                "Security violation: Cleartext transmission of sensitive information blocked for external host '{host}'. Use HTTPS instead."
                            ));
                        }
            Ok(())
        };
        validate_url(sse_url)?;
        validate_url(post_url)?;

        let mut header_map = HeaderMap::new();
        header_map.insert("accept", HeaderValue::from_static("text/event-stream"));
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (HeaderName::from_str(k), HeaderValue::from_str(v)) {
                header_map.insert(name, val);
            }
        }

        let client = reqwest::Client::builder()
            .default_headers(header_map.clone())
            .timeout(Duration::from_secs(300)) // long timeout for persistent stream
            // U02 (muro MCP): sin redirects (evision 30x del muro de salida)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Failed to build SSE HTTP client")?;

        info!("🔌 SseMcpProxy '{}': opening SSE stream → {}", guild_name, sse_url);

        // Open the SSE stream — server sends an `endpoint` event first
        let sse_resp = tokio::time::timeout(tool_timeout, client.get(sse_url).send())
            .await
            .map_err(|_| anyhow::anyhow!("SSE connect timeout for '{guild_name}'"))??;

        if !sse_resp.status().is_success() {
            return Err(anyhow::anyhow!(
                "SSE connect HTTP {} for '{}'", sse_resp.status(), guild_name
            ));
        }

        // Extract session_id from the first `endpoint` event
        // Format: event: endpoint\ndata: /messages?sessionId=XXXX\n\n
        let mut stream = sse_resp.bytes_stream();
        let mut accumulated = String::new();

        let session_id: String = {
            let parse_deadline = tokio::time::Instant::now() + tool_timeout;
            loop {
                if tokio::time::Instant::now() > parse_deadline {
                    return Err(anyhow::anyhow!(
                        "Timeout waiting for SSE endpoint event from '{guild_name}'"
                    ));
                }
                match stream.next().await {
                    Some(Ok(chunk)) => {
                        // C-05: el evento endpoint no puede crecer sin cota.
                        if accumulated.len() + chunk.len() > 64 * 1024 {
                            return Err(anyhow::anyhow!(
                                "SSE endpoint event exceeds 64 KiB for '{guild_name}'"
                            ));
                        }
                        accumulated.push_str(&String::from_utf8_lossy(&chunk));
                        if let Some(sid) = Self::extract_session_id(&accumulated) {
                            break sid;
                        }
                    }
                    Some(Err(e)) => return Err(anyhow::anyhow!("SSE stream error for '{guild_name}': {e}")),
                    None => return Err(anyhow::anyhow!("SSE stream closed before endpoint event for '{guild_name}'")),
                }
            }
        };

        info!("🔌 SseMcpProxy '{}': session_id = {}", guild_name, session_id);

        let pending: PendingCalls = Arc::new(Mutex::new(HashMap::new()));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        // Spawn the background listener — takes ownership of the SSE stream
        let pending_clone = pending.clone();
        let guild_name_clone = guild_name.to_string();
        let sse_url_clone = sse_url.to_string();
        let headers_clone = headers.clone();
        let timeout_ms_clone = timeout_ms;
        tokio::spawn(Self::stream_listener(
            guild_name_clone,
            sse_url_clone,
            headers_clone,
            timeout_ms_clone,
            pending_clone,
            shutdown_rx,
            accumulated, // pass buffered data already read
        ));

        // Build a client without the SSE Accept header for POST requests
        let mut post_header_map = reqwest::header::HeaderMap::new();
        post_header_map.insert("content-type", HeaderValue::from_static("application/json"));
        post_header_map.insert("accept", HeaderValue::from_static("application/json"));
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_str(k),
                HeaderValue::from_str(v),
            ) {
                post_header_map.insert(name, val);
            }
        }
        let post_client = reqwest::Client::builder()
            .default_headers(post_header_map)
            .timeout(tool_timeout * 3)
            // U02 (muro MCP): sin redirects
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Failed to build POST client for SSE MCP")?;

        let proxy = Self {
            client: post_client,
            post_url: post_url.to_string(),
            guild_name: guild_name.to_string(),
            session_id: session_id.clone(),
            tool_call_timeout: tool_timeout,
            request_id: AtomicU32::new(1),
            pending,
            _shutdown_tx: shutdown_tx,
        };

        // Initialize handshake
        let tools = proxy.handshake_and_list_tools().await?;
        info!("📦 SSE guild '{}' connected: {} tools", guild_name, tools.len());

        Ok((proxy, tools))
    }

    /// Parse SSE buffer for an `endpoint` event and extract the sessionId.
    fn extract_session_id(buf: &str) -> Option<String> {
        // SSE events are separated by blank lines.
        // We look for an event block containing "event: endpoint" and a "data:" line.
        let mut current_event_type = String::new();
        let mut current_data = String::new();

        for line in buf.lines() {
            if line.is_empty() {
                // End of event block
                if current_event_type == "endpoint" && !current_data.is_empty() {
                    // data may be "/messages?sessionId=XXX" or a full URL
                    if let Some(sid) = current_data
                        .split("sessionId=")
                        .nth(1)
                        .map(|s| s.split('&').next().unwrap_or(s).trim().to_string())
                        && !sid.is_empty() {
                            return Some(sid);
                        }
                }
                current_event_type.clear();
                current_data.clear();
            } else if let Some(val) = line.strip_prefix("event: ") {
                current_event_type = val.trim().to_string();
            } else if let Some(val) = line.strip_prefix("data: ") {
                current_data = val.trim().to_string();
            }
        }
        None
    }

    /// Background task: reads the SSE stream and dispatches responses to pending callers.
    /// Reconnects with exponential backoff if the stream drops.
    async fn stream_listener(
        guild_name: String,
        sse_url: String,
        headers: HashMap<String, String>,
        timeout_ms: u64,
        pending: PendingCalls,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
        buffered: String,
    ) {
        use futures_util::StreamExt;
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        use std::str::FromStr;

        let mut backoff_ms = 500u64;
        let mut last_event_id: Option<String> = None;

        // Process buffered data already read during connect
        Self::process_sse_buffer(&buffered, &pending, &mut last_event_id).await;

        loop {
            if *shutdown_rx.borrow() {
                info!("🛑 SSE listener '{}': shutdown signal received", guild_name);
                return;
            }

            let mut hdr_map = HeaderMap::new();
            hdr_map.insert("accept", HeaderValue::from_static("text/event-stream"));
            if let Some(ref id) = last_event_id
                && let Ok(val) = HeaderValue::from_str(id) {
                    hdr_map.insert("last-event-id", val);
                }
            for (k, v) in &headers {
                if let (Ok(name), Ok(val)) = (HeaderName::from_str(k), HeaderValue::from_str(v)) {
                    hdr_map.insert(name, val);
                }
            }

            let client = match reqwest::Client::builder()
                .default_headers(hdr_map)
                .timeout(Duration::from_secs(300))
                // U02 (muro MCP): sin redirects
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                Ok(c) => c,
                Err(e) => {
                    error!("SSE listener '{}': failed to build client: {}", guild_name, e);
                    return;
                }
            };

            debug!("SSE listener '{}': (re)connecting to {}", guild_name, sse_url);
            let resp = match tokio::time::timeout(
                Duration::from_millis(timeout_ms),
                client.get(&sse_url).send(),
            )
            .await
            {
                Ok(Ok(r)) if r.status().is_success() => r,
                Ok(Ok(r)) => {
                    warn!("SSE listener '{}': server returned {}", guild_name, r.status());
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(30_000);
                    continue;
                }
                Ok(Err(e)) => {
                    warn!("SSE listener '{}': connect error: {}", guild_name, e);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(30_000);
                    continue;
                }
                Err(_) => {
                    warn!("SSE listener '{}': connect timeout", guild_name);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(30_000);
                    continue;
                }
            };

            backoff_ms = 500; // reset on successful connect
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();

            loop {
                tokio::select! {
                    chunk = stream.next() => {
                        match chunk {
                            Some(Ok(bytes)) => {
                                // C-05: un evento SSE sin terminar no puede
                                // hacer crecer el buffer sin cota: se corta
                                // y se reconecta.
                                if buf.len() + bytes.len() > 16 * 1024 * 1024 {
                                    warn!("SSE listener '{}': event exceeds 16 MiB, reconnecting", guild_name);
                                    break;
                                }
                                buf.push_str(&String::from_utf8_lossy(&bytes));
                                Self::process_sse_buffer(&buf, &pending, &mut last_event_id).await;
                                // Keep only the last incomplete event in the buffer
                                if let Some(pos) = buf.rfind("\n\n") {
                                    buf.drain(..pos + 2);
                                }
                            }
                            Some(Err(e)) => {
                                warn!("SSE listener '{}': stream error: {}", guild_name, e);
                                break;
                            }
                            None => {
                                debug!("SSE listener '{}': stream ended, reconnecting", guild_name);
                                break;
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            info!("🛑 SSE listener '{}': shutdown", guild_name);
                            return;
                        }
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(30_000);
        }
    }

    /// Parse complete SSE events from `buf` and wake pending callers.
    async fn process_sse_buffer(
        buf: &str,
        pending: &PendingCalls,
        last_event_id: &mut Option<String>,
    ) {
        let mut event_type = String::new();
        let mut data = String::new();
        let mut id_seen: Option<String> = None;

        for line in buf.lines() {
            if line.is_empty() {
                // Complete event
                if !data.is_empty()
                    && let Ok(json) = serde_json::from_str::<serde_json::Value>(&data)
                        && let Some(id_val) = json.get("id").and_then(|v| v.as_u64()) {
                            let mut map = pending.lock().await;
                            if let Some(tx) = map.remove(&(id_val as u32)) {
                                let _ = tx.send(json);
                            }
                        }
                if let Some(id) = id_seen.take() {
                    *last_event_id = Some(id);
                }
                event_type.clear();
                data.clear();
            } else if let Some(val) = line.strip_prefix("id: ") {
                id_seen = Some(val.trim().to_string());
            } else if let Some(val) = line.strip_prefix("event: ") {
                event_type = val.trim().to_string();
            } else if let Some(val) = line.strip_prefix("data: ") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(val.trim());
            }
            let _ = event_type.as_str(); // suppress unused warning
        }
    }

    /// Reject cleartext HTTP to non-localhost hosts at call time AND return
    /// the parsed, validated `Url`, so callers post to the `Url` object instead
    /// of a re-formatted string. CodeQL rust/cleartext-transmission barrier:
    /// the sensitive query is appended via `query_pairs_mut`, never `format!`.
    /// Mirrors connect()'s validate_url but runs on every request.
    fn guard_cleartext_transmission(url: &str) -> Result<reqwest::Url> {
        let parsed = reqwest::Url::parse(url)
            .map_err(|e| anyhow::anyhow!("invalid URL '{url}': {e}"))?;
        if parsed.scheme() == "http"
            && let Some(host) = parsed.host_str()
                && host != "127.0.0.1" && host != "localhost" && host != "::1" {
                    return Err(anyhow::anyhow!(
                        "Security violation: Cleartext transmission of sensitive information \
                         blocked for external host '{host}'. Use HTTPS instead."
                    ));
                }
        Ok(parsed)
    }

    /// Session POST URL built the CodeQL-safe way: validated base `Url` from
    /// the guard plus `sessionId` appended as an encoded query pair. Both SSE
    /// POST sites (jsonrpc and the notifications/initialized fire-and-forget)
    /// use this; the cql22 tests fail if the guard call is removed.
    fn session_post_url(post_url: &str, session_id: &str) -> Result<reqwest::Url> {
        let mut url = Self::guard_cleartext_transmission(post_url)?;
        url.query_pairs_mut().append_pair("sessionId", session_id);
        Ok(url)
    }

    /// Send JSON-RPC request via POST and await the response from the SSE stream.
    async fn jsonrpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let id = self.request_id.fetch_add(1, Ordering::SeqCst);
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "id": id,
            "params": params
        });

        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().await;
            // C-03: llamadas en vuelo acotadas por guild SSE.
            if map.len() >= 256 {
                return Err(anyhow::anyhow!(
                    "too many in-flight calls on SSE guild '{}'", self.guild_name
                ));
            }
            map.insert(id, tx);
        }

        let post_url = Self::session_post_url(&self.post_url, &self.session_id)?;
        let send_result = tokio::time::timeout(
            self.tool_call_timeout,
            self.client.post(post_url).json(&body).send(),
        )
        .await;

        match send_result {
            Ok(Ok(resp)) if resp.status().is_success() => {}
            Ok(Ok(resp)) => {
                let mut map = self.pending.lock().await;
                map.remove(&id);
                return Err(anyhow::anyhow!(
                    "SSE POST HTTP {} for method '{}' on '{}'",
                    resp.status(), method, self.guild_name
                ));
            }
            Ok(Err(e)) => {
                let mut map = self.pending.lock().await;
                map.remove(&id);
                return Err(anyhow::anyhow!(
                    "SSE POST error for method '{}' on '{}': {}", method, self.guild_name, e
                ));
            }
            Err(_) => {
                let mut map = self.pending.lock().await;
                map.remove(&id);
                return Err(anyhow::anyhow!(
                    "SSE POST timeout for method '{}' on '{}'", method, self.guild_name
                ));
            }
        }

        // Wait for the response to arrive on the SSE stream
        let json = tokio::time::timeout(self.tool_call_timeout, rx)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "SSE response timeout for method '{}' on '{}'", method, self.guild_name
                )
            })?
            .map_err(|_| anyhow::anyhow!("SSE listener dropped before response for '{}'", self.guild_name))?;

        if let Some(err) = json.get("error") {
            let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("unknown");
            let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            let safe_msg: String = msg.chars().take(200).collect();
            return Err(anyhow::anyhow!(
                "MCP error {} calling '{}' on '{}': {}", code, method, self.guild_name, safe_msg
            ));
        }

        Ok(json["result"].clone())
    }

    async fn handshake_and_list_tools(&self) -> Result<Vec<Tool>> {
        // Initialize
        let _init = self.jsonrpc("initialize", serde_json::json!({
            "protocolVersion": "2024-11-05",
            "clientInfo": { "name": "tylluan-nexus", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "tools": {} }
        })).await?;

        // notifications/initialized (no response expected)
        // U19 + CodeQL barrier: same validated session URL as jsonrpc()
        // (guard returns the parsed Url; sessionId via query_pairs_mut).
        let notif_url = Self::session_post_url(&self.post_url, &self.session_id)?;
        let _ = self.client.post(notif_url)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {}
            }))
            .send()
            .await;

        self.list_tools().await
    }

    pub async fn list_tools(&self) -> Result<Vec<Tool>> {
        let result = self.jsonrpc("tools/list", serde_json::json!({})).await?;
        let tools_val = result.get("tools").ok_or_else(|| {
            anyhow::anyhow!("tools/list missing 'tools' for '{}'", self.guild_name)
        })?;
        serde_json::from_value::<Vec<Tool>>(tools_val.clone())
            .map_err(|e| anyhow::anyhow!("Tool parse error for '{}': {}", self.guild_name, e))
    }

    pub async fn call_tool(&self, params: CallToolRequestParams) -> Result<CallToolResult> {
        let result = self.jsonrpc(
            "tools/call",
            serde_json::json!({
                "name": params.name,
                "arguments": params.arguments.unwrap_or_default()
            }),
        ).await?;

        if let Ok(r) = serde_json::from_value::<CallToolResult>(result.clone()) {
            return Ok(r);
        }

        let is_error = result.get("isError").or_else(|| result.get("is_error")).and_then(|v| v.as_bool());
        let content: Vec<ContentBlock> = result
            .get("content")
            .and_then(|c| serde_json::from_value(c.clone()).ok())
            .unwrap_or_else(|| vec![ContentBlock::text(result.to_string())]);

        Ok({ let mut __r = CallToolResult::success(content); __r.is_error = is_error; __r })
    }

    /// Signal the background listener to stop.
    pub fn shutdown_signal(&self) {
        let _ = self._shutdown_tx.send(true);
    }
}

#[cfg(test)]
impl HttpMcpProxy {
    /// T-DSH-181 test support: an UNCONNECTED proxy good only for identity
    /// tests. Never dials the endpoint: `ProxyKind::shutdown` for Http is a
    /// no-op and the guarded-kill path never issues a request. Compiled only
    /// under `cfg(test)` — zero effect on production code.
    pub(crate) fn for_test(guild_name: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            endpoint: "http://127.0.0.1:9/messages".to_string(),
            guild_name: guild_name.to_string(),
            session_id: None,
            tool_call_timeout: std::time::Duration::from_millis(10),
            request_id: AtomicU32::new(1),
        }
    }
}

// ─── UNIFIED PROXY ────────────────────────────────────────────────────────────

/// Wraps either a stdio, HTTP Streamable, or Classic SSE MCP connection.
pub enum ProxyKind {
    Stdio(McpProxy),
    Http(HttpMcpProxy),
    Sse(SseMcpProxy),
}

impl ProxyKind {
    /// El proceso de la guild ya no responde (murio o cerro su tuberia). Los
    /// proxies HTTP/SSE no tienen proceso propio que vigilar.
    pub fn is_closed(&self) -> bool {
        match self {
            ProxyKind::Stdio(p) => p.is_closed(),
            ProxyKind::Http(_) | ProxyKind::Sse(_) => false,
        }
    }

    pub async fn list_tools(&self) -> Result<Vec<Tool>> {
        match self {
            ProxyKind::Stdio(p) => p.list_tools().await,
            ProxyKind::Http(p) => p.list_tools().await,
            ProxyKind::Sse(p) => p.list_tools().await,
        }
    }

    pub async fn call_tool(&self, params: CallToolRequestParams) -> Result<CallToolResult> {
        match self {
            ProxyKind::Stdio(p) => p.call_tool(params).await,
            ProxyKind::Http(p) => p.call_tool(params).await,
            ProxyKind::Sse(p) => p.call_tool(params).await,
        }
    }

    /// Graceful shutdown.
    pub async fn shutdown(self) -> Result<()> {
        match self {
            ProxyKind::Stdio(p) => p.shutdown().await,
            ProxyKind::Http(_) => Ok(()),
            ProxyKind::Sse(p) => {
                p.shutdown_signal();
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cql22_guard_rejects_cleartext_to_external_host() {
        // Si se debilita el guard (quita el chequeo de esquema/host), este test falla.
        assert!(SseMcpProxy::guard_cleartext_transmission("http://evil.example.com/messages?sessionId=abc").is_err());
        assert!(SseMcpProxy::guard_cleartext_transmission("http://169.254.169.254/latest").is_err());
        assert!(SseMcpProxy::guard_cleartext_transmission("http://10.0.0.5/x").is_err());
    }

    #[test]
    fn cql22_guard_allows_https_and_loopback_and_returns_parsed_url() {
        let u = SseMcpProxy::guard_cleartext_transmission("https://guild.example.com/messages").unwrap();
        assert_eq!(u.scheme(), "https");
        let u = SseMcpProxy::guard_cleartext_transmission("http://127.0.0.1:47004/messages").unwrap();
        assert_eq!(u.host_str(), Some("127.0.0.1"));
        let u = SseMcpProxy::guard_cleartext_transmission("http://localhost:9999/messages").unwrap();
        assert_eq!(u.host_str(), Some("localhost"));
        assert!(SseMcpProxy::guard_cleartext_transmission("not a url").is_err());
    }

    #[test]
    fn cql22_session_post_url_appends_session_via_query_pairs() {
        // sessionId como query pair (encoded), nunca en un format! tainted.
        let u = SseMcpProxy::session_post_url("https://guild.example.com/messages", "abc/1?x").unwrap();
        assert_eq!(u.as_str(), "https://guild.example.com/messages?sessionId=abc%2F1%3Fx");
        let u = SseMcpProxy::session_post_url("http://127.0.0.1:47004/messages", "s1").unwrap();
        assert_eq!(u.as_str(), "http://127.0.0.1:47004/messages?sessionId=s1");
        // MUTACION: si se quita la llamada al guard en session_post_url,
        // el http externo devolveria Ok y este assert falla.
        assert!(SseMcpProxy::session_post_url("http://evil.example.com/messages", "s1").is_err());
    }

    #[test]
    fn test_error_result() {
        let result = error_result("something went wrong");
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.content.len(), 1);
    }

    // T-DSH-106: el huérfano saneado de un guild de inferencia (~80 MB) debe
    // detectarse aunque su proxy se perdiera y ya no cuelgue del kernel.
    #[test]
    fn t_dsh_106_orphan_llama_backend_high_memory_is_reaped_even_if_reparented() {
        let cmd = r#""<raiz-repo>\.venv\Scripts\python.exe" -m guilds.core.llama_backend"#;
        assert!(
            McpProxy::is_guild_orphan(cmd, "python.exe", false, false, 80_000, "llama_backend"),
            "un proceso del módulo exacto guilds.core.llama_backend debe ser huérfano aunque tenga 80 MB"
        );
    }

    #[test]
    fn t_dsh_106_direct_child_still_reaped_regardless_of_memory() {
        let cmd = r#""<raiz-repo>\.venv\Scripts\python.exe" -m guilds.core.llama_backend"#;
        assert!(McpProxy::is_guild_orphan(cmd, "python.exe", true, false, 80_000, "llama_backend"));
    }

    #[test]
    fn t_dsh_106_other_guild_process_is_not_reaped() {
        let cmd = r#""<raiz-repo>\.venv\Scripts\python.exe" -m guilds.core.bash"#;
        assert!(!McpProxy::is_guild_orphan(cmd, "python.exe", false, false, 80_000, "llama_backend"));
        assert!(!McpProxy::is_guild_orphan(cmd, "python.exe", true, false, 80_000, "llama_backend"));
    }

    /// **TL, revisión clase A (T2922).** El matcher viejo decidía con una
    /// **subcadena** sobre toda la línea de comandos, y `kill_abandoned_child` se
    /// ejecuta **al arrancar cada guild**. Con la `cmd()` ya legible (D-119) eso
    /// mataba guilds sanos por colisión de nombre: **11 pares reales**.
    ///
    /// Este test recorre los 11 y exige que el nombre CORTO **no** case con la
    /// línea de comandos del guild LARGO.
    #[test]
    fn t2922_los_11_pares_reales_no_se_confunden_por_subcadena() {
        // (línea de comandos del guild que NO queremos matar, nombre corto que antes colisionaba)
        let pares: [(&str, &str); 11] = [
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.code_analysis"#, "code"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.code_graph"#, "code"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.code_reviewer"#, "code"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.scholars.plugins.codebase_memory"#, "code"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.builders.plugins.gmp_code_assist"#, "code"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.coloquio_digest"#, "coloquio"),
            (r#""C:\Program Files\GitKraken\GitKraken.exe""#, "git"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.scholars.plugins.codebase_memory"#, "memory"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.cron_scheduler"#, "scheduler"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.deep_web_research"#, "search"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.websearch"#, "search"),
        ];

        // Se llama a `is_guild_orphan`, NO al helper: lo que importa es la ruta real
        // (estrategia 1 = hijo directo del kernel, que es la que mata al arrancar).
        for (cmd, corto) in pares {
            assert!(
                !McpProxy::is_guild_orphan(cmd, "python.exe", true, true, 80_000, corto),
                "«{corto}» NO puede casar con la cmdline de otro guild: {cmd}"
            );
        }
    }

    /// Y el lado positivo: cada guild **sí** casa con su propia línea de comandos,
    /// con las formas reales (módulo `-m`, ruta con `.py`, guiones ↔ guiones bajos
    /// y el alias declarado de `scrapling`).
    #[test]
    fn t2922_cada_guild_casa_con_lo_suyo() {
        let casos: [(&str, &str); 7] = [
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.vision"#, "vision"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.code_graph"#, "code_graph"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.coloquio_digest"#, "coloquio_digest"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.watchers.plugins.system_metrics"#, "system_metrics"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.core.scrapling_web"#, "scrapling"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" -m guilds.builders.plugins.gmp_code_assist"#, "gmp-code-assist"),
            (r#""E:\tylluan\.venv\Scripts\python.exe" "E:\tylluan\guilds\core\vision.py""#, "vision"),
        ];
        for (cmd, guild) in casos {
            assert!(
                McpProxy::is_guild_orphan(cmd, "python.exe", true, true, 80_000, guild),
                "«{guild}» tiene que casar con su propia cmdline: {cmd}"
            );
        }
    }

    /// D-120 (riesgo que señaló dsh en T2863): el nieto NORMAL de un guild sano
    /// tiene la misma línea de comandos que su padre. Con la cmd ya cargada
    /// (D-119) y sin esta guarda, `exact_module` lo declaraba huérfano y el matador
    /// de huérfanos se lo llevaba por delante, matando un árbol sano.
    #[test]
    fn d120_el_nieto_sano_con_padre_vivo_no_es_huerfano() {
        let cmd = r#""<raiz-repo>\.venv\Scripts\python.exe" -m guilds.core.vision"#;
        // nieto con el padre VIVO: es el patrón normal, no un huérfano
        assert!(
            !McpProxy::is_guild_orphan(cmd, "python.exe", false, true, 80_000, "vision"),
            "un nieto con el padre vivo no puede ser huérfano"
        );
        // el mismo proceso con el padre muerto: ahí sí
        assert!(
            McpProxy::is_guild_orphan(cmd, "python.exe", false, false, 80_000, "vision"),
            "con el padre muerto sí debe recogerse"
        );
        // el hijo directo del kernel se sigue recogiendo siempre (estrategia 1)
        assert!(
            McpProxy::is_guild_orphan(cmd, "python.exe", true, true, 80_000, "vision"),
            "el hijo directo se recoge aunque su padre (el kernel) esté vivo"
        );
    }

    #[test]
    fn t_dsh_106_low_memory_stale_stub_still_reaped() {
        let cmd = r#""python" -m guilds.scholars.plugins.memory"#;
        assert!(McpProxy::is_guild_orphan(cmd, "python.exe", false, false, 2_000, "memory"));
    }

    /// T6462-deep2 (repro vivo 2026-12-10, kernel propio 47111, variante B):
    /// un nieto de un guild EXTERNO lanzado por ruta (`guilds/dupguild.py
    /// --child`) con el padre muerto debe recogerse aunque tenga memoria alta.
    /// En main la forma ruta se le escapa a `exact_module` (solo mira puntos)
    /// y el huerfano sobrevive a stop y a los respawns (procs finales=2).
    /// La guarda D-120 (padre vivo => no huerfano) se mantiene.
    #[test]
    fn t6462_huerfano_ruta_externa_padre_muerto_se_recoge() {
        let cmd_bs = r#""python.exe" "C:\otro-proyecto\guilds\dupguild.py" --child"#;
        let cmd_fw = r#""python.exe" "C:/otro-proyecto/guilds/dupguild.py" --child"#;
        for cmd in [cmd_bs, cmd_fw] {
            assert!(
                McpProxy::is_guild_orphan(cmd, "python.exe", false, false, 80_000, "dupguild"),
                "huerfano con cmdline de ruta (guilds/dupguild.py) y padre muerto debe recogerse: {cmd}"
            );
            assert!(
                !McpProxy::is_guild_orphan(cmd, "python.exe", false, true, 80_000, "dupguild"),
                "nieto con el padre vivo no puede ser huerfano (guarda D-120): {cmd}"
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod guild_muerta_tests {
    use super::{McpProxy, ProxyKind};
    use rmcp::ServiceExt;

    struct Falso;
    impl rmcp::ServerHandler for Falso {}

    async fn conectado() -> (ProxyKind, tokio::task::JoinHandle<()>) {
        let (aqui, alli) = tokio::io::duplex(4096);
        let servidor = tokio::spawn(async move {
            let s = Falso.serve(alli).await.expect("servidor falso");
            let _ = s.waiting().await;
        });
        let service = ().serve(aqui).await.expect("cliente");
        let proxy = McpProxy { guild_name: "falso".into(), service, tool_call_timeout: 5 };
        (ProxyKind::Stdio(proxy), servidor)
    }

    async fn esperar_cierre(proxy: &ProxyKind) -> bool {
        for _ in 0..100 {
            if proxy.is_closed() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }

    /// Un proxy cuyo otro extremo ya desaparecio.
    pub(crate) async fn proxy_caido() -> ProxyKind {
        let (proxy, servidor) = conectado().await;
        servidor.abort();
        assert!(esperar_cierre(&proxy).await, "el proxy sigue dandose por vivo");
        proxy
    }

    #[tokio::test]
    async fn un_extremo_caido_marca_el_proxy_como_cerrado() {
        let (proxy, _servidor) = conectado().await;
        assert!(!proxy.is_closed(), "recien conectado no esta cerrado");
        assert!(proxy_caido().await.is_closed());
    }
}
