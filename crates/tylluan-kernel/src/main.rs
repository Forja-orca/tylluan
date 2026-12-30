//! # TylluanNexus Kernel
//!
//! Sovereign Agentic MCP Hub — the Rust microkernel that powers TylluanMCP v3.

mod setup;

use tylluan_kernel::config::{TylluanConfig, load_guild_config};
use tylluan_kernel::transport::server::TylluanServer;
use tylluan_kernel::transport;
use tylluan_kernel::transport::http::instance::{parse_pid_file, pid_file_body};
use tylluan_kernel::registry::{guild_process::GuildRegistry, guild_list::LAZY_GUILDS, lifecycle, service_manager::ServiceManager, actor::RegistryActor};
use tylluan_kernel::memory::{hybrid::HybridMemory, silva::SilvaDB, mailbox::Mailbox, coloquio::ColoquioDb, consensus::ConsensusEngine, agent_profile::AgentProfileStore, agent_memory::AgentMemoryManager};
use tylluan_kernel::memory::agent_nodes::AgentNodeRouter;
use tylluan_kernel::memory::silva::nodes::build_contextual_text;
use tylluan_kernel::router::{matcher::GuildMatcher, catalog::builtin_catalog, embeddings::{EmbeddingEngine, RerankEngine, SparseEngine, EngineLoadOutcome, await_engine_load, apply_onnx_thread_cap, dense_model_cached}};
use tylluan_kernel::doctor::Doctor;
use tylluan_kernel::guard::GuardedTask;
use tylluan_kernel::curriculum::CurriculumLearner;
use tylluan_kernel::hormones::HormoneSystem;
use std::sync::Mutex;

use rmcp::transport::io;
use rmcp::ServiceExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{info, error, warn, debug};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;
use std::time::Duration;

/// Initializes the tracing subscriber (file + stderr/stdout layers depending on
/// stdio-transport mode) and returns whether the kernel is running in `--stdio` mode.
fn init_logging(args: &[String]) -> bool {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    // Always initialize logging - keep stderr clean for human readability
    // D-4: rotación por tamaño. `kernel.log` había llegado a 1,3 GB sin límite.
    // La configuración se lee best-effort aquí (init_logging corre antes de la
    // carga principal): sin fichero o con error, se usan los defaults seguros.
    let logging = tylluan_kernel::config::TylluanConfig::load()
        .map(|c| c.logging)
        .unwrap_or_default();
    // AISLAMIENTO: con carpeta de datos propia los logs viven dentro de
    // ella; sin ella, el histórico `./logs`.
    let logs_dir = tylluan_kernel::config::prepare_logs_dir();
    let log_writer = tylluan_kernel::logging::RotatingFileWriter::open(
        &logs_dir,
        "kernel.log",
        logging.max_file_size_bytes(),
        logging.max_files,
    )
    .or_else(|first_err| {
        let fallback = format!("kernel_{}.log", std::process::id());
        // El fallback tampoco sale de la carpeta propia si la hay.
        let fallback_dir = tylluan_kernel::config::explicit_data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        eprintln!("WARN: cannot open {}/kernel.log ({first_err}); falling back to {}/{fallback}", logs_dir.display(), fallback_dir.display());
        tylluan_kernel::logging::RotatingFileWriter::open(
            &fallback_dir,
            &fallback,
            logging.max_file_size_bytes(),
            logging.max_files,
        )
    })
    .unwrap_or_else(|e| {
        eprintln!("FATAL: cannot create any log file: {e}");
        std::process::exit(1);
    });

    // Final Fix for ANSI/JSON-RPC corruption.
    // In stdio mode, we MUST redirect all logs to stderr so stdout remains pure JSON.
    let is_stdio = args.contains(&"--stdio".to_string());
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::sync::Mutex::new(log_writer))
        .with_ansi(false);

    if is_stdio {
        let stderr_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(false);
        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(stderr_layer)
            .init();
    } else {
        let stdout_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stdout)
            .with_ansi(true);
        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(stdout_layer)
            .init();
    }

    #[cfg(target_os = "windows")]
    setup::setup_windows_job_object();

    // Use eprintln for the startup message in stdio mode to stay off stdout
    if is_stdio {
        eprintln!("INFO: TylluanNexus kernel started (stdio mode)");
    } else {
        info!("TylluanNexus kernel started (headless mode) - logs written to {}/kernel.log", tylluan_kernel::config::logs_dir().display());
    }

    is_stdio
}

/// Handles one-shot maintenance CLI commands (`--export`, `--import`,
/// `--download-models`) that exit immediately without starting the kernel.
/// Returns `Ok(true)` if a maintenance command was handled (caller should exit).
async fn handle_maintenance_commands(args: &[String]) -> anyhow::Result<bool> {
    if args.contains(&"--export".to_string()) {
        let output = setup::get_cli_arg(args, "--export")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("tylluan-sovereign-state.tar.gz"));

        let config = tylluan_kernel::config::TylluanConfig::load()?;
        let data_dir = PathBuf::from(&config.memory.db_path).parent().unwrap_or(Path::new("data")).to_path_buf();
        let config_dir = PathBuf::from("config");
        let models_dir = PathBuf::from("models");
        let venv_dir = PathBuf::from(".venv");

        let venv_arg = if venv_dir.exists() { Some(venv_dir.as_path()) } else { None };

        tylluan_kernel::maintenance::export_state(&output, &data_dir, &config_dir, &models_dir, venv_arg)?;
        return Ok(true);
    }

    if args.contains(&"--import".to_string()) {
        let input = setup::get_cli_arg(args, "--import")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("Usage: --import <file.tar.gz>"))?;

        tylluan_kernel::maintenance::import_state(&input, Path::new("."))?;
        return Ok(true);
    }

    // Download missing models command
    if args.contains(&"--download-models".to_string()) {
        info!("📥 Downloading missing AI models...");
        // DIR-CATALOGO-DESCARGA (TL T3913): la misma raíz que publica
        // `/api/v1/models` y que se exporta a los guilds. Antes esto era
        // `PathBuf::from("models")` (relativa al cwd), así que con
        // TYLLUAN_MODELS_DIR puesto el comando miraba otra carpeta.
        let models_dir = tylluan_kernel::models::models_root();
        let downloader = tylluan_kernel::maintenance::ModelDownloader::new();
        match downloader.download_missing(&models_dir).await {
            Ok(downloaded) => {
                if !downloaded.is_empty() {
                    info!("✅ Downloaded models: {:?}", downloaded);
                } else if tylluan_kernel::maintenance::get_model_registry(&models_dir).is_empty() {
                    // Honestidad: "no hay nada que descargar" no es lo mismo
                    // que "todo estaba puesto".
                    info!(
                        "El manifiesto de {} no declara descargas. Copia los ficheros ahí o \
                         declara un bloque `download` en el model.json del modelo.",
                        models_dir.display()
                    );
                } else {
                    info!("✅ All declared models already present.");
                }
            }
            Err(e) => {
                error!("❌ Model download failed: {}", e);
            }
        }
        return Ok(true);
    }

    Ok(false)
}

/// Anti-Orphan Protection, for non-technical users ("huérfanos de la informática"):
/// 1. Write PID file so we can detect stale kernels
/// 2. Kill any orphan Python guild processes from previous crashed sessions
///
/// Also runs P4 garbage collection of residual data from previous sessions/stress tests.
/// Single owner of PID-file directory resolution — used identically at boot
/// (anti_orphan_protection_and_gc) and at shutdown, so a test instance's
/// cleanup always targets the exact directory its own boot used.
///
/// Real incident (2026-09-19), RECURRED (2026-09-20 and 2026-10-11):
/// isolated instances kept killing the live production kernel. 27e2141 scoped
/// the PID file to TYLLUAN_DATA_DIR when set; the 09-20 recurrence added the
/// port-scoped dir for non-default --port. Both failed whenever an operator
/// launched without either var (2026-10-11: `--config test.toml` + no --port
/// shared prod's `./data`), and the 10-11 incident also showed a plain
/// `--version` invocation reaching the PID-file logic at all. This version
/// (1) runs only for server-booting invocations (S0), and (2) is fail-closed
/// on peers: a live sibling kernel is killed only when its listening port
/// equals ours, never when the port is undeterminable (S1/S2), typed as
/// [`PeerDecision`].
fn resolve_pid_data_dir(port_override: Option<u16>) -> PathBuf {
    if let Ok(dir) = std::env::var("TYLLUAN_DATA_DIR") {
        return PathBuf::from(dir);
    }
    match port_override {
        Some(port) if port != 47004 => PathBuf::from(format!("./data-port-{port}")),
        _ => PathBuf::from("./data"),
    }
}

/// How to treat the kernel referenced by a pre-existing PID file.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum PeerDecision {
    /// File missing, unreadable, empty, or garbage → nothing to do.
    NoFile,
    /// PID dead or alive-but-not-a-kernel → stale, run orphan cleanup.
    Stale,
    /// Live OTHER kernel with a different port → do NOT touch it or the file.
    OtherPort,
    /// Live OTHER kernel whose port we cannot determine → do NOT touch it or
    /// the file (fail-closed: unknown must not kill).
    UnknownPeer,
    /// Live kernel whose port equals ours → previous crashed instance of our
    /// own port, safe to kill (legacy behavior).
    SamePort,
}

/// Does a live process have a kernel HTTP port, and what is it?
///
/// `sysinfo` does not expose a TCP table, so use the OS listing tool:
/// `netstat -ano` on Windows, `ss -tlnp` on unix when available. Returns
/// `None` when the process is not listening on any TCP port, when the port
/// cannot be attributed (common when netstat lacks parseable columns) —
/// callers must treat `None` as fail-closed (S1).
fn peer_listen_port(pid: u32) -> Option<u16> {
    if pid == 0 {
        return None;
    }
    let output = if cfg!(target_os = "windows") {
        std::process::Command::new("netstat")
            .args(["-ano", "-p", "TCP"])
            .output()
            .ok()? // netstat missing/nonzero exit → cannot determine
    } else {
        // `ss` may not exist on some unix; try `netstat` fallback there too.
        std::process::Command::new("ss")
            .args(["-tlnp"])
            .output()
            .ok()
            .or_else(|| {
                std::process::Command::new("netstat")
                    .args(["-tlnp"])
                    .output()
                    .ok()
            })?
    };
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_listen_port_from_listing(&text, pid)
}

/// Extract the first listening-on-127.0.0.1-or-any port owned by `pid` from
/// pre-formatted `netstat -ano` / `ss -tlnp` output (tests feed synthetic text).
fn parse_listen_port_from_listing(text: &str, pid: u32) -> Option<u16> {
    let pid = pid.to_string();
    for line in text.lines() {
        let lower = line.to_lowercase();
        // Listen-state markers common to netstat(-ano) and ss(-tlnp).
        if !(lower.contains("listen") || lower.contains("listenin")) {
            continue;
        }
        // The PID is the LAST token on both tools' output lines.
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.is_empty() || *toks.last()? != pid.as_str() {
            continue;
        }
        // netstat: `[::]:8080` / `127.0.0.1:47004` in the 'Local Address' col;
        // ss uses `*:47004` / `127.0.0.1:47004` too. Take the LAST token that
        // looks like `addr:port` and parse the port strictly.
        for tok in toks.iter().rev() {
            if let Some((_addr, port)) = tok.rsplit_once(':')
                && let Ok(p) = port.parse::<u16>()
                && p != 0
            {
                return Some(p);
            }
        }
    }
    None
}

/// Live sybl kernel probe: PID exists AND its executable looks like a kernel.
fn process_is_kernel_alive(pid: u32) -> bool {
    // D-94: one implementation, shared with the HTTP instance bookkeeping.
    tylluan_kernel::transport::http::instance::process_is_kernel_alive(pid)
}

/// Decide how to treat the kernel behind the PID file given our effective
/// port. Real-world effects are injected so the full decision table can be
/// unit-tested without spawning or touching real processes:
/// - `read_pid` returns the PID-file contents (None = missing/empty/garbage handling stays upstream)
/// - `peer_alive` reports whether the PID exists and is a tylluan-nexus process
/// - `peer_port` reports the peer's listening TCP port (None = alive but undeterminable)
fn decide_pid_action(
    my_port: Option<u16>,
    read_pid: impl Fn() -> Option<String>,
    peer_alive: impl Fn(u32) -> bool,
    peer_port: impl Fn(u32) -> Option<u16>,
) -> (PeerDecision, Option<u32>) {
    let Some(old_pid_str) = read_pid() else {
        return (PeerDecision::NoFile, None); // missing / unreadable / empty
    };
    // D192: el PID file puede traer la instancia en la segunda línea. Parsearlo
    // con `parse::<u32>()` sobre todo el texto lo convertiría en basura y este
    // guard concluiría "no hay fichero", sobrescribiendo el PID de un hermano
    // vivo (el incidente del 2026-10-11 otra vez).
    let Some((old_pid, _declared_instance)) = parse_pid_file(&old_pid_str) else {
        return (PeerDecision::NoFile, None); // garbage → nothing sane to act on
    };
    if !peer_alive(old_pid) {
        return (PeerDecision::Stale, Some(old_pid)); // dead PID → real stale
    }
    // Live sibling kernel. Fail-closed: only kill when we are SURE it is
    // "our port left behind by a crash", i.e. its port == ours.
    match (my_port, peer_port(old_pid)) {
        (Some(mine), Some(theirs)) if mine == theirs => (PeerDecision::SamePort, Some(old_pid)),
        (Some(_), Some(_)) => (PeerDecision::OtherPort, None),
        (Some(_), None) => (PeerDecision::UnknownPeer, None), // fail-closed
        (None, _) => (PeerDecision::UnknownPeer, None),       // our own port unknown → don't risk it
    }
}

/// Text for invocations that only ask for information (`--version`/`-V`,
/// `--help`/`-h`). These must print and exit BEFORE logging, config loading or
/// any kernel startup: `invocations_boot_server` only protects the PID file,
/// it does not stop the process from booting a whole kernel afterwards.
fn early_info_output(args: &[String]) -> Option<String> {
    let name = env!("CARGO_BIN_NAME");
    if args.iter().skip(1).any(|a| a == "--version" || a == "-V") {
        return Some(format!("{name} {}", env!("CARGO_PKG_VERSION")));
    }
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        return Some(format!(
            "{name} {}

USAGE:
  {name} [--config <file>] [--token <token>] [--port <port>]
  {name} --stdio
  {name} --export [file.tar.gz] | --import <file.tar.gz> | --download-models
  {name} --version | --help

With no arguments the kernel boots (see tylluan.toml). Use `tylluan start` for the managed CLI.",
            env!("CARGO_PKG_VERSION")
        ));
    }
    None
}

/// S0: should this invocation be treated as a server boot for anti-orphan
/// purposes? Help/version/maintenance/stdio invocations never bind the port,
/// so they must never touch the PID file or kill anything (incident of
/// 2026-10-11: a bare `--version` from prod's CWD killed the live kernel).
fn invocations_boot_server(args: &[String]) -> bool {
    if args.len() <= 1 {
        return true; // bare `tylluan-nexus` → boot
    }
    if args.iter().any(|a| a == "--version" || a == "--help" || a == "-h" || a == "-V"
        || a == "--export" || a == "--import" || a == "--download-models"
        || a == "--stdio") {
        return false;
    }
    true
}

fn anti_orphan_protection_and_gc(args: &[String], effective_port: Option<u16>) {
    // S0: only server-booting invocations may touch PID files / kill peers.
    if !invocations_boot_server(args) {
        info!("🧹 Non-server invocation (--version/--help/maintenance/stdio): skipping anti-orphan entirely");
        return;
    }
    let port_override = args.iter().position(|r| r == "--port")
        .and_then(|pos| args.get(pos + 1))
        .and_then(|p| p.parse::<u16>().ok());
    let data_dir = resolve_pid_data_dir(port_override.or(effective_port));
    let pid_file = data_dir.join("tylluan-nexus.pid");
    // D5012 (H-HER-AB-05, T5266): este es el PRIMER sitio que crea el DATA_DIR al arrancar, asi que
    // el cierre va aqui (mas abajo el directorio ya existiria y no se toca). Si es nuevo nace
    // cerrado y heredable: las bases que se crean dentro heredan el cierre, no la ACL del padre.
    if let Err(e) = tylluan_kernel::config::ensure_private_data_dir(&data_dir) {
        tracing::warn!("DATA_DIR {}: {e}", data_dir.display());
    }

    // S1/S2: decide what to do with any pre-existing PID file BEFORE writing.
    let pid_file_for_decide = pid_file.clone();
    let (decision, stale_pid) = decide_pid_action(
        effective_port,
        move || std::fs::read_to_string(&pid_file_for_decide).ok().filter(|s| !s.trim().is_empty()),
        process_is_kernel_alive,
        peer_listen_port,
    );
    match (decision, stale_pid) {
        (PeerDecision::Stale, Some(old)) | (PeerDecision::SamePort, Some(old)) => {
            info!("🧹 PID file for our own port is stale/crashed (PID {}). Cleaning up orphan processes...", old);
            tylluan_kernel::cleanup::cleanup_orphan_guilds(old);
        }
        (PeerDecision::OtherPort, _) => {
            warn!("🛡️ PID file {} belongs to a LIVE kernel listening on a DIFFERENT port — not touching it, not overwriting (fail-closed anti-orphan; use the launcher / TYLLUAN_DATA_DIR for test instances)", pid_file.display());
        }
        (PeerDecision::UnknownPeer, _) => {
            warn!("🛡️ PID file {} belongs to a LIVE tylluan-nexus whose listening port could not be determined — not touching it (fail-closed anti-orphan)", pid_file.display());
        }
        (PeerDecision::NoFile, _) | (PeerDecision::Stale, None) | (PeerDecision::SamePort, None) => {}
    }

    // S2: write our own PID only when the file is not owned by a live sibling.
    let may_write = matches!(decision, PeerDecision::NoFile | PeerDecision::Stale | PeerDecision::SamePort);
    if may_write {
        // T4391/C-17: el PID file dice A QUÉ INSTANCIA pertenece, para que `stop`
        // no pare el kernel equivocado cuando hay varias en la misma máquina.
        // Formato: primera línea el PID (compat con lectores antiguos), luego
        // `instance=<nombre>`.
        // Solo se declara instancia si alguien la dijo (el CLI la exporta). Un
        // kernel arrancado a mano escribe el formato antiguo: no afirmamos
        // `default` sobre un DATA_DIR que puede ser el de otra instancia.
        let instancia = std::env::var("TYLLUAN_INSTANCE").ok();
        let _ = std::fs::write(
            &pid_file,
            pid_file_body(std::process::id(), instancia.as_deref()),
        );
    }

    tylluan_kernel::cleanup::cleanup_residual_data();
}

/// Detects low-memory environments (< 2 GB total RAM) via sysinfo when not
/// already explicitly configured, so timeouts can be reduced downstream.
fn detect_low_memory_mode(configured: bool) -> bool {
    if configured {
        return true;
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let total_mem = sys.total_memory();
    if total_mem > 0 {
        let total_gb = total_mem as f64 / (1024.0 * 1024.0 * 1024.0);
        if total_gb < 2.0 {
            warn!("⚠️ RAM baja detectada: {:.1} GB. Timeouts reducidos al 50%.", total_gb);
            return true;
        }
    }
    false
}

/// Refuses to boot with an insecure LAN-exposed, unauthenticated configuration.
/// See briefing 003 + memory/security_invariant_bind.md.
fn enforce_security_guard(config: &TylluanConfig, cli_token: &Option<String>) {
    let host = config.nexus.host.as_str();
    let lan_exposed = host == "0.0.0.0" || host == "::" || host == "[::]";
    let no_token = cli_token.as_ref().is_none_or(|t| t.is_empty())
        && std::env::var("TYLLUAN_TOKEN").ok().filter(|s| !s.is_empty()).is_none();
    let has_override = std::env::var("TYLLUAN_ALLOW_INSECURE").ok().as_deref() == Some("1");

    if lan_exposed && config.nexus.dev_mode && no_token && !has_override {
        eprintln!();
        eprintln!("⛔ INSECURE CONFIG REFUSED");
        eprintln!("   host = \"{host}\"  →  exposes the kernel on every network interface");
        eprintln!("   dev_mode = true   →  bearer auth is disabled");
        eprintln!("   TYLLUAN_TOKEN env   →  not set");
        eprintln!();
        eprintln!("   Combined, this is unauthenticated remote code execution on your LAN/WiFi.");
        eprintln!();
        eprintln!("   Choose ONE:");
        eprintln!("     (a) Edit tylluan.toml: host = \"127.0.0.1\"   (recommended)");
        eprintln!("     (b) Set env TYLLUAN_TOKEN=<strong-token> AND set dev_mode = false");
        eprintln!("     (c) Set env TYLLUAN_ALLOW_INSECURE=1         (you accept the risk)");
        eprintln!();
        std::process::exit(1);
    }

    if lan_exposed && (config.nexus.dev_mode || no_token) && has_override {
        warn!("⚠️ TYLLUAN_ALLOW_INSECURE=1 set — kernel running LAN-exposed without auth. You accepted the risk.");
    }

    // SEG-PUENTE (T6527-A): el portproxy WSL escucha en 0.0.0.0 (tunnel/mod.rs),
    // así que un bridge activo con dev_mode o sin token es el mismo RCE de LAN
    // que host="0.0.0.0". Con [tunnel] enabled=false no cambia nada (prod actual).
    {
        use tylluan_kernel::security::guard::{tunnel_guard_decision, BootGuard};
        match tunnel_guard_decision(&config.tunnel, config.nexus.dev_mode, no_token, has_override) {
            BootGuard::Allow => {}
            BootGuard::Warn => warn!(
                "⚠️ TYLLUAN_ALLOW_INSECURE=1 set — WSL bridge portproxy (0.0.0.0:{}) active without auth. You accepted the risk.",
                config.tunnel.wsl_bridge_port
            ),
            BootGuard::Refuse => {
                eprintln!();
                eprintln!("⛔ INSECURE CONFIG REFUSED");
                eprintln!("   [tunnel] enabled=true + wsl_bridge=true → portproxy 0.0.0.0:{} → 127.0.0.1:{}", config.tunnel.wsl_bridge_port, config.nexus.port);
                eprintln!("   dev_mode={} / TYLLUAN_TOKEN not set → bearer auth is disabled", config.nexus.dev_mode);
                eprintln!();
                eprintln!("   The WSL bridge exposes the kernel on every network interface — unauthenticated RCE on your LAN/WiFi.");
                eprintln!();
                eprintln!("   Choose ONE:");
                eprintln!("     (a) tylluan.toml: [tunnel] enabled = false   (recommended)");
                eprintln!("     (b) Set env TYLLUAN_TOKEN=<strong-token> AND set dev_mode = false");
                eprintln!("     (c) Set env TYLLUAN_ALLOW_INSECURE=1         (you accept the risk)");
                eprintln!();
                std::process::exit(1);
            }
        }
    }

    // Additional guard: dev_mode=true on any non-localhost host (Hallazgo #7)
    if config.nexus.dev_mode && host != "127.0.0.1" && host != "localhost" && !has_override {
        panic!(
            "UNSAFE CONFIG: dev_mode=true con host={host} expone el kernel sin autenticacion en la red. \
             Usa host=\"127.0.0.1\" o desactiva dev_mode."
        );
    }
}

// Re-exported from tylluan_kernel::router::embeddings for local callers and probe tests
use tylluan_kernel::router::embeddings::onnx_runtime_ort_compatible;

/// T-DSH-132: registra un `tokio::spawn` de arranque en la lista de tareas de
/// fondo para el apagado ordenado (ADR-025 R4). No cambia la logica de la tarea.
macro_rules! bg_spawn {
    ($tasks:expr, $name:expr, $sub:expr, $policy:expr, $fut:expr) => {{
        // T-DSH-167 (F5 Pulso): toda tarea de fondo queda registrada; los
        // bucles periodicos fijan su intervalo y laten dentro del loop.
        tylluan_kernel::runtime::tasks::global().register($name, $sub);
        $tasks.push(tylluan_kernel::runtime::shutdown::BackgroundTask::new(
            $name,
            $sub,
            $policy,
            tokio::spawn($fut),
        ))
    }};
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load .env file if present
    dotenvy::dotenv().ok();

    // T-DSH-132: handles de tareas de fondo para el apagado ordenado.
    let mut background_tasks: Vec<tylluan_kernel::runtime::shutdown::BackgroundTask> = Vec::new();

    let cancel_token = tokio_util::sync::CancellationToken::new();
    
    let workspace_root = setup::find_workspace_root();
    
    // SOVEREIGN FIX: Always operate from workspace root
    if let Err(e) = std::env::set_current_dir(&workspace_root) {
        eprintln!("⚠️ Failed to set current dir to workspace root: {e}");
    }

    // 0. Parse CLI arguments
    let args: Vec<String> = std::env::args().collect();

    // Information-only invocations never start anything.
    if let Some(text) = early_info_output(&args) {
        println!("{text}");
        return Ok(());
    }

    // Register --config's path override BEFORE any TylluanConfig::load()/
    // load_cached() call below -- CONFIG_PATH_OVERRIDE is a OnceLock, so
    // whichever call reaches find_config_file() first wins permanently.
    // This used to run after the pre-cache call further down, meaning
    // --config only ever affected this file's local `config` variable and
    // never HttpState.config (a separate global cache read by every sandbox/
    // grants/setup-hint handler) -- the cache had already locked in the
    // cwd/default-discovered file by the time the override was registered.
    if let Some(pos) = args.iter().position(|r| r == "--config")
        && let Some(config_path_str) = args.get(pos + 1) {
            tylluan_kernel::config::TylluanConfig::set_config_path_override(
                std::path::PathBuf::from(config_path_str)
            );
        }

    let cli_token = setup::get_cli_arg(&args, "--token");

    // U76: dejar rastro de los panics en logs/panic.log. Con panic="abort" en
    // release el proceso muere (0xc0000409) sin escribir nada en kernel.log.
    tylluan_kernel::logging::install_panic_hook(&tylluan_kernel::config::logs_dir());

    // Logging must come up before anything else logs; is_stdio also gates stdout usage below.
    let is_stdio = init_logging(&args);

    // One-shot maintenance commands exit immediately without starting the kernel.
    if handle_maintenance_commands(&args).await? {
        return Ok(());
    }

    // 1. Initial configuration (load once at startup)
    let mut config = TylluanConfig::load()
        .unwrap_or_else(|e| {
            warn!("⚠️ Failed to load config: {}, using defaults", e);
            TylluanConfig::default()
        });
    // D-42: precedencia de arranque CLI > env > fichero. El fichero (incluido
    // `--config`, cuyo override de ruta se registra arriba) ya se cargó; aquí
    // solo se aplican las capas superiores. NO se vuelve a leer `--config`:
    // esa recarga era la que borraba `--port` (bug de DSH, D-42).
    let env_port = std::env::var("TYLLUAN_PORT").ok();
    let env_host = std::env::var("TYLLUAN_HOST").ok();
    config.apply_startup_overrides(&args, env_port.as_deref(), env_host.as_deref());

    // La config global cacheada (HttpState.config) debe ver los mismos
    // overrides que el arranque, no solo el contenido del fichero.
    if let Ok(cached) = TylluanConfig::load_cached() {
        match cached.try_write() {
            Ok(mut guard) => *guard = config.clone(),
            Err(_) => warn!("⚠️ No pude sincronizar la config cacheada con los overrides de arranque"),
        }
    }

    // Force stdio from CLI if present
    if args.contains(&"--stdio".to_string())
        && !config.nexus.transport.contains(&"stdio".to_string()) {
            config.nexus.transport.push("stdio".to_string());
            info!("📡 Stdio transport forced from CLI");
        }

    let use_stdio = config.nexus.transport.contains(&"stdio".to_string());

    // ─── Anti-orphan protection + GC (after config so the effective port is known).
    // Q2 fail-closed: skip the whole PID/peer logic when the kernel won't bind a
    // real HTTP port (stdio-only) or the port cannot be determined.
    let anti_orphan_port = if use_stdio { None } else { Some(config.nexus.port) };
    anti_orphan_protection_and_gc(&args, anti_orphan_port);

    // Always validate security after all possible overrides (CLI, ENV, File)
    config.validate_security();

    // ─── ONNX Thread Pool Cap ──────────────────────────────────────────
    tylluan_kernel::router::embeddings::apply_onnx_thread_cap(config.inference.max_threads);

    // ─── Low Memory Detection ──────────────────────────────────────────
    let low_memory_mode = detect_low_memory_mode(config.low_memory_mode);

    // ─── Tunnel Manager ────────────────────────────────────────────────────
    let mut tunnel_manager = tylluan_kernel::tunnel::TunnelManager::new(
        config.tunnel.clone(),
        config.nexus.port,
    );
    tunnel_manager.start();

    // ─── Security guard: refuse LAN-exposed unauthenticated boot ───────────
    enforce_security_guard(&config, &cli_token);

    info!("--------------------------------------------------");
    info!("🛡️ TYLLUANNEXUS o3 KERNEL — Sovereignty Activated (HEADLESS)");
    info!("--------------------------------------------------");

    // Startup banner: always visible on stderr regardless of log level.
    // In stdio mode stderr is safe (stdout reserved for JSON-RPC).
    // In HTTP mode this tells the user the kernel is alive.
    if !is_stdio {
        eprintln!();
        eprintln!("TylluanNexus o3 — Sovereign Kernel");
        eprintln!("  Version : {}", env!("CARGO_PKG_VERSION"));
        eprintln!("  Logs    : {}/kernel.log", tylluan_kernel::config::logs_dir().display());
        eprintln!("  Config  : tylluan.toml");
        eprintln!("  Ready   : waiting for transports...");
        eprintln!();
    }

    // 0. Startup Integrity Check (T10)
    if let Err(e) = tylluan_kernel::memory::backup::run_startup_integrity_check().await {
        warn!("⚠️ [Integrity] Startup check failed (continuing anyway): {}", e);
    }

    // ─── Secret/Token handling ──────────────────────────────────────
    // SECURITY: Get auth token from config/env only - NO HARDCODED FALLBACK
    let mut auth_token_opt = config.ensure_auth_token()?;
    if let Some(t) = &cli_token
        && !t.is_empty() {
            auth_token_opt = Some(t.clone());
        }
    
    // Final token verification
    if auth_token_opt.is_none() && !config.nexus.dev_mode {
        error!("❌ [FATAL] No authentication token could be established and dev_mode=false.");
        error!("   Set TYLLUAN_TOKEN environment variable or check .tylluan-token file.");
        std::process::exit(1);
    }

    let token = auth_token_opt.clone();
    if let Some(ref _t) = token
        && !is_stdio {
            eprintln!("🔐 Auth: Master Token is active (see .tylluan-token for the full key)");
        }

    // Capture binary downloads channel for the TUI and SSE
    let (download_tx, _) = tokio::sync::broadcast::channel::<tylluan_kernel::maintenance::DownloadProgress>(100);
    

    // D230 v4 (T4804): base temprana. El bind HTTP va en un tokio::spawn, asi que un
    // guild puede spawnearse antes de que exista el puerto real: si solo se capturase
    // alli y el config estuviera bloqueado, el spawn abortaria por nada. El puerto
    // declarado es suficiente hasta que el bind lo refine.
    tylluan_kernel::config::set_kernel_base_runtime(tylluan_kernel::config::kernel_base_url(
        &config.nexus.host,
        config.nexus.port,
    ));
    // ─── Initialize Core Subsystems ────────────────────────────────
    // Allow TYLLUAN_DATA_DIR env var to override db paths (useful for Docker/WSL)
    if let Ok(data_override) = std::env::var("TYLLUAN_DATA_DIR") {
        let base = PathBuf::from(&data_override);
        config.memory.db_path = base.join("tylluan.db").to_string_lossy().into_owned();
        config.silva.db_path = base.join("silva.db").to_string_lossy().into_owned();
    }
    let db_path = Path::new(&config.memory.db_path);
    let data_dir = db_path.parent().unwrap_or_else(|| Path::new("data"));
    // D5012 (H-HER-AB-05, T5266): si el DATA_DIR es nuevo nace cerrado y heredable, para que las
    // bases que se abren justo debajo (jobs.db, identity.key, silva.db...) hereden el cierre.
    // Si ya existia no se toca: Jose no quiere permisos reescritos sin orden (T5266).
    if let Err(e) = tylluan_kernel::config::ensure_private_data_dir(data_dir) {
        tracing::warn!("DATA_DIR {}: {e}", data_dir.display());
    }

    // U71 (deep2, 2026-12-02): las 15 bases canonicas de CLI DATA_DBS deben existir
    // en un data dir limpio para que backup/drill no fallen por ausencia. audit.db y
    // workspace.db eran las unicas creadas perezosamente; abrirlas aqui las crea con
    // esquema, sin cambiar semantica (ambas ya se abren on-demand en runtime).
    if let Err(e) = tylluan_kernel::workspace::WorkspaceStore::open_default() {
        tracing::warn!("U71: workspace.db init: {e}");
    }
    let audit_db = tylluan_kernel::config::data_file("audit.db");
    if let Err(e) = tylluan_kernel::security::friction_log::FrictionStore::open(&audit_db) {
        tracing::warn!("U71: audit.db init: {e}");
    }

    // T-DSH-169: si la cadena de auditoria quedo en una ubicacion heredada
    // (./data/audit.db o crates/tylluan-kernel/data/audit.db), copiarla a
    // <DATA_DIR>/guild_audit.db. Nunca borra ni mueve el origen.
    match TylluanServer::migrate_legacy_guild_audit_chain() {
        Ok(Some(from)) => tracing::warn!(
            "guild_audit: cadena heredada migrada por copia desde {}",
            from.display()
        ),
        Ok(None) => {}
        Err(e) => tracing::warn!("guild_audit: migracion heredada fallida: {e}"),
    }

    let jobs_path = data_dir.join("jobs.db");
    let jobs = Arc::new(tylluan_kernel::memory::jobs::JobQueue::open(&jobs_path)?);
    let resumed = jobs.resume_pending()?;
    if resumed > 0 {
        info!("Resumed {} pending jobs from previous session", resumed);
    }

    // ─── Initialize Cryptographic Node Identity (M12-A) ───────────
    let identity_path = data_dir.join("identity.key");
    // AH-01 + media TL 28-dic 18:11 (3): el fichero lo crea
    // tylluan-link; se cierra su ACL en Windows y su modo en Unix
    // tanto si es nuevo como si ya existia (una identity vieja en un
    // DATA_DIR heredado no quedaba cerrada nunca). Sin rotarla.
    info!("🔑 Loading cryptographic node identity: {}", identity_path.display());
    // Media TL 29-dic 20:20 (4): si identity.key ya existia y es
    // de otro dueno (administrador/servicio), no se reescribe su
    // ACL para quien ejecuta; solo se endurece la propia o la nueva.
    let identity_existia = identity_path.exists();
    let node_identity = match tylluan_link::identity::NodeIdentity::load_or_create(&identity_path) {
        Ok(id) => {
            if identity_existia {
                tylluan_kernel::memory::authority::endurecer_clave_existente(&identity_path);
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Err(e) = std::fs::set_permissions(
                        &identity_path,
                        std::fs::Permissions::from_mode(0o600),
                    ) {
                        tracing::warn!(
                            "no pude cerrar los permisos de {} ({e}); queda como estaba",
                            identity_path.display()
                        );
                    }
                }
                tylluan_kernel::config::harden_new_secret(&identity_path);
            }
            info!("🔑 Node public key (Ed25519): {}", id.public_key_hex());
            Arc::new(id)
        }
        Err(e) => {
            error!("❌ [FATAL] Node identity key is corrupted or inaccessible: {}. Boot aborted.", e);
            std::process::exit(1);
        }
    };

    // ─── M12-C: Boot-time NAT external address discovery ──────────
    // REAL BUG FIX (2026-08-19, found live via the security-claims-gate CI
    // job hanging for minutes before the HTTP port was ever bound): this used
    // to `.await` synchronously HERE, before the HTTP server starts (see the
    // "HTTP Server FIRST — before guilds" comment below) -- but
    // discover_external_addr()'s result is never consumed anywhere else in
    // main(), it's pure fire-and-log. Its underlying stun_binding_request()
    // (tylluan-link/src/nat.rs) uses blocking std::net::UdpSocket with DNS
    // resolution (to_socket_addrs()) that has NO timeout of its own -- only
    // the UDP recv is bounded by stun_timeout_secs. On a network that drops
    // (rather than fast-rejects) this traffic -- a GitHub Actions runner,
    // or any real operator behind a restrictive firewall/corporate network
    // -- 2 servers x 3 attempts each meant up to 6 unbounded DNS lookups
    // blocking kernel startup for minutes, delaying /health and the HTTP
    // listener bind for a purely optional, best-effort P2P convenience
    // feature. Moved to a background tokio::spawn, matching the same
    // "start in background, don't block boot" pattern already used for
    // guild spawning just below.
    // OPT-IN (T206, 2026-08-22): STUN discovery phones home to third-party
    // servers (stun.l.google.com:19302) on every boot — that must not happen
    // on air-gapped / portable / BM25-only installs without explicit consent.
    // Gate the whole block behind config.nat.enabled (default false).
    if config.nat.enabled {
        let nat_config = tylluan_link::nat::NatConfig {
            stun_servers: config.nat.stun_servers.clone(),
            stun_timeout_secs: config.nat.stun_timeout_secs,
            stun_retries: config.nat.stun_retries,
        };
        bg_spawn!(background_tasks,  "nat-discovery", "Red", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            match tylluan_link::nat::discover_external_addr(&nat_config).await {
                Ok(addr) => info!("🌐 NAT external IP: {}:{} (via {})", addr.ip, addr.port, addr.stun_server),
                Err(e) => info!("🌐 NAT external address not available (fallback to LAN): {e}"),
            }
        });
    } else {
        info!("🌐 NAT/STUN discovery disabled by default (config.nat.enabled=false) -- set it to true to enable NAT traversal");
    }

    let prefix = db_path.file_stem().unwrap_or_default().to_string_lossy();
    let mailbox_name = if prefix.contains("test") { format!("{prefix}_mailbox.db") } else { "mailbox.db".to_string() };

    let silva_path = PathBuf::from(&config.silva.db_path);
    let mailbox_path = data_dir.join(mailbox_name);

    info!("🧠 Initializing Memory Layer...");
    info!("🌲 SilvaDB path: {}", silva_path.display());
    info!("📬 Mailbox path: {}", mailbox_path.display());

    let silva = Arc::new(SilvaDB::open(&silva_path.to_string_lossy())?);
    let mailbox = Arc::new(Mailbox::open(&mailbox_path.to_string_lossy())?);
    let coloquio = Arc::new(ColoquioDb::new(&mailbox_path.to_string_lossy())?);
    let coloquio_for_shutdown = coloquio.clone();

    silva.init().await?;

    // U-KERNEL-COLGADO-R3 (b, lote 51): perro guardian del candado unico de silva.
    // Cada segundo sondea con try_lock (no bloquea nada); si el candado lleva una
    // racha ocupada >= 5 s avisa con la etiqueta del ultimo ops que lo pidio.
    // Responde QUIEN y CUANTO en la proxima degradacion (causa medida del 14-dic:
    // SilvaDB::search con LIKE de respaldo = 2,8-3,1 s por llamada reteniendo el candado).
    {
        let silva_watch = std::sync::Arc::clone(&silva);
        bg_spawn!(background_tasks, "silva-conn-watchdog", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            let mut racha: Option<std::time::Instant> = None;
            let mut ultimo_aviso = std::time::Instant::now() - std::time::Duration::from_secs(3600);
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let (libre, op, desde) = silva_watch.probe_conn();
                if libre {
                    if let Some(t) = racha.take() {
                        info!("🌲 silva-conn-watchdog: candado liberado tras {:?} (ultimo op: {})", t.elapsed(), op);
                    }
                } else {
                    if racha.is_none() { racha = Some(std::time::Instant::now()); }
                    if let Some(t) = racha {
                        let e = t.elapsed();
                        if e >= std::time::Duration::from_secs(5) && ultimo_aviso.elapsed() >= std::time::Duration::from_secs(5) {
                            ultimo_aviso = std::time::Instant::now();
                            warn!("🌲 silva-conn-watchdog: candado OCUPADO {:?} — ultimo op: {} (etiqueta puesta hace {:?})", e, op, desde.elapsed());
                        }
                    }
                }
            }
        });
    }
    // No direct test coverage for this call site — main()'s boot sequence
    // isn't unit-testable in this codebase's existing patterns. A future
    // refactor of the boot sequence must preserve this call (2026-09-26
    // CPU-runaway fix); see purge_legacy_nested_graphrag_summaries()'s own
    // unit tests in silva/nodes.rs for coverage of the underlying behavior.
    match silva.purge_legacy_nested_graphrag_summaries().await {
        Ok((nodes, edges, summaries)) if nodes > 0 => {
            info!("🧹 Startup cleanup: archived {nodes} legacy nested GraphRAG nodes (paso 1.1), removed {edges} edges, {summaries} cluster_summaries rows");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("Startup cleanup: failed to purge legacy nested GraphRAG nodes: {e}"),
    }
    // U-SINTESIS-HUERFANA: repara en el arranque las síntesis protegidas que
    // citan fuentes ya borradas (hallado por buffy en U-COHERENCIA, T6805).
    match silva.sweep_orphan_syntheses().await {
        Ok(n) if n > 0 => info!("🧹 Startup cleanup: {n} synthesis nodes unprotected for citing deleted sources"),
        Ok(_) => {}
        Err(e) => tracing::warn!("Startup cleanup: orphan-synthesis sweep failed: {e}"),
    }
    mailbox.init().await?;

    // ─── T-DSH-55: cargar las 3 sesiones ONNX en PARALELO (spawn_blocking) ──
    // Antes se cargaban en serie: SparseEngine (BGE-M3), EmbeddingEngine
    // (mxbai, con su fingerprint) y el reranker. Las tres lecturas de modelo
    // son independientes, así que se lanzan ya y cada una se espera en su
    // punto original de instalación: el ORDEN DE LOS RESULTADOS no cambia
    // (sparse → dense → reranker) y los caminos de degradación son EXACTAMENTE
    // los de antes (una sesión que falla no aborta el arranque). El thread
    // pool/entorno de ONNX se prepara UNA vez aquí para no tocar `set_var`
    // en paralelo desde las cargas.
    apply_onnx_thread_cap(None);
    let engine_device = config.inference.device.clone();

    // 1) Sparse (opt-in por config).
    let sparse_handle = if config.silva.hybrid_sparse_enabled {
        let device = engine_device.clone();
        Some(tokio::task::spawn_blocking(move || SparseEngine::try_new(&device)))
    } else {
        None
    };

    // 2) Dense (mxbai): solo si hay modelo configurado y está cacheado.
    let dense_model_name = config.memory.embedding_model.clone();
    let dense_model_path = EmbeddingEngine::model_path_from_config(&dense_model_name);
    let dense_cached = dense_model_path
        .as_ref()
        .is_some_and(|_| dense_model_cached(&dense_model_name));
    let needs_bg_download = dense_model_path.is_some() && !dense_cached && config.nexus.allow_hf_download;
    if dense_model_path.is_none() {
        info!("🧠 Embedding model disabled — using BM25-only retrieval");
    } else if !dense_cached && needs_bg_download {
        info!("📥 Model '{}' not cached — fast start with BM25, background download pending", dense_model_name);
    } else if !dense_cached {
        warn!("📥 Model '{}' is not complete on disk and allow_hf_download=false — BM25-only retrieval", dense_model_name);
    } else {
        info!("🧠 Pre-loading embedding model: {}", dense_model_name);
    }
    // D-160: ruta+device guardados para poder RECARGAR el motor si el TTL de
    // inactividad lo suelta (la primera consulta paga el arranque en frío).
    let dense_reload = if dense_cached {
        dense_model_path
            .clone()
            .map(|path| (path, engine_device.clone()))
    } else {
        None
    };
    let dense_handle = match (dense_model_path.as_ref(), dense_cached) {
        (Some(path), true) => {
            let device = engine_device.clone();
            let path = path.clone();
            Some(tokio::task::spawn_blocking(move || {
                EmbeddingEngine::load_with_device(&path, &device)
            }))
        }
        _ => None,
    };
    let bg_model_name = if needs_bg_download { Some(dense_model_name.clone()) } else { None };

    // 3) Reranker (Jina): misma condición que antes (ORT compatible + config).
    // catch_unwind dentro de la tarea = misma defensa que tenía el `main`
    // antes (no-op bajo panic="abort", pero convierte un panic en Err en debug).
    // D2: separar las causas. Antes config apagada y dylib incompatible
    // salian con el MISMO warn («dylib missing or incompatible») y /health
    // no decia nada: el operador no sabia si habia un fallo o una decision.
    let ort_compatible = onnx_runtime_ort_compatible();
    let rerank_enabled = ort_compatible && config.silva.reranker_enabled;
    let rerank_handle = if rerank_enabled {
        let device = engine_device.clone();
        Some(tokio::task::spawn_blocking(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                RerankEngine::load_with_device(&device)
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("ort panicó al cargar el reranker")))
        }))
    } else {
        None
    };

    // Sparse: se instala en su punto original (mismo log y misma degradación).
    if let Some(handle) = sparse_handle {
        match await_engine_load(handle).await {
            EngineLoadOutcome::Loaded(engine) => {
                silva.install_sparse_engine(std::sync::Arc::new(engine));
                info!("🧠 Hybrid sparse source: enabled (BGE-M3 sparse fused as 4th RRF signal)");
            }
            EngineLoadOutcome::Failed(e) => {
                warn!("⚠️ SparseEngine failed to load (non-fatal, sparse source disabled): {e}");
            }
        }
    }

    // ─── Agent Profile Store ────────────────────────────────────────
    let agent_profiles_path = data_dir.join("agent_profiles.db");
    let agent_profiles = match AgentProfileStore::new(&agent_profiles_path.to_string_lossy()) {
        Ok(store) => {
            info!("🧬 AgentProfileStore: online at {}", agent_profiles_path.display());
            Some(Arc::new(Mutex::new(store)))
        }
        Err(e) => {
            warn!("⚠️ AgentProfileStore failed to initialize (non-fatal): {}", e);
            None
        }
    };

    // ─── Register Kernel Identity ──────────────────────────────────
    let kernel_id = "agent:tylluan-nexus-o3";
    let _ = silva.upsert_node(
        kernel_id, 
        "identity", 
        "TylluanNexus o3 Sovereign Kernel", 
        &serde_json::json!({
            "agent": "tylluan-nexus-o3",
            "type": "kernel",
            "version": env!("CARGO_PKG_VERSION"),
            "status": "online"
        }).to_string()
    ).await;
    let _ = silva.set_protected(kernel_id, true).await;

    // ─── Seed Universal Skill Node ─────────────────────────────────
    let skill_id = "skill:universal:tylluan-nexus-o3";
    let skill_content = concat!(
        "TylluanNexus o3 Universal Skill — qué puedo hacer en este sistema. ",
        "6 herramientas soberanas: tylluan_do (ejecuta cualquier tarea via guilds), ",
        "tylluan_remember (guarda en memoria a largo plazo SilvaDB), ",
        "tylluan_recall (busca en memoria con BGE-M3 hybrid BM25+vector RRF, 82% Recall@5), ",
        "tylluan_think (razonamiento profundo PageRank + GraphRAG), ",
        "tylluan_graph (inspecciona y manipula el grafo SilvaDB), ",
        "tylluan_decide (responde una pregunta acotada y tipada con respuesta de conjunto cerrado o abstencion; nunca una puerta de permisos). ",
        "Guilds activos: bash git filesystem monitor docker code coloquio memory knowledge web sequential_thinking vision deep_analysis. ",
        "Endpoints clave: GET /api/v1/skill (este documento completo), GET /health, GET /api/v1/guilds, POST /api/v1/do. ",
        "Protocolo: memoria compartida via SilvaDB, coordinacion via coloquio canal mision-activa, ",
        "NightConsolidation horario, soberania total sin cloud ni GPU. ",
        "Quick start: tylluan_recall('project status') -> tylluan_do('lee canal mision-activa') -> tylluan_remember('[AGENT] ready'). ",
        "Benchmark: LongMemEval-S 50q Recall@5=82% CPU-only (Recall@10=90%), sin Neo4j ni dependencias cloud."
    );
    let _ = silva.upsert_node(
        skill_id,
        "agent_skill",
        skill_content,
        &serde_json::json!({
            "type": "universal_skill",
            "endpoint": "/api/v1/skill",
            "version": env!("CARGO_PKG_VERSION"),
            "tools": ["tylluan_do", "tylluan_remember", "tylluan_recall", "tylluan_think", "tylluan_graph", "tylluan_decide"]
        }).to_string()
    ).await;
    let _ = silva.set_protected(skill_id, true).await;
    info!("🎯 Universal skill node seeded: {}", skill_id);

    // IdleLab: restore best retrieval params from previous experiments
    {
        use tylluan_kernel::memory::idle_lab::IdleLab;
        let idle = IdleLab::new(silva.clone(), data_dir);
        idle.load_best_params();
    }

    // ─── Initialize Sovereign AI Engines ───────────────────────────
    info!("🧭 Initializing Sovereign AI Engines (Toaster-friendly)...");

    // 1. Semantic Matcher (embed ALL guilds for lazy discovery, spawn only always_on)
    // ─── Curriculum Learner (Thompson sampling router) ─────────────
    let curriculum_path = data_dir.join("curriculum.db");
    let mut curriculum_raw = CurriculumLearner::new(&curriculum_path.to_string_lossy(), 5)
        .unwrap_or_else(|e| {
            warn!("Curriculum DB failed: {}, using in-memory fallback", e);
            CurriculumLearner::new_in_memory(5).expect("In-memory curriculum must work")
        });
    let catalog = builtin_catalog();
    
    // SEEDING: Use a generalist role as base seed if no agent is yet known
    let seeded = curriculum_raw.seed_from_catalog(&catalog, "generalist").unwrap_or(0);
    if seeded > 0 {
        info!("🌱 Curriculum seeded with {} a-priori entries from catalog", seeded);
    }
    
    if let Ok(Some(saved_curriculum)) = CurriculumLearner::restore(&silva).await {
        info!("📚 Curriculum restaurado desde SilvaDB");
        curriculum_raw = saved_curriculum;
    }
    let curriculum = Arc::new(Mutex::new(curriculum_raw));

    let mut matcher = GuildMatcher::new(builtin_catalog());
    let _always_on = config.guilds.core.always_on.clone();

    // T-DSH-55: el motor dense ya se estaba cargando en paralelo; aquí solo se
    // espera y se instala (pre-embebe las descripciones de guilds, el mismo
    // trabajo que hacía `load_model_with_device` pero sin recargar el modelo).
    // El camino de degradación es el de antes: error -> log y BM25-only.
    if let Some(handle) = dense_handle {
        match await_engine_load(handle).await {
            EngineLoadOutcome::Loaded(engine) => {
                if let Err(e) = matcher.install_engine(engine, None) {
                    // U-HEALTH-F1: /health no debe decir «activo» tras este fallo.
                    matcher.note_engine_load_failed();
                    error!("❌ Embedding model '{}' failed to load: {e:#} — continuing BM25-only (semantic search disabled)", dense_model_name);
                }
            }
            EngineLoadOutcome::Failed(e) => {
                // U-HEALTH-F1: aunque luego se instale el loader de recarga,
                // la última carga falló y /health debe declararlo degradado.
                matcher.note_engine_load_failed();
                error!("❌ Embedding model '{}' failed to load: {e} — continuing BM25-only (semantic search disabled)", dense_model_name);
            }
        }
    }
    let matcher = matcher.with_curriculum(curriculum.clone());
    // Create shared HormoneSystem before Arc-wrapping so both matcher and server share the same instance
    let hormones_shared = Arc::new(std::sync::Mutex::new(HormoneSystem::new()));
    let matcher = matcher.with_hormones(hormones_shared.clone());
    let matcher = Arc::new(matcher);

    // D-160: cómo recargar el motor denso cuando el TTL lo haya soltado.
    if let Some((reload_path, reload_device)) = dense_reload {
        matcher.set_engine_loader(std::sync::Arc::new(move || {
            EmbeddingEngine::load_with_device(&reload_path, &reload_device)
        }));
    }

    // D-160 fase 2: hueco swappable del reranker, creado AQUÍ para que el worker
    // de recarga y el server compartan el mismo estado.
    let reranker_slot: std::sync::Arc<tylluan_kernel::router::embeddings::RerankerSlot> =
        std::sync::Arc::new(tylluan_kernel::router::embeddings::RerankerSlot::new());

    // D-160B (c): un ÚNICO hilo de recarga. El ruteo de guilds pide aquí una
    // recarga cuando el TTL soltó el motor, así no se queda sin embeddings hasta
    // el próximo recall. Single-flight por diseño: un hilo, una carga a la vez.
    {
        let (reload_tx, reload_rx) = std::sync::mpsc::channel::<()>();
        matcher.set_reload_sender(reload_tx);
        let matcher_reload = matcher.clone();
        let reranker_reload = reranker_slot.clone();
        // D-160B v2: el worker TAMBIÉN tiene que devolverle el motor a SilvaDB.
        // Antes sólo lo hacía el recall, y con la recarga del worker
        // `has_engine()` ya era true -> la cascada se quedaba sin etapa densa.
        let silva_reload = silva.clone();
        let _ = std::thread::Builder::new()
            .name("embed-reload".to_string())
            .spawn(move || {
                tracing::info!("D-160B: worker de recarga listo (hilo 'embed-reload')");
                while reload_rx.recv().is_ok() {
                    tracing::info!("D-160B: worker recibe peticion de recarga");
                    if !matcher_reload.has_engine()
                        && matcher_reload.ensure_engine_loaded()
                        && let Some(eng) = matcher_reload.peek_engine()
                    {
                        silva_reload.install_dense_engine(eng);
                        tracing::info!(
                            dense_stage_ready = silva_reload.has_dense_engine(),
                            "D-160B: motor reinstalado en SilvaDB (etapa densa de la cascada)"
                        );
                    }
                    // D-160 f2: el reranker se recarga en el MISMO worker pero con su
                    // propio `load_gate`, así que uno no bloquea al otro (criterio b).
                    if !reranker_reload.is_loaded() {
                        reranker_reload.ensure_loaded();
                    }
                }
            });
    }

    // D-160: barrido del TTL de inactividad (cada 30 s). Lee el valor VIVO del
    // TOML en cada vuelta: cambiarlo no exige recompilar ni reiniciar. `0`
    // (default) deja el comportamiento histórico intacto.
    {
        let matcher_reaper = matcher.clone();
        let silva_reaper = silva.clone();
        let reranker_reaper = reranker_slot.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let ttl = TylluanConfig::load_cached()
                    .ok()
                    .and_then(|cfg| cfg.try_read().ok().map(|g| g.memory.embedding_idle_ttl_secs))
                    .unwrap_or(0);
                if ttl > 0 && matcher_reaper.release_engine_if_idle(ttl) {
                    silva_reaper.release_dense_engine();
                }
                // D-160 f2: mismo TTL para el reranker (su propio last_use).
                if ttl > 0 {
                    reranker_reaper.release_if_idle(ttl);
                }
            }
        });
    }

    // Share the dense engine handle with SilvaDB for the recall cascade
    // (stage 2 embeds queries itself; re-installed after background hot-swap).
    if let Some(eng) = matcher.engine_arc() {
        silva.install_dense_engine(eng);
    }
    // T1277-D: declare the engine fingerprint every stored embedding row is
    // judged against (observation mode by default — see [silva]
    // embedding_fingerprint_filter).
    silva.set_expected_embedding_from_dense_engine();
    silva.set_fingerprint_filter_enabled(config.silva.embedding_fingerprint_filter);

    // T206 (2026-08-22) wrapped this in catch_unwind believing it made the boot
    // panic-proof when libonnxruntime is missing. Verified WRONG 2026-08-23 by
    // G2's boot-smoke-no-onnx CI job on its first real run: this workspace's
    // release profile sets `panic = "abort"` (Cargo.toml), and under that
    // strategy catch_unwind is a documented no-op -- there is no unwind to
    // catch, so it doesn't even try. `cargo test`/`cargo check` never caught
    // this because the debug profile defaults to `panic = "unwind"`; only a
    // real `--release` boot exercises the code path that actually fails.
    // Researched real alternatives before fixing (Rustonomicon on unwinding;
    // users.rust-lang.org "Catching panic at FFI boundary, iff unwinding
    // enabled"; ort's own linking docs on ORT_DYLIB_PATH): the only reliable
    // fix under panic=abort is to never let `ort` panic in the first place --
    // probe with a real Result before ever calling into `ort`. The first
    // version only checked LOADABILITY (onnx_runtime_available), which proved
    // insufficient on 2026-10-12: a runner's PATH carried a loadable but
    // ancient ONNX Runtime 1.5.2, which passes the loadability probe and
    // then aborts inside ort::api()'s version check. The gate is now
    // onnx_runtime_ort_compatible(), which mirrors every check ort::api()
    // makes (symbol → version → GetApi) and returns false instead of
    // panicking -- check-by-check mirror in router/embeddings.rs.
    // T-DSH-55: el reranker ya se estaba cargando en paralelo (con el mismo
    // catch_unwind dentro de la tarea). Aquí solo se espera: si estaba
    // deshabilitado no hay handle y se conserva el warn original; si falló,
    // el mismo mensaje de fallback a RRF de antes.
    let reranker = if !config.silva.reranker_enabled {
        info!("🔀 Reranker desactivado por config ([silva] reranker_enabled=false): el recall ordena solo con RRF. No es un fallo.");
        reranker_slot.marcar_desactivado();
        None
    } else if !ort_compatible {
        reranker_slot.marcar_fallback(
            tylluan_kernel::router::embeddings::RerankerCausa::OnnxAusenteOIncompatible,
            "la sonda de compatibilidad ONNX/ort no paso al arrancar".to_string(),
        );
        None
    } else if let Some(handle) = rerank_handle {
        match await_engine_load(handle).await {
            EngineLoadOutcome::Loaded(r) => {
                info!("🔀 Reranker listo y activo");
                Some(Arc::new(r))
            }
            EngineLoadOutcome::Failed(e) => {
                let causa = tylluan_kernel::router::embeddings::clasificar_fallo_reranker(&e);
                reranker_slot.marcar_fallback(causa, e);
                None
            }
        }
    } else {
        None
    };

    // ─── Hub Mailbox Listener (processes incoming agent proposals) ──────────
    let mailbox_hub = mailbox.clone();
    let silva_hub = silva.clone();
    let matcher_hub_clone = matcher.clone();

    info!("🚀 Hub: Spawning Mailbox Listener thread...");
    bg_spawn!(background_tasks, "mailbox-listener", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        info!("🚀 Hub: Listener thread started - event-driven mode (Sovereign Efficiency)");
        loop {
            match mailbox_hub.check_mail("hub", true, 5).await {
                Ok(messages) if !messages.is_empty() => {
                    info!("📬 Hub: Found {} unread messages in 'hub' mailbox.", messages.len());
                    for msg in messages {
                        let trace_id = format!("tx_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                        info!("[{}] 📬 Hub: Raw mail payload from {}: {}", trace_id, msg.sender_id, msg.payload);
                        if let Ok(mut proposal) = serde_json::from_str::<serde_json::Value>(&msg.payload) {
                            if let Some(s) = proposal.as_str() {
                                if let Ok(inner) = serde_json::from_str::<serde_json::Value>(s) {
                                    proposal = inner;
                                } else {
                                    warn!("⚠️ Hub: Falló doble parse del payload como string, usando raw");
                                }
                            }
                            info!("[{}] 📬 Hub: Parsed JSON proposal: {:?}", trace_id, proposal);
                            if proposal["type"] == "lesson_proposal" {
                                let topic = proposal["topic"].as_str().unwrap_or("unknown_topic");
                                let content = proposal["content"].as_str().unwrap_or("");
                                
                                info!("[{}] 📬 Hub: Processing proposal (Topic: {}, Len: {})", trace_id, topic, content.len());
                                
                                if !content.is_empty() {
                                    let p_id = format!("proposal_{}_{}", msg.sender_id, &uuid::Uuid::new_v4().simple().to_string()[..8]);

                                    // 1. Persist node
                                    info!("[{}] 🧠 SilvaDB: Attempting to upsert node '{}'...", trace_id, p_id);
                                    let upsert_res = silva_hub.upsert_node(
                                        &p_id,
                                        "lesson",
                                        content,
                                        &msg.payload
                                    ).await;
                                    
                                    match upsert_res {
                                        Ok(_) => {
                                            info!("[{}] 🧠 SilvaDB: Node '{}' persisted successfully.", trace_id, p_id);
                                            // 2.b Handle protected status if specified in proposal (Sovereign Authority)
                                            if proposal["protected"].as_bool() == Some(true) {
                                                info!("[{}] 🛡️ Hub: Marking node '{}' as PROTECTED in SilvaDB", trace_id, p_id);
                                                let _ = silva_hub.set_protected(&p_id, true).await;
                                            }
                                        },
                                        Err(e) => error!("[{}] ❌ SilvaDB: Failed to persist node '{}': {}", trace_id, p_id, e),
                                    }

                                    // 2. Mark as conflicted
                                    if let Err(e) = silva_hub.mark_conflicted(&p_id, true).await {
                                        error!("[{}] ❌ SilvaDB: Failed to mark node '{}' conflicted: {}", trace_id, p_id, e);
                                    }

                                    // 3. Generate embedding (if matcher ready)
                                    let silva_inner = silva_hub.clone();
                                    let m_hub = matcher_hub_clone.clone();
                                    let node_id = p_id.clone();
                                    let text = content.to_string();

                                    tokio::spawn(async move {
                                        let guard = GuardedTask::new("Proposal Embedding", Duration::from_secs(30));
                                        let _ = guard.run(async move {
                                            if let Some(engine) = m_hub.engine() {
                                                match tokio::task::block_in_place(|| engine.embed(&text)) {
                                                    Ok(embedding) => {
                                                        let _ = silva_inner.save_embedding(
                                                            &node_id,
                                                            &embedding,
                                                            &engine.engine_id(),
                                                            engine.engine_hash().as_deref()
                                                        ).await;
                                                        info!("🧠 SilvaDB: Embedding for '{}' saved successfully.", node_id);
                                                    },
                                                    Err(e) => warn!("Embedding failed: {}", e),
                                                }
                                            }
                                            Ok::<(), anyhow::Error>(())
                                        }).await;
                                    });
                                }
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => warn!("⚠️ Mailbox Hub Listener error: {}", e),
            }
            mailbox_hub.notifier.notified().await;
        }
    });

    // ─── Registry Actor ───────────────────────────────────────────
    // P1 installer (TL order 2026-11-10): resolve `guilds/` the same way the
    // router catalog does (env override -> cwd -> executable's directory ->
    // compile-time anchor). A release install lives in `<install>/bin` with
    // `<install>/bin/guilds`, and the operator starts the kernel from any
    // directory; using the cwd-only workspace root there made every spawn fail
    // as a "ghost guild ... missing" even though the catalog was resolved.
    let guilds_root = tylluan_kernel::router::catalog::guilds_root(&workspace_root);
    if guilds_root != workspace_root {
        info!(
            "🏰 Guilds root resolved from the executable: {} (workspace root was {})",
            guilds_root.display(),
            workspace_root.display()
        );
    }
    let mut registry_raw = GuildRegistry::new(
        guilds_root.clone(),
        config.guilds.core.lazy_load_timeout_secs,
        config.nexus.timeouts.clone(),
        config.guilds.guild_max_concurrent_calls,
    ).with_guild_timeouts(config.timeouts.clone())
    // AISLAMIENTO: con carpeta propia, registry.json vive en ella.
    .with_state_dir(tylluan_kernel::config::explicit_data_dir());

    if let Err(e) = registry_raw.load() {
        warn!("⚠️ [T27] Failed to load registry: {}", e);
    }

    // Initialize metrics database for guild metrics persistence
    if let Err(e) = registry_raw.init_metrics_db(&config.memory.db_path) {
        warn!("⚠️ Failed to initialize guild metrics database: {}", e);
    } else {
        // Load previously persisted metrics on startup
        if let Err(e) = registry_raw.load_metrics().await {
            warn!("⚠️ Failed to load persisted guild metrics: {}", e);
        }
    }
    
    // Lazy guilds: on-demand only, never in tylluan.toml always_on list.
    // Always-on guilds are handled by the loop below — don't duplicate them here.
    //
    // This list lives in `registry::guild_list::LAZY_GUILDS` (not inline) so that
    // router::catalog's structural drift test can assert every catalog guild is
    // reachable from either this list or tylluan.toml's always_on list. See that
    // constant's doc comment for the bug history this closes.
    // CPU inference guilds (vision, deep_analysis): tool_timeout = None → wait indefinitely.
    // Killing ONNX inference mid-run wastes all prior computation. Patience is correct on CPU.
    // Network/fast guilds: tool_timeout = None falls back to 120s default in guild_process.rs.
    // T-DSH-16: fuente única de verdad — la lista vive en
    // `registry::guild_process::CPU_INFERENCE_GUILDS` y este crate (binario) la
    // consume por el acceso público; antes había una copia local que podía
    // divergir del registry (deuda declarada en D-19).
    let cpu_inference_guilds = tylluan_kernel::registry::guild_process::cpu_inference_guilds();
    for (name, legacy_module, _) in LAZY_GUILDS.iter().copied() {
        if !registry_raw.guilds.contains_key(name) {
            // Hallazgo MD-3 (2026-09-30): resolver el module path desde el
            // catálogo (que deriva module_path del layout real en disco en cada
            // arranque) en vez de confiar en la ruta hardcodeada de
            // LAZY_GUILDS. Siete entradas seguían apuntando a guilds.core.<name>
            // tras migrar los plugins a los gremios, así que el registro
            // pre-v2 ganaba la carrera de "primera registración gana" sobre
            // [guilds.v2] y todo spawn perezoso moría con "MCP handshake
            // FAILED" (reproducido aislado por el harness MD-3; enmascarado en
            // producción por el registry.json persistido). Mismo fallback que
            // usa el loop always_on de abajo.
            let module = catalog.iter()
                .find(|d| d.name == name)
                .map(|d| d.module_path.clone())
                .unwrap_or_else(|| legacy_module.to_string());
            // cpu_inference_guilds explicitly get None (unlimited); others get system default
            registry_raw.register(name, &module, false, None);
        }
    }

    for name in config.guilds.core.always_on.iter() {
        let module = catalog.iter()
            .find(|d| &d.name == name)
            .map(|d| d.module_path.clone())
            .unwrap_or_else(|| format!("guilds.core.{name}"));
        if let Some(g) = registry_raw.guilds.get_mut(name) {
            g.always_on = true;
            if cpu_inference_guilds.contains(&name.as_str()) {
                g.tool_timeout = None; // unlimited patience for CPU inference
            }
        } else {
            registry_raw.register(name, &module, true, None);
        }
    }

    if let Some(v2_config) = &config.guilds.v2 {
        let discoveries = load_guild_config(&config);
        let legacy_path = &v2_config.legacy_fallback;
        for gremioguilds in &v2_config.gremios {
            let base_path = &gremioguilds.path;
            let discovery = discoveries.iter().find(|d| d.name == gremioguilds.name);
            if let Some(disc) = discovery
                && !disc.guild_md_exists {
                    warn!("⚠️ [V2] Gremio '{}' is missing guild.md specification at {}", gremioguilds.name, base_path);
                }

            // Hallazgo MD-3 (2026-09-30): la existencia del plugin se
            // comprobaba contra una ruta RELATIVA al CWD del proceso, así
            // que cualquier kernel lanzado desde otro directorio (kernel de
            // test con tylluan.toml propio, patrón T4; servicio; acceso
            // directo) descartaba TODOS los plugins v2 con "declared in TOML
            // but missing on disk" y sus spawns morían. Anclar al directorio
            // que realmente contiene el árbol guilds/ (en producción es el
            // mismo workspace root; en kernels de test hay que subir).
            let mut plugins_root = workspace_root.clone();
            if !plugins_root.join("guilds").exists() {
                for _ in 0..5 {
                    match plugins_root.parent() {
                        Some(p) => plugins_root = p.to_path_buf(),
                        None => break,
                    }
                    if plugins_root.join("guilds").exists() { break; }
                }
            }
            let mut registered_count = 0;
            for plugin in &gremioguilds.plugins {
                let guild_name = plugin.trim_end_matches(".py");
                let plugin_file = plugins_root.join(base_path).join(plugin);
                if !plugin_file.exists() {
                    warn!("⚠️ [V2] Guild plugin '{}' declared in TOML but missing on disk at {} -- skipping", guild_name, plugin_file.display());
                    continue;
                }

                let module_path = format!("{}.{}", base_path.replace("/", "."), guild_name);
                if !registry_raw.guilds.contains_key(guild_name) {
                    registry_raw.register_v2(guild_name, &module_path, false, None, &gremioguilds.name, gremioguilds.agents.clone());
                } else if let Some(g) = registry_raw.guilds.get_mut(guild_name) {
                    g.guild_id = Some(gremioguilds.name.clone());
                    g.agent_roles = gremioguilds.agents.clone();
                }
                if gremioguilds.always_on
                    && let Some(g) = registry_raw.guilds.get_mut(guild_name) {
                        g.always_on = true;
                    }
                registered_count += 1;
            }
            info!("📦 [V2] Loaded gremio '{}' from {} with {}/{} verified plugins, {} agents",
                  gremioguilds.name, base_path, registered_count, gremioguilds.plugins.len(), gremioguilds.agents.len());
        }
        info!("📦 [V2] Legacy fallback path: {}", legacy_path);
    }

    // D-104: referencia `vault:<nombre>` en `headers`/`env` de servidores MCP externos.
    // El valor se resuelve SOLO en memoria: no se reescribe la config ni se loguea.
    // Fail-closed: si el secreto no existe, el servidor NO se registra (nunca con
    // una cabecera vacía) y queda un warn con el nombre del secreto.
    let vault_ctx = prepare_vault_for_external_mcp(&config);

    for ext in config.external_mcp.iter() {
        if !ext.active {
            info!("⏭️ [external_mcp] '{}' skipped (active=false)", ext.name);
            continue;
        }
        let headers = match resolve_vault_map(&vault_ctx, &ext.name, &ext.headers) {
            Ok(h) => h,
            Err(e) => {
                warn!("⛔ [external_mcp] '{}' no arranca: {}", ext.name, e);
                continue;
            }
        };
        let env = match resolve_vault_map(&vault_ctx, &ext.name, &ext.env) {
            Ok(e2) => e2,
            Err(e) => {
                warn!("⛔ [external_mcp] '{}' no arranca: {}", ext.name, e);
                continue;
            }
        };
        if ext.command.is_none()
            && let Some(url) = &ext.url {
                // URL-only entry → remote HTTP/SSE MCP server
                registry_raw.register_http_mcp(
                    &ext.name,
                    url,
                    headers.clone().unwrap_or_default(),
                    ext.timeout_ms,
                    ext.allowed_hosts.clone(),
                );
                continue;
            }
        // Has a command → stdio-based external MCP
        registry_raw.register_external(
            &ext.name,
            ext.command.as_deref().unwrap_or(""),
            ext.args.clone().unwrap_or_default(),
            ext.cwd.clone().map(PathBuf::from),
            env.clone(),
            ext.timeout_ms,
            ext.command_sha256.clone(),
            config.security.require_external_mcp_pin,
        );
    }

    if let Err(e) = registry_raw.discover_guilds() {
        warn!("⚠️ Guild discovery failed during startup: {}", e);
    }

    // WS5 — System State Snapshot: one canonical, hash-addressed identity of
    // the running system, computed from LIVE surfaces (loaded config + post-
    // discovery registry + Silva schema version) before anything can observe
    // the process. Exposed in /health (verbose) and stamped into every
    // guild_audit_log row — benchmark/audit ambiguity about "what system
    // produced this result" resolves by citing snapshot ID, not memory.
    let silva_schema_version = std::path::Path::new(&config.silva.db_path)
        .exists()
        .then(|| tylluan_kernel::config::open_db(std::path::Path::new(&config.silva.db_path)).ok())
        .flatten()
        .and_then(|conn| conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0)).ok());
    tylluan_kernel::router::system_snapshot::set_global(
        tylluan_kernel::router::system_snapshot::SystemSnapshot::compute(
            &config,
            Some(&registry_raw),
            silva_schema_version,
        ),
    );
    if let Some(snap) = tylluan_kernel::router::system_snapshot::global() {
        info!("📸 System snapshot {} (schema {:?}, {} guilds in capability surface)",
            snap.id(), snap.schema_version, registry_raw.guilds.len());
    }

    // Start Registry Actor
    // Wrap registry in Arc<RwLock<>> so it can be SHARED between the actor
    // (which serializes mutations via messages) and TylluanServer (which still
    // uses direct .read().await/.write().await for legacy paths).
    let registry_arc = Arc::new(RwLock::new(registry_raw));
    // U-DEMANDA (T6581): el ServiceManager se crea antes que el actor para
    // inyectarlo: los guilds lazy arrancan antes su servicio on-demand.
    let service_manager = Arc::new(ServiceManager::new());
    let (registry_actor, registry) = RegistryActor::new(registry_arc.clone());
    let registry_actor = registry_actor.with_services(service_manager.clone(), config.services.clone());
    bg_spawn!(background_tasks, "registry-actor", "Procesos y guilds", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        registry_actor.run().await;
    });

    // Periodic guild metrics persistence (every 60 seconds)
    let metrics_reg = registry_arc.clone();
    bg_spawn!(background_tasks, "metrics-interval", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("metrics-interval", 60);
        tylluan_kernel::runtime::tasks::global().beat("metrics-interval");
            if let Err(e) = metrics_reg.read().await.persist_metrics().await {
                tracing::warn!("⚠️ Failed to persist guild metrics: {}", e);
            }
        }
    });

    // ─── Initialize Kernel Doctor ───────────────────────────────────
    let doctor = Arc::new(Doctor::new(
        registry_arc.clone(),
        silva.clone(),
        curriculum.clone(),
    ));

    // Doctor background task: run diagnostic every 60s (reduce CPU from spam)
    let doctor_bg = doctor.clone();
    let doc_token = CancellationToken::new();
    let doc_token_inner = doc_token.clone();
    bg_spawn!(background_tasks, "doc-token-guard", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Wait, async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        tylluan_kernel::runtime::tasks::global().set_interval("doc-token-guard", 60);
        loop {
            tokio::select! {
                _ = doc_token_inner.cancelled() => {
                    info!("🩺 Doctor background task stopping...");
                    break;
                }
                _ = interval.tick() => {
                    let _ = doctor_bg.diagnose().await;
                    tylluan_kernel::runtime::tasks::global().beat("doc-token-guard");
                }
            }
        }
    });

    // Keep doc_token alive until shutdown (moved to shutdown scope below)
    let _doc_token_guard = doc_token;

    // ─── Initialize Auxiliary Service Manager ────────────────────────
    // (Arc creado antes, junto al RegistryActor: U-DEMANDA T6581)
    if let Err(e) = service_manager.spawn_configured_services(&config.services).await {
        warn!("⚠️ Some auxiliary services failed to start: {}", e);
    }
    service_manager.start_watchdog(config.services.clone());

    // IVF warm-up: build centroids if >50 embeddings and table empty (non-blocking)
    {
        let silva_ivf = silva.clone();
        bg_spawn!(background_tasks,  "ivf-consolidate-once", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            match silva_ivf.consolidate_ivf_index().await {
                Ok(r) if !r.skipped => info!("🔬 IVF warm-up: {} centroids in {}ms", r.n_centroids, r.elapsed_ms),
                Ok(_) => {},
                Err(e) => warn!("🔬 IVF warm-up failed: {}", e),
            }
        });
    }

    // IVF staleness watcher: rebuild every 6h if graph has grown >10% since last build
    {
        let silva_ivf = silva.clone();
        bg_spawn!(background_tasks, "ivf-interval", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(6 * 3600));
        tylluan_kernel::runtime::tasks::global().set_interval("ivf-interval", 21600);
            interval.tick().await;
            loop {
                interval.tick().await;
                tylluan_kernel::runtime::tasks::global().beat("ivf-interval");
                match silva_ivf.consolidate_ivf_index().await {
                    Ok(r) if !r.skipped => info!("🔬 IVF periodic rebuild: {} centroids in {}ms", r.n_centroids, r.elapsed_ms),
                    Ok(_) => {},
                    Err(e) => warn!("🔬 IVF periodic rebuild failed: {}", e),
                }
            }
        });
    }

    // U-BACKUP-AUTO (T7474): backup_all tenia definicion pero NINGUN call site
    // (hallazgo ronin-2: por eso no habia nada que restaurar en data/backups).
    // Programado cada 24h: un slot por dia de la semana (rotacion de 7 dias ya
    // existente). D6: el primer ciclo NO es «24h tras arrancar» (un kernel
    // reiniciado a diario no copiaba nunca): manda la edad del manifiesto
    // mas reciente (sin manifiesto, a los 5 min de arrancar; vencido, al
    // minuto). Un ciclo incompleto devuelve Err y se registra como error,
    // pero JAMAS rompe el arranque ni el kernel en marcha (tarea de fondo
    // aislada); en instalacion nueva sin bases aun, backup_all aplaza el
    // ciclo sin manifiesto en vez de fallar.
    {
        let backup_mgr = tylluan_kernel::memory::backup::BackupManager::new();
        let (initial_secs, interval_secs) = backup_mgr.schedule();
        bg_spawn!(background_tasks, "backup-interval", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            let mut interval = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(initial_secs),
                Duration::from_secs(interval_secs),
            );
            tylluan_kernel::runtime::tasks::global().set_interval("backup-interval", interval_secs);
            loop {
                interval.tick().await;
                tylluan_kernel::runtime::tasks::global().beat("backup-interval");
                if let Err(e) = backup_mgr.backup_all().await {
                    tracing::error!("🛑 Scheduled backup failed/incomplete: {}", e);
                }
            }
        });
    }

    // Shared health signal: false → /health returns warming_up, true → ok
    let health_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // ─── Grant Registry (M30-P3) ──────────────────────────────────
    tylluan_kernel::security::grants::init();
    tylluan_kernel::security::grants::init_plan_store();
    tylluan_kernel::security::grants::spawn_reaper();

    // ─── Initialize MCP Server ──────────────────────────────────────
    // TylluanServer uses the shared Arc<RwLock<GuildRegistry>> for legacy direct
    // access; the actor-pattern handle (`registry`) flows separately to HTTP.
    let node_router = AgentNodeRouter::new(tokio::sync::broadcast::channel(1).0);
    let mut server = TylluanServer::new(
        registry_arc.clone(),
        matcher.clone(),
        silva.clone(),
        mailbox.clone(),
        doctor.clone(),
        node_router.clone(),
    );
    if let Some(ref ap) = agent_profiles {
        server.agent_profiles = Some(ap.clone());
    }
    // Share the same HormoneSystem instance between matcher and server
    server.hormones = hormones_shared.clone();
    // D-160 f2: el server usa el MISMO slot que el worker, para que la recarga y
    // la liberación sean sobre el mismo estado.
    server.reranker = reranker_slot.clone();
    if let Some(r) = reranker {
        reranker_slot.install(r);
    }
    // D2: el loader se instala siempre que la config lo quiere, tambien si la
    // carga inicial fallo (dylib/pesos): antes un fallback al arrancar era
    // para siempre, aunque el operador arreglara la causa sin reiniciar.
    if config.silva.reranker_enabled {
        let rerank_device = engine_device.clone();
        reranker_slot.set_loader(std::sync::Arc::new(move || {
            RerankEngine::load_with_device(&rerank_device)
        }));
    }
    server.agent_memory = Some(Arc::new(AgentMemoryManager::new(silva.clone(), 20)));
    server.coloquio = Some(coloquio.clone());
    server.low_memory_mode = low_memory_mode;
    server.recall_cascade_enabled = config.silva.cascade_enabled;
    server.recall_exclude_action_echo = config.silva.recall_exclude_action_echo;
    server.coherence_gate_hybrid_enabled = config.security.coherence_gate_hybrid_enabled;
    server.coherence_gate_semantic_scope = config.security.coherence_semantic_scope.clone();
    server.dcr_policy = config.silva.dcr_policy.clone();
    server.deep_eval_enabled = config.eval.deep_eval_enabled;
    server.deep_eval_interval_hours = config.eval.deep_eval_interval_hours;
    server.slm_society_eval_enabled = config.eval.slm_society_eval_enabled;
    server.slm_society_eval_interval_hours = config.eval.slm_society_eval_interval_hours;
    // Honest abstention floor (opt-in): scaled x1000 for the atomic.
    silva.set_abstain_floor_x1000((config.silva.recall_abstain_min_score * 1000.0) as i64);
    // MLP scorer: optional ONNX model for learned complexity scoring
    let models_dir = data_dir.join("models");
    std::fs::create_dir_all(&models_dir).ok();
    let mlp_scorer = tylluan_kernel::mlp::MlpScorer::new(&models_dir);
    server.set_mlp(mlp_scorer, data_dir);
    server.expose_guild_tools = config.nexus.expose_guild_tools;
    server.set_decision_config(&config);

    // T-DSH-165 (F1): registro fiel append-only (episodes.db en el DATA_DIR).
    let episodes_path = data_dir.join(tylluan_kernel::memory::episodes::EPISODES_DB_NAME);
    match tylluan_kernel::memory::episodes::EpisodeLog::open(&episodes_path) {
        Ok(log) => server.set_episode_log(Arc::new(log)),
        Err(e) => tracing::warn!(
            "no se pudo abrir {} (registro de episodios desactivado): {}",
            episodes_path.display(),
            e
        ),
    }

    // Wire crash-safe journal from HttpState into TylluanServer
    let journal_path_buf = tylluan_kernel::config::data_file("journal.db");
    let journal_path = journal_path_buf.to_string_lossy().into_owned();
    if std::path::Path::new(&journal_path).exists() {
        match crate::transport::http::api_v1::api_journal::JournalDb::open(&journal_path) {
            Ok(j) => server.journal = Some(Arc::new(j)),
            Err(e) => tracing::warn!("⚠️ Failed to open journal.db: {}", e),
        }
    }

    // Shared budget for heavy background loops (reindexer, HNSW rebuild,
    // memory consensus): max concurrency + bounded wait (latency budget).
    // Prevents the 2026-08-30 GraphRAG failure class — unbounded background
    // jobs stacking and saturating CPU system-wide.
    // Created BEFORE the server is wired: the server gets a read-only handle
    // for the Scheduler's observation path, the loops below clone the same Arc.
    let background_budget = std::sync::Arc::new(
        tylluan_kernel::memory::background_budget::BackgroundBudget::new(
            config.memory.background_concurrency,
            config.memory.background_max_wait_secs,
        )
    );
    server.set_background_budget(background_budget.clone());

    // M31-P6: Wire JobQueue into TylluanServer and spawn background worker
    server.set_jobs(jobs.clone());
    if let Some(state) = crate::transport::server::background_jobs::BackgroundWorkerState::from_server(&server) {
        crate::transport::server::background_jobs::spawn_background_worker(state);
    }

    let server_arc = Arc::new(RwLock::new(server));
    let coloquio_for_fly = coloquio.clone(); // reserve clone for coloquio→SilvaDB flywheel

    // ─── HTTP Server FIRST — before guilds — for <2s /health ─────────
    // T999: reserved before the use_http block, which moves `coloquio`.
    let coloquio_for_version_check = coloquio.clone();
    let use_http = config.nexus.transport.contains(&"http".to_string())
        || config.nexus.transport.contains(&"sse".to_string());
    // D-46: la tarea HTTP publica aquí su resultado. Un fallo de bind debe
    // terminar el proceso (código 1) tras el shutdown limpio; antes se quedaba
    // vivo esperando en stdio aunque no hubiera puerto.
    let (http_status_tx, mut http_status_rx) =
        tokio::sync::watch::channel::<Option<String>>(None);
    if use_http {
        let host = config.nexus.host.clone();
        let port = config.nexus.port;
        let http_token = auth_token_opt.clone();
        let server_clone = server_arc.clone();
        let registry_for_http = registry.clone();
        let download_clone = download_tx.clone();
        let tunnel_wsl_url = tunnel_manager.wsl_url();
        let jobs_for_http = jobs.clone();
        let cancel_token_clone = cancel_token.clone();
        let health_for_http = health_ready.clone();
        tokio::spawn(async move {
            match transport::http::start_http_server_with_download(&host, port, config.nexus.port_retry_secs, http_token.clone(), config.nexus.dev_mode, Some(server_clone), registry_for_http.clone(), download_clone, tunnel_wsl_url, coloquio.clone(), jobs_for_http, cancel_token_clone, health_for_http, node_identity.clone()).await {
                Ok(()) => {
                    let _ = http_status_tx.send(None);
                }
                Err(e) => {
                    error!("�?O Universal Gateway: HTTP server error: {}", e);
                    let _ = http_status_tx.send(Some(e.to_string()));
                }
            }
        });
    }

    // ─── Startup version check (T999) — fire-and-forget, after HTTP ────
    // Checks the llama.cpp pin against the latest GitHub release and posts
    // to Coloquio ONLY on mismatch. Non-blocking, 10s timeout, silent on
    // any failure (no network / rate-limit / missing marker). Never
    // auto-updates — pin changes are a human decision.
    {
        bg_spawn!(background_tasks,  "version-check", "Red", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, tylluan_kernel::version_check::run_version_check(coloquio_for_version_check));
    }

    // ─── Core Guild Spawning (after HTTP) ────────────────────────────
    // Guilds start in background; /health returns warming_up until they finish.
    let core_reg = registry_arc.clone();
    let always_on_names: Vec<String> = config.guilds.core.always_on.clone();
    let health_guilds = health_ready.clone();
    let expose_guild_tools_warning = config.nexus.expose_guild_tools;
    let warning_server = server_arc.clone();
    bg_spawn!(background_tasks,  "always-on-guilds", "Procesos y guilds", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        for name in always_on_names {
            info!("🚀 [Startup] Spawning always-on guild: {}", name);
            if let Err(e) = core_reg.write().await.ensure_guild_running(&name).await {
                error!("❌ [Startup] Failed to spawn guild '{}': {}", name, e);
            }
        }
        if expose_guild_tools_warning {
            let exposed = warning_server.read().await.all_tools().await.len();
            warn!(
                "[SECURITY] nexus.expose_guild_tools=true: exposing {} MCP tools instead of the 6 CONTRACT-01 sovereign tools. This is an opt-in exception; keep it false in production.",
                exposed
            );
        }
        health_guilds.store(true, std::sync::atomic::Ordering::Release);
        info!("✅ [Startup] Always-on guilds loaded — /health now returns ok");
    });

    // ─── Warm Pool: pre-warm frequently-used lazy guilds ─────────────
    // These are spawned at boot (faster first-use) but CAN still be killed
    // by idle timeout — unlike always_on which is kept alive by the watchdog.
    let warm_names: Vec<String> = config.guilds.core.warm_pool.clone();
    if !warm_names.is_empty() {
        let warm_reg = registry_arc.clone();
        bg_spawn!(background_tasks,  "warm-pool", "Procesos y guilds", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            for name in warm_names {
                info!("🔥 [WarmPool] Pre-warming guild: {}", name);
                if let Err(e) = warm_reg.write().await.ensure_guild_running(&name).await {
                    warn!("⚠️ [WarmPool] Guild '{}' failed to pre-warm: {}", name, e);
                }
            }
        });
    }

    // ─── Background Model Download (instant start) ──────────────────
    if let Some(ref model_name) = bg_model_name {
        let bg_matcher = matcher.clone();
        let bg_silva = silva.clone();
        let bg_model = model_name.clone();
        let bg_device = config.inference.device.clone();
        let bg_model_inner = bg_model.clone();
        let hot_swap_target = bg_matcher.clone();
        bg_spawn!(background_tasks,  "model-download", "Inferencia", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            info!("📥 [Background] Downloading embedding model '{}'...", bg_model);
            let result = tokio::task::spawn_blocking(move || {
                hot_swap_target.hot_swap_engine(&bg_model_inner, &bg_device)
            }).await;
            match result {
                Ok(Ok(())) => {
                    info!("✅ [Background] Model '{}' loaded — hot-switched to semantic search.", bg_model);
                    // Keep the cascade's dense handle in sync with the hot-swap.
                    if let Some(eng) = bg_matcher.engine_arc() {
                        bg_silva.install_dense_engine(eng);
                    }
                    // T1277-D: refresh the expected fingerprint so the gate
                    // judges rows against the NEW engine after the hot-swap.
                    bg_silva.set_expected_embedding_from_dense_engine();
                    // Cache correction: with the query-embedding cache wired at
                    // the search_hybrid choke point (ff205b1), every recall path
                    // now caches — a stale cache after model swap would serve
                    // old-model vectors to ALL callers, not just handler_recall.
                    bg_silva.query_embed_cache.invalidate();
                }
                Ok(Err(e)) => warn!("⚠️ [Background] Model '{}' failed to load: {}", bg_model, e),
                Err(e) => warn!("⚠️ [Background] Spawn error for '{}': {}", bg_model, e),
            }
        });
    }

    // Try to spawn external MCP servers (non-blocking)
    let ext_mcps = config.external_mcp.clone();
    let ext_reg = registry_arc.clone();
    bg_spawn!(background_tasks,  "external-mcps", "Procesos y guilds", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        for ext in ext_mcps {
            if !ext.active {
                info!("⏭️ [Startup] External MCP '{}' skipped (active=false)", ext.name);
                continue;
            }
            let ext_name = ext.name.clone();
            info!("🚀 [Startup] Spawning external MCP: {}", ext_name);
            if let Err(e) = ext_reg.write().await.ensure_guild_running(&ext_name).await {
                warn!("⚠️ External MCP '{}' failed to spawn: {}", ext_name, e);
            }
        }
    });

    // DEPRECATED: decay_half_life_hours no longer affects real decay — FSRS-5
    // per-node stability governs retrievability (decay.rs). Kept for config
    // compatibility; warn once at startup if a non-default value is set.
    if config.silva.decay_half_life_hours != tylluan_kernel::config::default_decay_half_life_hours() {
        warn!(
            "⚠️ [Startup] config `silva.decay_half_life_hours` = {} is IGNORED: memory decay is FSRS-driven (per-node stability). Remove the key from tylluan.toml.",
            config.silva.decay_half_life_hours
        );
    }
    let _reaper = lifecycle::start_lifecycle_reaper_with_silva(
        registry_arc.clone(),
        60,
        Some(silva.clone()),
    );
    let _supervisor = tylluan_kernel::registry::supervisor::start_supervisor(registry_arc.clone(), 10);

    info!("🛠️ Starting transports...");
    // ─── Start Transports ───────────────────────────────────────────
    let use_http = config.nexus.transport.contains(&"http".to_string())
        || config.nexus.transport.contains(&"sse".to_string());

    if use_http {
        let host = config.nexus.host.clone();
        let port = config.nexus.port;
        let _ = host.clone(); // used by mDNS and sharing policy below

        info!("🌐 UNIVERSAL GATEWAY: Initializing HTTP transport (Streamable HTTP: /mcp)...");
        info!("   📍 Standard Endpoints: /health, /mcp (Streamable HTTP), /api/v1, /discovery");
        info!("   ⚠️  El transporte SSE heredado no se recomienda a clientes nuevos: usa /mcp y manda la credencial por la cabecera Authorization, nunca por la URL");
        
        if host == "0.0.0.0" {
            info!("   💡 WSL/External Access: Enabled. Connect from WSL using your Windows Host IP.");
            info!("   👉 Tip: Run 'grep -m 1 nameserver /etc/resolv.conf' in WSL to find the IP.");
        } else {
            info!("   🔒 Local-Only: Gateway restricted to localhost ({}).", host);
        }

        // mDNS is opt-in — disabled by default (config.mdns.advertise / discover)
        if config.mdns.advertise {
            tylluan_kernel::transport::mdns::start_mdns_advertiser(port);
        } else {
            info!("📢 mDNS advertiser disabled (set mdns.advertise = true to enable)");
        }

        if config.mdns.discover {
            let mdns_config = Arc::new(RwLock::new(config.clone()));
            let mdns_config_path = if Path::new("tylluan.toml").exists() {
                Some(PathBuf::from("tylluan.toml"))
            } else {
                None
            };
            tylluan_kernel::transport::mdns::start_mdns_discovery(port, mdns_config, mdns_config_path);
        } else {
            info!("🔍 mDNS discovery disabled (set mdns.discover = true to enable)");
        }

        // Sharing policy background task (M6)
        {
            let config = Arc::new(RwLock::new(config.clone()));
            let silva = silva.clone();
            bg_spawn!(background_tasks, "coloquio-loop", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(300)).await;
        tylluan_kernel::runtime::tasks::global().set_interval("coloquio-loop", 300);
        tylluan_kernel::runtime::tasks::global().beat("coloquio-loop");
                    let cfg = config.read().await;
                    if !cfg.sharing.enabled {
                        let _ = silva.reset_all_shareable().await;
                        continue;
                    }
                    let min_w = cfg.sharing.min_weight;
                    let min_h = cfg.sharing.min_activity_hours;
                    let types = cfg.sharing.node_types.clone();
                    drop(cfg);
                    let _ = silva.apply_sharing_policy(min_w, min_h, &types).await;
                }
            });
        }

        // Background job processor for episodic_index
        let jobs_clone = jobs.clone();
        let silva_clone = silva.clone();
        let matcher_clone = matcher.clone();
        bg_spawn!(background_tasks, "blackboard-loop", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        tylluan_kernel::runtime::tasks::global().set_interval("blackboard-loop", 2);
        tylluan_kernel::runtime::tasks::global().beat("blackboard-loop");
                if let Ok(Some(job)) = jobs_clone.claim_next("episodic_index") {
                    info!("Processing job: {} ({})", job.id, job.task_type);
                    if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&job.payload) {
                        let channel_id = payload.get("channel_id").and_then(|v| v.as_str()).unwrap_or("");
                        let author = payload.get("author_id").and_then(|v| v.as_str()).unwrap_or("unknown");
                        let content = payload.get("content").and_then(|v| v.as_str()).unwrap_or("");
                        let content_trimmed = content.trim();
                        let is_meaningful = content_trimmed.len() > 50 && content_trimmed.contains(char::is_alphanumeric);
                        let is_mision_activa = channel_id == "mision-activa";
                        let is_trazas_tareas = channel_id == "trazas-tareas";
                        let is_meta = channel_id == "meta" || channel_id == "general";
                        let has_target_prefix = content_trimmed.starts_with('[')
                            || content_trimmed.starts_with("TRAZA")
                            || content_trimmed.starts_with("M17-");

                        if is_meaningful && (is_mision_activa || is_trazas_tareas || is_meta || has_target_prefix) {
                            let local_date = chrono::Local::now().format("%Y-%m-%d").to_string();
                            let mgr = tylluan_kernel::memory::agent_memory::AgentMemoryManager::new(silva_clone.clone(), 20);
                            let formatted_content = format!("el {local_date}: {content}");
                            let node_id = mgr.record_memory(author, &formatted_content, 1.2).await;
                            let tagged_text = format!("[{author}] {formatted_content}");
                            let embedding = matcher_clone.engine()
                                .and_then(|e| e.embed(&tagged_text).ok()
                                    .map(|emb| (emb, e.engine_id())));
                            // F1 ROADMAP_O3:58: dual-write híbrido cerrado — el job escribe solo en
                            // SilvaDB (nodo vía record_memory + embedding aquí).
                            if let Some((emb, model_id)) = embedding {
                                let _ = silva_clone.save_embedding(&node_id, &emb, &model_id, None).await;
                            }
                            let agent_node_id = format!("agent:{author}");
                            let _ = silva_clone.add_edge(&agent_node_id, &node_id, "remembers", 0.9, "{}").await;
                        }
                    }
                    let _ = jobs_clone.mark_done(&job.id);
                }
            }
        });
    }

    let mut stdio_handle = None;
    if use_stdio {
        info!("📡 Starting MCP Stdio transport...");
        let server_stdio = server_arc.read().await.clone();
        let handle = tokio::spawn(async move {
            let (stdin, stdout) = io::stdio();
            if let Ok(service) = server_stdio.serve((stdin, stdout)).await {
                info!("📡 Stdio: client connected, waiting...");
                let _ = service.waiting().await;
                info!("📡 Stdio: client disconnected");
            }
        });
        stdio_handle = Some(handle);
    }

    info!("✅ TylluanNexus Kernel operational.");
    if !is_stdio {
        let display_host = if config.nexus.host == "0.0.0.0" { "127.0.0.1" } else { &config.nexus.host };
        eprintln!("  [OK] Kernel operational — http://{}:{}", display_host, config.nexus.port);
        eprintln!("  [OK] Health: http://{}:{}/health", display_host, config.nexus.port);
        eprintln!("  [OK] Discovery: http://{}:{}/discovery", display_host, config.nexus.port);
        if config.nexus.dev_mode {
            eprintln!("  [!] dev_mode=true — authentication disabled");
        }
        eprintln!("  Press Ctrl+C to stop.");
        if let Some(wsl_url) = tunnel_manager.wsl_url() {
            eprintln!("  🌉 WSL clients: {wsl_url}");
        }
        eprintln!();
    }

    // ─── Routing Anchor Auto-Seed + Warmup ──────────────────────────
    // Phase 1 (immediate): reads routing_anchors_seed.jsonl and upserts any
    //   new/changed anchors into SilvaDB — idempotent, safe on every restart.
    // Phase 2 (after BGE-M3 ready): re-generates embeddings for any anchor
    //   nodes that are missing them. Zero manual steps required.
    {
        let silva_warmup = silva.clone();
        let matcher_warmup = matcher.clone();
        let embedding_model = config.memory.embedding_model.clone();
        let warm_start_enabled = config.silva.embed_warm_start;
        let budget_warm = background_budget.clone();
        bg_spawn!(background_tasks,  "seed-corpus", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            // T-DSH-176: corpus embebido desde assets/ (tracked) con
            // data/routing_anchors_seed.jsonl como sobrescritura opcional.
            let (seed_content, seed_source) =
                tylluan_kernel::memory::anchor_seed::anchor_seed_corpus();
            let entries = tylluan_kernel::memory::anchor_seed::parse_anchors(&seed_content);
            let mut upserted = 0usize;
            for entry in &entries {
                let _ = silva_warmup
                    .upsert_routing_anchor(&entry.guild, &entry.intent, &entry.source, None)
                    .await;
                upserted += 1;
            }
            info!(
                "Anchor seed: {} entries synced (source: {})",
                upserted, seed_source
            );

            // ── Phase 2: wait for BGE-M3, then reembed missing nodes ──
            let no_embedding = embedding_model == "none"
                || embedding_model.is_empty();
            if no_embedding {
                info!("🌱 Embedding model disabled — skipping anchor warmup");
            } else {
                let mut engine_arc: Option<Arc<tylluan_kernel::router::embeddings::EmbeddingEngine>> = None;
                for attempt in 0..90u32 {
                    if let Some(arc) = matcher_warmup.engine_arc() {
                        engine_arc = Some(arc.clone());
                        break;
                    }
                    if attempt % 15 == 0 && attempt > 0 {
                        info!("🌱 Anchor warmup: waiting for BGE-M3... ({}s elapsed)", attempt * 2);
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                match engine_arc {
                    None => warn!("⚠️ Anchor warmup: BGE-M3 not available after 3min — anchor routing degraded"),
                    Some(engine) => {
                        match silva_warmup.reembed_anchors(&engine).await {
                            Ok(0) => info!("🌱 Routing anchors: all embeddings present"),
                            Ok(n) => info!("🌱 Routing anchors warmed: {} embeddings generated", n),
                            Err(e) => warn!("⚠️ Anchor reembed failed: {}", e),
                        }
                        // ADR-017 F1: LRU warm-start de las descripciones de
                        // guild del catálogo (config-gated, detrás del
                        // background budget): puebla el LRU del engine y el
                        // query_embed_cache para que el fallback semántico de
                        // tylluan_do no pague ONNX en caliente. Skip-if-busy:
                        // si otro job pesado arrancó antes, el warm cede su
                        // turno (mismo patrón que reindexer/HNSW/consensus).
                        if warm_start_enabled {
                            let Some(_bg) = budget_warm.acquire().await else {
                                warn!("⚠️ Embed warm-start skipped: background budget busy at boot");
                                return;
                            };
                            let catalog = tylluan_kernel::router::catalog::builtin_catalog();
                            let mut warmed = 0usize;
                            for g in &catalog {
                                let text = format!("{}: {}", g.name, g.description);
                                if tokio::task::block_in_place(|| engine.embed(&text)).is_ok() {
                                    warmed += 1;
                                }
                                let key = text.clone();
                                let text_inner = text.clone();
                                let engine_q = engine.clone();
                                let _ = tokio::task::block_in_place(|| {
                                    silva_warmup
                                        .query_embed_cache
                                        .get_or_embed(&key, move |_| Ok(engine_q.embed_query(&text_inner).unwrap_or_default()))
                                });
                            }
                            info!("🌱 Embed warm-start: {}/{} guild descriptions embedded", warmed, catalog.len());
                        }
                    }
                }
            }
        });
    }

    // ─── M22-3 + D3: re-embed al arrancar ─────────────────────────────────
    // M22 destila episode/lesson antiguos; D3 vectoriza por lotes con
    // checkpoint TODA la memoria sin vector (antes: si el motor aún se
    // estaba descargando a los 5 s, «M22 re-embed failed: no embedding
    // engine available» y los antiguos quedaban solo por BM25).
    {
        let silva_re = Arc::clone(&silva);
        let matcher_re = Arc::clone(&matcher);
        let embeddings_configurados = !config.memory.embedding_model.is_empty()
            && config.memory.embedding_model != "none"
            && config.memory.vector_dimensions != 0;
        let reembed_skip_types = config.memory.reindex_skip_types.clone();
        bg_spawn!(background_tasks,  "retro-link-5s", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            if !embeddings_configurados {
                info!("📀 Re-embed: embeddings apagados por configuración (solo palabras exactas); nada que vectorizar");
                return;
            }
            // Esperar al motor (descarga en segundo plano incluida), como
            // el warmup de anchors: hasta 3 min antes de declarar degradado.
            let mut engine = None;
            for _ in 0..90u32 {
                if let Some(arc) = matcher_re.engine_arc() {
                    engine = Some(arc);
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let Some(engine) = engine else {
                warn!("⚠️ Re-embed: sin motor de embeddings tras 3 min; la memoria antigua sigue solo por palabras exactas (health: embeddings=degradado)");
                return;
            };
            match crate::transport::server::handler_do::re_embed_legacy_nodes(&silva_re, &matcher_re).await {
                Ok(n) => info!("📀 M22 re-embed: {} episode/lesson nodes distilled", n),
                Err(e) => warn!("⚠️ M22 re-embed failed: {}", e),
            }
            let modelo = engine.engine_id();
            let modelo_hash = engine.engine_hash();
            let engine_lotes = engine.clone();
            match tylluan_kernel::memory::silva::reembed::reembed_sin_vector_por_lotes(
                &silva_re,
                &modelo,
                modelo_hash.as_deref(),
                &reembed_skip_types,
                32,
                None,
                Duration::from_millis(100),
                move |textos| {
                    let engine = engine_lotes.clone();
                    async move { engine.embed_batch_coalesced_async(textos).await }
                },
            )
            .await
            {
                Ok(r) => {
                    info!(
                        "📀 D3 re-embed sin vector: {} guardados, {} fallidos, {} lotes{}; cobertura {:.1}% -> {:.1}% ({}/{} con vector)",
                        r.guardados,
                        r.fallidos,
                        r.lotes,
                        if r.reanudado_desde.is_some() { " (reanudado de checkpoint)" } else { "" },
                        r.cobertura_antes.porcentaje(),
                        r.cobertura_despues.porcentaje(),
                        r.cobertura_despues.con_vector,
                        r.cobertura_despues.total,
                    );
                    if r.cobertura_despues.sin_vector > 0 {
                        warn!(
                            "⚠️ D3 re-embed: quedan {} recuerdos sin vector (solo palabras exactas); se reintentan en el próximo arranque",
                            r.cobertura_despues.sin_vector
                        );
                    }
                }
                Err(e) => warn!("⚠️ D3 re-embed sin vector falló: {e}; el checkpoint conserva el progreso para el próximo arranque"),
            }
        });
    }

    // ─── M24/A1-bis: one-shot collapse of legacy duplicate summaries ──
    {
        let silva_cl = Arc::clone(&silva);
        bg_spawn!(background_tasks,  "retro-link-20s", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let rag = tylluan_kernel::memory::graph_rag::GraphRagManager::new(silva_cl);
            match rag.collapse_legacy_summaries().await {
                Ok(n) => info!("🧹 M24 collapse: {} legacy duplicate summaries merged", n),
                Err(e) => warn!("⚠️ M24 collapse failed: {}", e),
            }
        });
    }

    // ─── Hormone Tick (exponential decay every 5s) ──────────────────
    let hormone_server = server_arc.clone();
    bg_spawn!(background_tasks, "hormones", "Coordinacion", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        tylluan_kernel::runtime::tasks::global().set_interval("hormones", 5);
        static TICK_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        loop {
            interval.tick().await;
            tylluan_kernel::runtime::tasks::global().beat("hormones");
            let s = hormone_server.read().await;
            if let Ok(mut h) = s.hormones.lock() {
                h.tick();
            }
            
            let tick = TICK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if tick.is_multiple_of(60) && tick > 0
                && let Some(c_mutex) = s.matcher.curriculum() {
                    let state_json = if let Ok(c) = c_mutex.lock() {
                        Some(c.serialize_state().to_string())
                    } else {
                        None
                    };
                    if let Some(json_str) = state_json {
                        let _ = s.silva.upsert_node(
                            "__curriculum_state__",
                            "system",
                            "Curriculum Thompson sampling state",
                            &json_str,
                        ).await;
                        let _ = s.silva.set_weight("__curriculum_state__", 999.0).await;
                    }
                }
        }
    });

    // Biological decay scheduler (respects config)
    let silva_decay = silva.clone();
    let decay_enabled = config.silva.decay_enabled;
    bg_spawn!(background_tasks, "memory-decay", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        if !decay_enabled {
            info!("🌲 SilvaDB: Biological decay is DISABLED by config.");
            return;
        }
        let mut decay_interval = tokio::time::interval(Duration::from_secs(300));
        loop {
            decay_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("memory-decay", 300);
        tylluan_kernel::runtime::tasks::global().beat("memory-decay");
            let silva_inner = silva_decay.clone();
            let guard = GuardedTask::new("Memory Decay", Duration::from_secs(60));
            let _ = guard.run(async move {
                silva_inner.apply_decay().await.map(|_| ())?;
                Ok::<(), anyhow::Error>(())
            }).await;
        }
    });

    // Coloquio→SilvaDB flywheel: background ingestion of coloquio turns into long-term memory
    let coloquio_fly = coloquio_for_fly.clone();
    let silva_fly = silva.clone();
    let matcher_fly = matcher.clone();
    bg_spawn!(background_tasks, "flywheel", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut fly_interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            fly_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("flywheel", 60);
        tylluan_kernel::runtime::tasks::global().beat("flywheel");
            // T-DSH-166: marca de agua persistente en silva_kv (por canal),
            // consulta `turn >` y relectura que no resucita el peso decaido.
            // U-VECTORES: vectorizar al escribir si el motor ya esta listo,
            // para que el recuerdo nuevo se encuentre por significado en
            // este mismo tick (60 s) y no tras el reindexador (600 s).
            // Sin motor todavia, ingesta normal y lo recoge el reindexador.
            let resultado = match matcher_fly.engine_arc() {
                Some(engine) => {
                    let mut embedder = tylluan_kernel::memory::coloquio_flywheel::FlywheelEmbedder {
                        modelo: engine.engine_id(),
                        modelo_hash: engine.engine_hash(),
                        embed_batch: move |textos: Vec<String>| {
                            let engine = engine.clone();
                            async move { engine.embed_batch_coalesced_async(textos).await }
                        },
                    };
                    tylluan_kernel::memory::coloquio_flywheel::ingest_all_with_embedder(
                        &coloquio_fly, &silva_fly, &mut embedder,
                    ).await
                }
                None => tylluan_kernel::memory::coloquio_flywheel::ingest_all(&coloquio_fly, &silva_fly).await,
            };
            match resultado {
                Ok(0) => {}
                Ok(n) => tracing::debug!("Coloquio flywheel: {} turnos nuevos ingeridos", n),
                Err(e) => tracing::warn!("Coloquio flywheel: {}", e),
            }
        }
    });

    // Sovereign Agnostic Reindexer (detects model upgrades and re-indexes background)
    let silva_reindex = silva.clone();
    let matcher_reindex = matcher.clone();
    let budget_reindex = background_budget.clone();
    // T-DSH-138 (C-1): parametros configurables, defaults identicos a hoy.
    let reindex_per_tick = config.memory.reindex_nodes_per_tick;
    let reindex_tick_secs = config.memory.reindex_tick_secs;
    let reindex_skip_types = config.memory.reindex_skip_types.clone();
    // T-DSH-140 (ADR-025 R2): primera tarea migrada al TaskRegistry.
    tylluan_kernel::runtime::tasks::global().register("reindexer", "Memoria");
    bg_spawn!(background_tasks, "reindexer", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        // tokio::time::interval fires its FIRST tick immediately by default --
        // this reindexer would then compete for the shared embedding model
        // (Mutex-protected ONNX session) with real recall traffic right at
        // the moment a fresh kernel is most likely being tested. Measured
        // live (2026-09-07 CPU-only latency baseline): recall p50 across the
        // first ~24 calls after boot was >10s (reindex serializing against
        // real embeds) vs 639ms once past that window. interval_at delays
        // the first fire by the same 600s cadence, same pattern already used
        // for Retrolink Orphans below (10s startup delay).
        let mut reindex_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(reindex_tick_secs),
            Duration::from_secs(reindex_tick_secs),
        ); // 600s por defecto (toaster-friendly)
        loop {
            reindex_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("reindexer", reindex_tick_secs);
        tylluan_kernel::runtime::tasks::global().beat("reindexer");
            // Latency budget: skip this tick if the background budget is
            // exhausted (another heavy job holding permits > wait budget).
            let Some(_bg) = budget_reindex.acquire().await else { continue };
            let task_registry = tylluan_kernel::runtime::tasks::global();
            task_registry.mark_running("reindexer");
            silva_reindex.set_op_label("reindexer");

            let silva_inner = silva_reindex.clone();
            let matcher_inner = matcher_reindex.clone();
            // T-DSH-138: el closure async consume la lista en cada iteracion.
            let skip_types_inner = reindex_skip_types.clone();

            let guard = GuardedTask::new("Agnostic RE-INDEXING", Duration::from_secs(120));
            let _ = guard.run(async move {
                if let Ok(_count) = silva_inner.node_count().await {
                    // TUI update removed
                }

                if let Ok(_protected) = silva_inner.get_protected_nodes(20).await {
                    // TUI update removed
                }

                let maybe_engine: Option<Arc<EmbeddingEngine>> = matcher_inner.engine_arc();

                if let Some(engine) = maybe_engine {
                    let model_id = engine.engine_id();
                    let model_hash = engine.engine_hash();

                    let stale_nodes = silva_inner
                        .get_stale_embeddings(&model_id, model_hash.as_deref(), &skip_types_inner)
                        .await?;
                    if !stale_nodes.is_empty() {
                        info!("🧠 Agnostic Indexer: Found {} stale nodes. Re-indexing...", stale_nodes.len());
                        let batch_size: usize = 32;
                        let nodes_vec: Vec<&String> = stale_nodes.iter().take(reindex_per_tick).collect();
                        for chunk in nodes_vec.chunks(batch_size) {
                            let mut texts: Vec<String> = Vec::with_capacity(chunk.len());
                            let mut nodes: Vec<(String, String, String)> = Vec::with_capacity(chunk.len());
                            for node_id in chunk {
                                if let Ok(Some(node)) = silva_inner.get_node(node_id).await {
                                    let contextual = build_contextual_text(&node.metadata, &node.content);
                                    texts.push(contextual);
                                    nodes.push((node_id.to_string(), model_id.clone(), model_hash.clone().unwrap_or_default()));
                                }
                            }
                            if texts.is_empty() {
                                continue;
                            }
                            // Coalesced entry: when `embed_batching_enabled` is
                            // on, these texts join the shared EmbedBatcher
                            // window with concurrent recall traffic — ONE ONNX
                            // batch for both instead of the reindexer
                            // serializing against recall on the model Mutex
                            // (the contamination measured in the A/B baseline).
                            // When the flag is off it delegates to the
                            // blocking-pool batch (`embed_batch_async`), never
                            // the sync `embed_batch`: 2-8s of ONNX on the async
                            // worker would starve the runtime (live HTTP hang
                            // 2026-09-01 — even /health stopped answering).
                            match engine.embed_batch_coalesced_async(texts.clone()).await {
                                Ok(vectors) => {
                                    for (vector, (nid, mid, mhash_str)) in vectors.into_iter().zip(nodes.drain(..)) {
                                        let mhash_ref = if mhash_str.is_empty() { None } else { Some(mhash_str.as_str()) };
                                        // Await each write in sequence (T842-i):
                                        // the round must only close AFTER its
                                        // writes landed — the old fire-and-forget
                                        // tokio::spawn lost races against
                                        // shutdown/tick and left nodes stale
                                        // forever (the stuck 98/196 counter).
                                        // U-REINDEX-FK: si el nodo se borro a proposito
                                        // (poda/merge) entre get_node y este save, el FK
                                        // de node_embeddings lo convierte en skip a debug
                                        // dentro de save_embedding_o_skip_si_borrado, sin
                                        // la carrera del antiguo get_node posterior.
                                        // Otros errores siguen warn.
                                        match silva_inner.save_embedding_o_skip_si_borrado(&nid, &vector, &mid, mhash_ref).await {
                                            Ok(true) => {}
                                            Ok(false) => debug!("Re-index save skipped for {} (node deleted mid-batch; FK, benign race)", nid),
                                            Err(e) => warn!("Re-index save failed for {}: {:?}", nid, e),
                                        }
                                    }
                                }
                                Err(e) => warn!("Batch re-index error for {} nodes: {:?}", chunk.len(), e),
                            }
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            }).await;
            task_registry.mark_idle("reindexer");
        }
    });

    // HNSW index rebuild scheduler (runs every 10 minutes, only if >= threshold)
    let silva_hnsw = silva.clone();
    let budget_hnsw = background_budget.clone();
    bg_spawn!(background_tasks, "hnsw-rebuild", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut hnsw_interval = tokio::time::interval(Duration::from_secs(600));
        loop {
            hnsw_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("hnsw-rebuild", 600);
        tylluan_kernel::runtime::tasks::global().beat("hnsw-rebuild");
            let Some(_bg) = budget_hnsw.acquire().await else { continue };
            let silva_inner = silva_hnsw.clone();
            let guard = GuardedTask::new("HNSW Rebuild", Duration::from_secs(300));
            let _ = guard.run(async move {
                silva_inner.rebuild_hnsw_if_needed().await?;
                Ok::<(), anyhow::Error>(())
            }).await;
        }
    });

    // F3 — HybridMemory → SilvaDB one-way content migration (ROADMAP_O3).
    // First fire deferred 600s (same reasoning as the reindexer: a fresh
    // kernel must serve first recall quietly), budget-gated, GuardedTask-
    // protected, idempotent (silva_kv flag + per-doc `hybrid:` skip) so a
    // pass aborted by the guard resumes on a later tick. Deliberately
    // ONNX-free: dense BLOBs are copied byte-identically and the sparse
    // signature backfills through the Agnostic Reindexer afterwards.
    // F4: HybridMemory is no longer a kernel-wide handle — the job reopens
    // the legacy DB itself, and only when one actually exists on disk
    // (fresh installs must not get a brand-new empty tylluan.db created
    // just to migrate nothing).
    let silva_migrate = silva.clone();
    let hybrid_db_path = config.memory.db_path.clone();
    let matcher_migrate = matcher.clone();
    let budget_migrate = background_budget.clone();
    bg_spawn!(background_tasks, "embedding-migrate", "Inferencia", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut migrate_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(600),
            Duration::from_secs(600),
        );
        loop {
            migrate_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("embedding-migrate", 600);
        tylluan_kernel::runtime::tasks::global().beat("embedding-migrate");
            if tylluan_kernel::memory::hybrid_migration::migration_complete(&silva_migrate).await {
                return;
            }
            if !std::path::Path::new(&hybrid_db_path).exists() {
                return; // no legacy DB → nothing to migrate (stay idempotent)
            }
            let legacy = match HybridMemory::open(&hybrid_db_path) {
                Ok(m) => Arc::new(m),
                Err(e) => {
                    warn!("F3 legacy HybridMemory open failed ({}): {e:?}", hybrid_db_path);
                    return; // corrupt/locked legacy DB: don't spam every tick
                }
            };
            if let Err(e) = legacy.init().await {
                warn!("F3 legacy HybridMemory init failed: {e:?}");
                return;
            }
            let Some(_bg) = budget_migrate.acquire().await else { continue };
            let silva_inner = silva_migrate.clone();
            let memory_inner = legacy.clone();
            let model_name = matcher_migrate
                .engine_arc()
                .map(|e| e.engine_id())
                .unwrap_or_else(|| "unknown-engine".to_string());
            let guard = GuardedTask::new("F3 HYBRID→SILVA MIGRATION", Duration::from_secs(600));
            let result = guard
                .run(async move {
                    let report = tylluan_kernel::memory::hybrid_migration::migrate_hybrid_to_silva(
                        &silva_inner,
                        &memory_inner,
                        &model_name,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(report)
                })
                .await;
            match result {
                Ok(report) if report.failed == 0 => return, // flag written
                Ok(_) => {}                                 // partial pass → retry next tick
                Err(e) => warn!("F3 hybrid→silva migration pass failed: {e:?}"),
            }
        }
    });

    // Collective memory consensus scheduler (runs every 1 hour)
    // Optimized: Uses 60s tick instead of 1s to save CPU on toaster hardware
    let silva_consensus = silva.clone();
    let matcher_consensus = matcher.clone();
    let budget_consensus = background_budget.clone();
    bg_spawn!(background_tasks, "consensus", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut consensus_interval = tokio::time::interval(Duration::from_secs(60));
        let mut secs_to_consensus: u64 = 3600;
        tylluan_kernel::runtime::tasks::global().set_interval("consensus", 60);
        let silva_hub_consensus = silva_consensus;
        loop {
            consensus_interval.tick().await;
            tylluan_kernel::runtime::tasks::global().beat("consensus");
            
            if secs_to_consensus > 60 {
                secs_to_consensus -= 60;
            } else {
                secs_to_consensus = 3600;
                let Some(_bg) = budget_consensus.acquire().await else { continue };
                let silva_inner = silva_hub_consensus.clone();
                let embedding_engine = matcher_consensus.engine();
                let guard = GuardedTask::new("Memory Consensus", Duration::from_secs(120));
                let _ = guard.run(async move {
                    let engine = ConsensusEngine::new(silva_inner);
                    engine.consolidate_with_engine(None, embedding_engine.as_deref()).await.map(|_| ())?;
                    Ok::<(), anyhow::Error>(())
                }).await;
            }

        }
    });
    
    // ─── Retrolink Orphans (one-shot, 10s after startup) ──────────
    {
        let silva_retro = silva.clone();
        bg_spawn!(background_tasks,  "retro-link-10s", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            match silva_retro.retrolink_orphans(150, 0.25).await {
                Ok(n) => info!("🌿 retrolink_orphans: created {} new edges from orphan nodes", n),
                Err(e) => warn!("⚠️ retrolink_orphans failed: {}", e),
            }
        });
    }

    // ─── NightConsolidation (hourly: selective decay + agent memory consolidation) ──
    bg_spawn!(background_tasks, "night-consolidation", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, run_night_consolidation_loop(
        silva.clone(),
        agent_profiles.clone(),
        curriculum.clone(),
        server_arc.clone(),
        data_dir.to_path_buf(),
        matcher.clone(),
        config.night.clone(),
        config.silva.coloquio_retention_turns,
    ));


    // ─── P1: Periodic SQLite Maintenance ───────────────────────────
    // Performs PRAGMA wal_checkpoint(TRUNCATE) every 5 minutes for lean storage.
    let maint_silva = silva.clone();
    let maint_mailbox = mailbox.clone();
    let budget_maint = background_budget.clone();
    let guild_audit_retention_days = config.logging.guild_audit_retention_days;
    bg_spawn!(background_tasks, "maintenance", "Memoria", tylluan_kernel::runtime::shutdown::WaitPolicy::Skip, async move {
        let mut maint_interval = tokio::time::interval(Duration::from_secs(300));
        loop {
            maint_interval.tick().await;
        tylluan_kernel::runtime::tasks::global().set_interval("maintenance", 300);
        tylluan_kernel::runtime::tasks::global().beat("maintenance");
            // Latency budget: skip this tick if the background budget is
            // exhausted (same skip-if-busy pattern as reindexer/HNSW/consensus
            // above). WAL checkpoint can block on busy connections; it must
            // never queue unboundedly behind another heavy job.
            let Some(_bg) = budget_maint.acquire().await else { continue };
            info!("🧹 Running periodic SQLite maintenance (Checkpoints)...");
            
            if let Err(e) = maint_silva.checkpoint().await {
                warn!("⚠️ SilvaDB checkpoint failed: {}", e);
            }
            if let Err(e) = maint_mailbox.checkpoint().await {
                warn!("⚠️ Mailbox checkpoint failed: {}", e);
            }
            if guild_audit_retention_days > 0 {
                match tylluan_kernel::transport::server::handler_do::prune_guild_audit_log(
                    guild_audit_retention_days,
                ) {
                    Ok(n) if n > 0 => info!("🧹 Pruned {} old guild_audit_log rows", n),
                    Ok(_) => {}
                    Err(e) => warn!("⚠️ guild_audit_log retention failed: {}", e),
                }
            }
            // Prune dead nodes (weight < 0.05, excludes identity & agent_summary)
            let prune_silva = maint_silva.clone();
            tokio::spawn(async move {
                match prune_silva.prune_dead_nodes(0.05).await {
                    Ok(n) => { if n > 0 { info!("🧹 Pruned {} dead nodes", n); } }
                    Err(e) => warn!("⚠️ prune_dead_nodes failed: {}", e),
                }
            });
        }
    });

    // ─── P2: Sovereign Routine Subsystem (DISABLED - needs async_trait) ──────────
    // let mut routine_manager = tylluan_kernel::routine::RoutineManager::new();
    // routine_manager.register(Box::new(tylluan_kernel::routine::HealthCheckRoutine::new(registry.clone())));
    // routine_manager.register(Box::new(tylluan_kernel::routine::SummarizationRoutine::new(silva.clone())));
    // routine_manager.register(Box::new(tylluan_kernel::routine::CleanupRoutine::new(silva.clone())));
    // let routine_fut = routine_manager.start();
    // tokio::spawn(routine_fut);

    // ─── BLOCK 2: Main Application Loop (Headless Only) ──────────────────
    // D-46: una sola espera. Si el HTTP falló, `wait_for_shutdown` vuelve con
    // el error y se sale con código 1 después del shutdown limpio (antes el
    // proceso se quedaba vivo en stdio aunque no hubiera puerto).
    let http_failure = transport::http::wait_for_shutdown(
        stdio_handle,
        &mut http_status_rx,
        &cancel_token,
        use_http,
    )
    .await;
    if let Some(err) = &http_failure {
        error!("HTTP transport failed; shutting down: {err}");
        cancel_token.cancel();
    }

    // ─── Graceful Shutdown ──────────────────────────────────────────
    info!("🛑 Shutting down gracefully...");

    // Announce shutdown to coloquio so agents know the kernel is going down
    let commit = env!("TYLLUAN_GIT_COMMIT");
    let shutdown_msg = format!(
        "🛑 **TylluanNexus kernel apagándose** (v{} commit `{}`). Rebuild en progreso — reconectar en ~2 min.",
        env!("CARGO_PKG_VERSION"),
        &commit[..commit.len().min(8)]
    );
    let _ = coloquio_for_shutdown.post_message("mision-activa", "kernel", "system", &shutdown_msg, "{}").await;

    // 0a. Announce shutdown to the coloquio so agents know the service is going down
    let _ = coloquio_for_shutdown.post_message(
        "general", "system", "system",
        &format!(
            "[SHUTDOWN] Kernel apagandose limpiamente (v{} commit {}). Si era una ventana de despliegue, reintentad en ~60s.",
            env!("CARGO_PKG_VERSION"), env!("TYLLUAN_GIT_COMMIT")
        ),
        "{}",
    ).await;

    // 0b. Tear down tunnel rules (WSL portproxy cleanup)
    tunnel_manager.stop();

    // 1. Kill all active guilds (T-DSH-125/AUD-02: `reap_idle` solo recogia
    // guilds inactivos; aqui se paran EXPLICITAMENTE todos los que sigan vivos).
    // D4999: el apagado no puede quedarse colgado si el registro esta retenido.
    if let Some(statuses) = tylluan_kernel::transport::http::registro_con_limite(
        registry.status_all(),
        tylluan_kernel::transport::http::REGISTRO_TIMEOUT,
        "shutdown",
    )
    .await
    {
        let mut stopped = 0usize;
        for gs in &statuses {
            match registry.kill_guild(&gs.name).await {
                Ok(()) => stopped += 1,
                Err(e) => tracing::warn!("shutdown: no se pudo parar guild '{}': {e}", gs.name),
            }
        }
        if stopped > 0 {
            tracing::info!("shutdown: {} guild(s) activos parados explicitamente", stopped);
        }
    }
    registry.reap_idle().await;

    // 2. Shut down auxiliary services 
    service_manager.shutdown_all().await;

    // 3. Clean up PID file (anti-orphan) — resolve_pid_data_dir() is the single
    // owner of this resolution, shared with boot (which now sees the FINAL
    // effective port incl. --config/--port/stdio), so a test instance always
    // removes its own PID file, never a sibling's.
    let pid_file = resolve_pid_data_dir(if use_stdio { None } else { Some(config.nexus.port) })
        .join("tylluan-nexus.pid");
    let _ = std::fs::remove_file(&pid_file);

    info!("👋 TylluanNexus stopped. No orphan processes left.");
    // T-DSH-130 (ADR-025 R4/R6): deadline de join + corte duro opcional.
    // Hoy main no conserva los JoinHandle de las tareas de fondo (los
    // tokio::spawn no se guardan); la lista va vacia hasta el TaskRegistry
    // (ADR-025 R2), pero el deadline ya acota la espera y el corte duro evita
    // que el runtime siga vivo esperando hilos de ONNX/SQLite (T-DSH-123/125).
    let shutdown_deadline = tylluan_kernel::runtime::shutdown::ShutdownDeadline::start(
        config.runtime.shutdown_timeout_ms,
    );
    // doc_token es un token separado del maestro: se cancela aqui para que su
    // tarea (doc-token-guard, la unica Wait cooperativa) termine dentro del deadline.
    _doc_token_guard.cancel();
    let (pending, skipped) = shutdown_deadline.wait_for(background_tasks).await;
    let exit_code = if http_failure.is_some() { 1 } else { 0 };
    tylluan_kernel::runtime::shutdown::force_exit_after_shutdown(
        &pending,
        &skipped,
        exit_code,
        config.runtime.shutdown_force_exit,
    );

    // D-46: un fallo del HTTP es un fallo de arranque, no una parada normal.
    if http_failure.is_some() {
        std::process::exit(1);
    }
    Ok(())
}

// El ctx de NightConsolidation se construye argumento a argumento desde main;
// el octavo (coloquio_retention_turns, H-51) anade una clave de config leaf, no un nuevo subsistema.
#[allow(clippy::too_many_arguments)] // mirrors the PhaseContext field set 1:1 (H-51)
async fn run_night_consolidation_loop(
    silva: Arc<SilvaDB>,
    agent_profiles: Option<Arc<Mutex<AgentProfileStore>>>,
    curriculum: Arc<Mutex<CurriculumLearner>>,
    server: Arc<RwLock<TylluanServer>>,
    data_dir: PathBuf,
    matcher: Arc<GuildMatcher>,
    night_config: tylluan_kernel::config::NightConfig,
    coloquio_retention_turns: u64,
) {
    use tylluan_kernel::memory::night::{PhaseOrchestrator, PhaseContext, production_phases};

    // IdleLab is opt-in ([night] idle_lab_enabled, default false; ADR-007).
    let orchestrator = PhaseOrchestrator::new(
        production_phases(night_config.idle_lab_enabled),
        night_config.max_parallel_phases,
    );

    let ctx = PhaseContext {
        silva,
        agent_profiles,
        curriculum,
        server,
        data_dir,
        matcher,
        coloquio_retention_turns,
    };

    // AG-9: Subsequent cycles must not start until interval_secs (with a safe minimum
    // repose floor of 60s) has elapsed DESDE EL FIN del ciclo anterior, preventing the
    // continuous chaining of heavy phases in the same second without repose.
    let repose = Duration::from_secs(
        night_config.interval_secs.max(tylluan_kernel::memory::night::MIN_NIGHT_CONSOLIDATION_REPOSE_SECS)
    );
    // U-KERNEL-COLGADO-R2 (deep2, 14-dic): retardo del primer ciclo tras el boot
    // (ver FIRST_CYCLE_DELAY_SECS en memory/night). Sin el, el ciclo arranco en el
    // segundo 0 del arranque del 14-dic y sus fases retuvieron la unica conexion
    // SQLite (log 15:26:10.119 NightConsolidation starting; .131 sesiones perdidas;
    // cuelgue total a las 18:01 tras ~1h40m de degradacion).
    tylluan_kernel::memory::night::run_night_consolidation_loop_with_repose(
        orchestrator,
        ctx,
        std::time::Duration::from_secs(tylluan_kernel::memory::night::FIRST_CYCLE_DELAY_SECS),
        repose,
    ).await;
}

#[cfg(test)]
mod anti_orphan_tests {
    use super::*;

    fn decide_with(
        my_port: Option<u16>,
        file: Option<&str>,
        alive: &[u32],
        ports: &[(u32, Option<u16>)],
    ) -> (PeerDecision, Option<u32>) {
        decide_pid_action(
            my_port,
            move || file.map(|s| s.to_string()),
            move |pid| alive.contains(&pid),
            move |pid| ports.iter().find(|(p, _)| *p == pid).and_then(|(_, port)| *port),
        )
    }

    /// Paso 1 media TL 28-dic 18:11 (3) + devuelto 29-dic (4):
    /// identity.key que ya existia se endurece al arrancar solo si
    /// es del usuario actual (guarda de dueno en
    /// `endurecer_clave_existente`); la recien creada, como siempre.
    #[test]
    fn paso1_media_identity_existente_se_endurece_al_arrancar() {
        let src = include_str!("main.rs");
        assert!(
            src.contains(concat!("identity_", "existia")),
            "se distingue la identity existente de la nueva"
        );
        assert!(
            src.contains(concat!(
                "endurecer_clave_existente(&identity_",
                "path)"
            )),
            "la existente pasa por la guarda de dueno"
        );
        assert!(
            src.contains(concat!("harden_new_", "secret(&identity_path)")),
            "la nueva se endurece al crearla"
        );
    }

    #[test]
    fn missing_file_is_noop() {
        assert_eq!(decide_with(Some(47004), None, &[], &[]), (PeerDecision::NoFile, None));
    }

    #[test]
    fn empty_and_garbage_files_are_noop() {
        assert_eq!(decide_with(Some(47004), Some("   "), &[], &[]), (PeerDecision::NoFile, None));
        assert_eq!(decide_with(Some(47004), Some("not-a-pid"), &[], &[]), (PeerDecision::NoFile, None));
    }

    /// D192: el formato nuevo del PID file (segunda línea `instance=`) tiene que
    /// seguir leyéndose. Si alguien vuelve a `trim().parse::<u32>()`, este test
    /// cae con `NoFile` en vez de `Stale`.
    #[test]
    fn d192_pid_file_con_instancia_no_es_basura() {
        assert_eq!(
            decide_with(Some(47004), Some("1234\ninstance=lab\n"), &[], &[]),
            (PeerDecision::Stale, Some(1234))
        );
        assert_eq!(
            decide_with(Some(47004), Some("1234\ninstance=lab\n"), &[1234], &[(1234, Some(47004))]),
            (PeerDecision::SamePort, Some(1234))
        );
    }

    #[test]
    fn dead_pid_is_stale_and_cleanup_runs() {
        assert_eq!(
            decide_with(Some(47004), Some("1234"), &[], &[]),
            (PeerDecision::Stale, Some(1234))
        );
    }

    #[test]
    fn live_sibling_same_port_is_sameport_kill() {
        assert_eq!(
            decide_with(Some(47004), Some("1111"), &[1111], &[(1111, Some(47004))]),
            (PeerDecision::SamePort, Some(1111))
        );
    }

    #[test]
    fn incident_t1089_other_port_peer_is_untouched() {
        // Exact T1089 shape: test kernel with port 47009 sees prod's PID file
        // pointing at prod (47004) -> peer is live on a different port, so it
        // must not be killed and the file must not be overwritten.
        assert_eq!(
            decide_with(Some(47009), Some("37052"), &[37052], &[(37052, Some(47004))]),
            (PeerDecision::OtherPort, None)
        );
    }

    #[test]
    fn incident_t1089_live_peer_undeterminable_port_is_fail_closed() {
        // The 2026-10-11 --version case shape: we cannot read the peer's port.
        assert_eq!(
            decide_with(Some(47009), Some("37052"), &[37052], &[(37052, None)]),
            (PeerDecision::UnknownPeer, None)
        );
    }

    #[test]
    fn our_port_unknown_is_fail_closed() {
        assert_eq!(
            decide_with(None, Some("37052"), &[37052], &[(37052, Some(47004))]),
            (PeerDecision::UnknownPeer, None)
        );
    }

    #[test]
    fn info_only_invocations_print_and_never_boot() {
        let a = |argv: &[&str]| argv.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let v = early_info_output(&a(&["tylluan-nexus", "--version"])).expect("--version prints");
        assert!(v.contains(env!("CARGO_PKG_VERSION")));
        assert!(early_info_output(&a(&["tylluan-nexus", "-V"])).is_some());
        let h = early_info_output(&a(&["tylluan-nexus", "--help"])).expect("--help prints");
        assert!(h.contains("USAGE"));
        assert!(early_info_output(&a(&["tylluan-nexus", "-h"])).is_some());
        // A normal boot, a --config value or the program name alone must not match.
        assert!(early_info_output(&a(&["tylluan-nexus"])).is_none());
        assert!(early_info_output(&a(&["tylluan-nexus", "--config", "x.toml"])).is_none());
        assert!(early_info_output(&a(&["--version"])).is_none(), "argv[0] is the program name");
    }

    #[test]
    fn invocations_that_never_bind_the_port_are_gated_off() {
        let yes = |argv: &[&str]| invocations_boot_server(
            &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(yes(&["tylluan-nexus"]));
        assert!(!yes(&["tylluan-nexus", "--version"]));
        assert!(!yes(&["tylluan-nexus", "--help"]));
        assert!(!yes(&["tylluan-nexus", "-h"]));
        assert!(!yes(&["tylluan-nexus", "--stdio"]));
        assert!(!yes(&["tylluan-nexus", "--export", "out.tar.gz"]));
        assert!(!yes(&["tylluan-nexus", "--import", "in.tar.gz"]));
        assert!(!yes(&["tylluan-nexus", "--download-models"]));
    }

    #[test]
    fn netstat_listen_lines_parse_ports_per_pid() {
        let netstat_out = concat!(
            "  Proto  Local Address          Foreign Address        State           PID\n",
            "  TCP    127.0.0.1:47004        0.0.0.0:0              LISTENING       37052\n",
            "  TCP    127.0.0.1:47009        0.0.0.0:0              LISTENING       43760\n",
            "  TCP    127.0.0.1:50000        127.0.0.1:47004        ESTABLISHED     43760\n",
        );
        assert_eq!(parse_listen_port_from_listing(netstat_out, 37052), Some(47004));
        assert_eq!(parse_listen_port_from_listing(netstat_out, 43760), Some(47009));
        // Established (non-LISTEN) lines must never attribute a port.
        assert_eq!(
            parse_listen_port_from_listing(
                "  TCP    127.0.0.1:50000        127.0.0.1:47004        ESTABLISHED     43760\n",
                43760,
            ),
            None,
        );
        assert_eq!(parse_listen_port_from_listing(netstat_out, 99999), None);
    }
}
#[cfg(test)]
mod onnx_probe_tests {
    use tylluan_kernel::router::embeddings::{onnx_runtime_available, onnx_runtime_ort_compatible};
    use std::sync::{Mutex, MutexGuard, OnceLock};

    // ORT_DYLIB_PATH is process-global env state -- serialize these tests
    // so they can't interleave and clobber each other's override.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    // The ORT_DYLIB_PATH this test PROCESS inherited (User/Machine env --
    // on a dev box that's the machine's real onnxruntime, e.g. an
    // ORT_DYLIB_PATH pointing at a current build; on CI it's absent).
    // Captured ONCE, before any mutation, by the first test to take ENV_LOCK,
    // and restored after every mutating test below: otherwise test ORDER
    // would leak state (a mutator ending in remove_var strips the inherited
    // value for every test that runs after it, including the machine-truth
    // positive test at the bottom, which must see EXACTLY what prod sees).
    static INHERITED: OnceLock<Option<String>> = OnceLock::new();

    fn lock() -> MutexGuard<'static, ()> {
        let guard = ENV_LOCK.lock().unwrap();
        let _ = INHERITED.get_or_init(|| std::env::var("ORT_DYLIB_PATH").ok());
        guard
    }

    fn restore() {
        match INHERITED.get().expect("lock() snapshots INHERITED on first acquisition").as_ref() {
            Some(v) => unsafe { std::env::set_var("ORT_DYLIB_PATH", v) },
            None => unsafe { std::env::remove_var("ORT_DYLIB_PATH") },
        }
    }

    #[test]
    fn missing_library_path_is_reported_unavailable() {
        let _guard = lock();
        unsafe { std::env::set_var("ORT_DYLIB_PATH", "/definitely/does/not/exist/libonnxruntime.so"); }
        assert!(!onnx_runtime_available(), "a nonexistent ORT_DYLIB_PATH must report unavailable, never panic");
        restore();
    }

    #[test]
    fn loadable_system_library_is_reported_available() {
        let _guard = lock();
        // A real, always-present shared library on every platform this
        // project targets, used only to prove the *positive* path of the
        // probe (a real loadable library) without depending on ONNX
        // Runtime actually being installed on the machine running this
        // test -- CI's own docs-* and boot-smoke jobs deliberately don't
        // have it, and this test must pass there too.
        let real_lib = if cfg!(target_os = "windows") {
            "kernel32.dll"
        } else if cfg!(target_os = "macos") {
            "libSystem.dylib"
        } else {
            "libc.so.6"
        };
        unsafe { std::env::set_var("ORT_DYLIB_PATH", real_lib); }
        assert!(onnx_runtime_available(), "a real, always-present system library must report available");
        restore();
    }

    #[test]
    fn loadable_but_not_onnx_library_is_incompatible_never_panics() {
        let _guard = lock();
        // The exact shape of the 2026-10-12 failure (ONNX Runtime 1.5.2 on
        // PATH): the dylib LOADS, so a loadability-only gate waves it through,
        // but it has no usable OrtGetApiBase for the pinned ort -- ort::api()
        // would then panic, which release panic="abort" turns into a hard
        // process abort. The compat probe must return false instead, without
        // ever panicking itself. kernel32/libSystem/libc are loadable and
        // definitively NOT ONNX Runtime, on every platform we target.
        let real_lib = if cfg!(target_os = "windows") {
            "kernel32.dll"
        } else if cfg!(target_os = "macos") {
            "libSystem.dylib"
        } else {
            "libc.so.6"
        };
        unsafe { std::env::set_var("ORT_DYLIB_PATH", real_lib); }
        assert!(onnx_runtime_available(), "sanity: this library IS loadable");
        assert!(
            !onnx_runtime_ort_compatible(),
            "a loadable library without a valid ONNX Runtime API must be rejected by the compat probe"
        );
        restore();
    }

    #[test]
    fn missing_library_is_incompatible_never_panics() {
        let _guard = lock();
        unsafe { std::env::set_var("ORT_DYLIB_PATH", "/definitely/does/not/exist/libonnxruntime.so"); }
        assert!(!onnx_runtime_ort_compatible(), "a nonexistent path must be incompatible, never panic");
        restore();
    }

    #[test]
    #[ignore = "needs a REAL, current ONNX Runtime (CI has none by design) — run: cargo test -p tylluan-kernel --bin tylluan-nexus ort_compatible_with_real_ort -- --ignored"]
    fn ort_compatible_with_real_ort() {
        let _guard = lock();
        // Proves the positive path against THIS machine's real ONNX Runtime,
        // resolved exactly the way prod resolves it (ORT_DYLIB_PATH honored,
        // NOT stripped -- a first version of this test stripped it and failed
        // for that reason alone: System32's 1.17 got correctly rejected, the
        // probe verdict was intact, nothing panicked). Loadable AND passing
        // every ort::api() check (symbol, version >= ort::MINOR_VERSION, GetApi).
        // If this fails locally: either the machine's ONNX Runtime is older
        // than ort::MINOR_VERSION (the probe is RIGHT to reject it -- install
        // a current one or point ORT_DYLIB_PATH at it), or ORT_DYLIB_PATH is
        // unset and PATH has no usable ONNX Runtime, or the probe itself is
        // broken (the 2026-10-12 class bug).
        assert!(
            onnx_runtime_available(),
            "expected this machine to have a loadable ONNX Runtime (check ORT_DYLIB_PATH / PATH)"
        );
        assert!(
            onnx_runtime_ort_compatible(),
            "this machine's ONNX Runtime must pass the compat probe (verdict is logged via the 🔍 tracing lines)"
        );
        restore();
    }
}

#[cfg(test)]
mod ort_entry_contract_tests {
    // T1116/T1122 structural gate, checked PER LINE. The first version was
    // per-file and passed while SparseEngine::try_new sat unguarded, because
    // embeddings.rs defines/uses the probe elsewhere in the same file —
    // exactly the miss T1122 caught (a botched `git reset` had silently
    // dropped that guard from the diff while the report still claimed it).
    // Rule: any code line that ENTERS ort (`Session::builder` / `ort::init`
    // / the fastembed engine constructors) must have
    // `onnx_runtime_ort_compatible` somewhere between the start of its
    // enclosing `fn` and that line. `use ort::` import lines require the
    // probe somewhere in the file. Comment and string-literal lines are
    // skipped (they only mention the markers in prose/data).
    // Rationale: the 2026-10-12 phase-B boot smoke proved unit tests alone
    // miss entries — SparseEngine::try_new panicked after hf_hub and
    // panic="abort" turned it into a hard boot abort. If this fails, gate
    // the new entry (return Err/None and degrade), never weaken the check.
    use std::path::{Path, PathBuf};

    const ENTRY_MARKERS: &[&str] = &[
        "Session::builder",
        "ort::init",
        "TextEmbedding::try_new",
        "TextRerank::try_new",
        "SparseTextEmbedding::try_new",
    ];
    const FILE_MARKERS: &[&str] = &["use ort::"];

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn starts_fn(line: &str) -> bool {
        let t = line.trim_start();
        t.starts_with("fn ")
            || t.starts_with("pub fn ")
            || t.starts_with("async fn ")
            || t.starts_with("pub async fn ")
            || t.starts_with("pub(crate) fn ")
            || t.starts_with("unsafe fn ")
            || t.starts_with("pub unsafe fn ")
    }

    fn skipped_line(line: &str) -> bool {
        let t = line.trim_start();
        t.starts_with("//") || t.starts_with("\"") || t.starts_with("r#\"")
    }

    #[test]
    fn every_ort_entry_line_is_gated_by_the_compat_probe() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&root, &mut files);
        assert!(
            files.len() > 50,
            "scan looks broken: only {} .rs files under src/",
            files.len()
        );
        let mut violations = Vec::new();
        for file in &files {
            let Ok(src) = std::fs::read_to_string(file) else {
                continue;
            };
            let rel = file.strip_prefix(&root).unwrap_or(file).display().to_string();
            let file_has_probe = src.contains("onnx_runtime_ort_compatible");
            let lines: Vec<&str> = src.split('\n').collect();
            for (i, line) in lines.iter().enumerate() {
                if skipped_line(line) {
                    continue;
                }
                if FILE_MARKERS.iter().any(|m| line.contains(*m)) {
                    if !file_has_probe {
                        violations.push(format!(
                            "{rel}:{} `use ort::` import but no onnx_runtime_ort_compatible anywhere in the file",
                            i + 1
                        ));
                    }
                    continue;
                }
                if let Some(marker) = ENTRY_MARKERS.iter().find(|m| line.contains(**m)) {
                    let boundary = (0..i).rev().find(|&j| starts_fn(lines[j]));
                    let gated = match boundary {
                        Some(j) => lines[j..=i]
                            .iter()
                            .any(|l| l.contains("onnx_runtime_ort_compatible")),
                        None => file_has_probe,
                    };
                    if !gated {
                        violations.push(format!(
                            "{rel}:{} enters ort via `{marker}` without onnx_runtime_ort_compatible between the enclosing fn start and this line",
                            i + 1
                        ));
                    }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "ort entries NOT gated by the compat probe (gate them: return Err/None and degrade, never panic):\n{}",
            violations.join("\n")
        );
    }
}

// ===== D-104: bóveda de secretos (`vault:<nombre>`) para servidores MCP externos =====

/// Contexto de la bóveda: conexión a la base + clave de contenido derivada.
/// `None` = bóveda no disponible; quien use `vault:` NO arranca (fail-closed).
type VaultCtx = Option<(rusqlite::Connection, [u8; 32])>;

fn prepare_vault_for_external_mcp(config: &TylluanConfig) -> VaultCtx {
    use tylluan_kernel::security::secret_vault;

    let uses_vault = |m: &Option<std::collections::HashMap<String, String>>| {
        m.as_ref()
            .is_some_and(|h| h.values().any(|v| secret_vault::is_vault_ref(v)))
    };
    // Si nadie referencia la bóveda no se abre la base ni se toca el keychain.
    if !config
        .external_mcp
        .iter()
        .any(|e| uses_vault(&e.headers) || uses_vault(&e.env))
    {
        return None;
    }

    if let Err(e) = secret_vault::vault_available() {
        warn!("[vault] no disponible: {}", e);
        return None;
    }

    let silva_path = Path::new(&config.silva.db_path);
    let dir = silva_path.parent().unwrap_or_else(|| Path::new("."));
    let key_hex = match tylluan_kernel::config::db_key_hex(dir) {
        Ok(k) => k,
        Err(e) => {
            warn!("[vault] sin clave de base: {}", e);
            return None;
        }
    };
    let key = match secret_vault::derive_key(&key_hex) {
        Ok(k) => k,
        Err(e) => {
            warn!("[vault] clave inválida: {}", e);
            return None;
        }
    };
    match tylluan_kernel::config::open_db(silva_path) {
        Ok(conn) => Some((conn, key)),
        Err(e) => {
            warn!("[vault] no se pudo abrir {}: {}", silva_path.display(), e);
            None
        }
    }
}

/// Resuelve `headers`/`env` de un servidor externo. Sin referencias devuelve el
/// mapa tal cual (compatibilidad); con referencias exige bóveda y secreto.
fn resolve_vault_map(
    ctx: &VaultCtx,
    server: &str,
    map: &Option<std::collections::HashMap<String, String>>,
) -> anyhow::Result<Option<std::collections::HashMap<String, String>>> {
    use tylluan_kernel::security::secret_vault;

    let Some(m) = map else { return Ok(None) };
    // D-107: los valores en claro de headers/env son credenciales aunque no haya ninguna
    // referencia `vault:`; se registran ANTES de decidir si hace falta la bóveda. Sin esto,
    // en un binario sin cifrado (el caso de producción) la redacción de previews no tenía
    // nada que ocultar.
    for value in m.values() {
        tylluan_kernel::security::redaction::register_secret_value(value);
    }
    if !m.values().any(|v| secret_vault::is_vault_ref(v)) {
        return Ok(Some(m.clone()));
    }
    let (conn, key) = ctx.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "usa `vault:` pero la bóveda no está disponible \
             (¿binario sin --features encryption o [security] encrypt_at_rest = false?)"
        )
    })?;
    let resolved = secret_vault::resolve_map(m, |name| secret_vault::get_secret(conn, key, name))
        .map_err(|e| anyhow::anyhow!("servidor {server}: {e}"))?;
    // D-107 (TL T2689-b): aquí es donde D-104 ya tiene los valores en la mano, así
    // que aquí se registran como "nunca deben aparecer en un preview de auditoría".
    // Se registran TAMBIÉN los que vienen en claro: son credenciales igual.
    for value in resolved.values() {
        tylluan_kernel::security::redaction::register_secret_value(value);
    }
    for value in m.values() {
        tylluan_kernel::security::redaction::register_secret_value(value);
    }
    Ok(Some(resolved))
}
