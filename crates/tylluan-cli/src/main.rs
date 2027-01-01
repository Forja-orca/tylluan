mod instances;
mod join;
mod link;

use clap::{Parser, Subcommand, ValueEnum, ValueHint};
use anyhow::{Result, Context};
use std::process::Command;
use std::path::{Path, PathBuf};
use sysinfo::System;
use sha2::{Digest, Sha256};

mod backup;
mod db_key;
mod recovery;
mod repair_fts;
mod requisitos;
// Todos sus llamadores están bajo #[cfg(not(windows))]; sin este gate el
// módulo compila muerto en Windows y clippy -D warnings (--all-targets,
// pre-push) lo rechaza por dead_code. En Linux no cambia nada.
#[cfg(not(windows))]
mod service_install;
mod update_guilds;
mod update_manifest;
#[cfg(windows)]
mod windows_service_impl;
mod setup_hint;
mod stop;

use stop::StopAction;


/// Installation profile — determines which embedding model and default settings to use.
#[derive(ValueEnum, Clone, Copy, PartialEq, Debug)]
enum InstallProfile {
    /// BM25-only, no model downloads. Zero dependencies, runs on a potato.
    Portable,
    /// BGE-Small embedding (134MB, 384-dim). Good for ~200K docs on 8GB RAM.
    Clinic,
    /// mxbai-embed-large embedding (1024-dim native). Full semantic search, production grade.
    Server,
}

impl std::fmt::Display for InstallProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Portable => write!(f, "portable"),
            Self::Clinic => write!(f, "clinic"),
            Self::Server => write!(f, "server"),
        }
    }
}

#[derive(Parser)]
#[command(name = "tylluan")]
// CLI-SIN-VERSION: sin esto `tylluan --version` responde `error: unexpected argument '--version'`
// (rc=2). clap toma el numero de CARGO_PKG_VERSION, que es el del Cargo.toml del crate.
#[command(version)]
#[command(about = "Sovereign Agentic Hub CLI — Manage your TylluanNexus o3 hub", long_about = None)]
struct Cli {
    /// Instancia con nombre (registro en `~/.tylluan/instances.toml`). Por defecto `default`.
    #[arg(long, global = true, default_value = "default")]
    instance: String,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Reach a guest channel on another Tylluan over an encrypted link
    Link {
        /// Node id the host printed. Omit with --my-id.
        host: Option<String>,
        /// Print the key the host must add to [guest_link].allow
        #[arg(long)]
        my_id: bool,
        /// Direct address of the host (ip:port), if known
        #[arg(long)]
        addr: Option<std::net::SocketAddr>,
        /// `default`, `disabled` or the URL of a relay
        #[arg(long, default_value = "default")]
        relay: String,
        /// Local port that leads to the host
        #[arg(long, default_value_t = 47100)]
        listen: u16,
    },
    /// Run benchmarks or list past results
    Eval {
        #[command(subcommand)]
        action: EvalAction,
    },
    /// Start the TylluanNexus kernel
    Start {
        /// Force headless mode (no TUI)
        #[arg(long)]
        headless: bool,
        /// Specify the hub port
        #[arg(long)]
        port: Option<u16>,
        /// Detect hardware (RAM/CPU/GPU) and generate tylluan.toml automatically
        /// if none exists in the current directory. Never edit an existing TOML.
        #[arg(long)]
        setup: bool,
    },
    /// Stop the TylluanNexus kernel (resolves the exact instance via PID file;
    /// never kills by process-name sweep)
    Stop {
        /// Port of the instance to stop (matches the kernel's --port)
        #[arg(long)]
        port: Option<u16>,
        /// Data directory of the instance to stop (matches TYLLUAN_DATA_DIR)
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Bearer token for authenticated instances (graceful shutdown)
        #[arg(long, short)]
        token: Option<String>,
        /// Parar aunque el PID file diga que ese kernel pertenece a otra instancia
        #[arg(long)]
        force: bool,
    },
    /// Check the status of the hub
    Status,
    /// Run a full diagnostic scan (guilds, storage, system resources, config)
    Doctor,
    /// Stream kernel logs
    Logs {
        /// Follow log output
        #[arg(short, long)]
        follow: bool,
    },
    /// Download missing models
    DownloadModels,
    /// Connect to a remote Tylluan instance (federation identity probe)
    Connect {
        /// Remote base URL (e.g. https://tylluan.example.com)
        #[arg(value_hint = ValueHint::Url)]
        url: Option<String>,
        /// Host (alternative to full URL, e.g. 192.168.1.42:47004)
        #[arg(long)]
        host: Option<String>,
        /// Bearer token for authenticated instances
        #[arg(long, short)]
        token: Option<String>,
    },
    /// Enrol this agent in a local kernel and connect Claude Code to it
    Join {
        /// Name of the agent
        #[arg(long, default_value = "claude")]
        name: String,
        /// Local kernel URL (default: the port of --instance)
        #[arg(long)]
        url: Option<String>,
        /// Program that is asking
        #[arg(long, default_value = "claude-code")]
        client: String,
        /// Name of the MCP server in Claude Code
        #[arg(long, default_value = "tylluan")]
        server_name: String,
        /// Only print the MCP configuration
        #[arg(long)]
        print_only: bool,
    },
    /// Print the HTTP headers of an enrolled agent (Claude Code `headersHelper`)
    #[command(hide = true)]
    AgentHeaders {
        name: String,
        #[arg(long)]
        port: u16,
    },
    /// Operator: approve or reject agents asking to join
    Agents {
        /// Local kernel URL (default: the port of --instance)
        #[arg(long, global = true)]
        url: Option<String>,
        /// Operator token (default: TYLLUAN_TOKEN or the .tylluan-token of the install)
        #[arg(long, global = true)]
        token: Option<String>,
        #[command(subcommand)]
        action: join::AgentsAction,
    },
    /// Audit chain verification (tamper detection)
    Audit {
        /// Show last N audit entries (default: 10)
        #[arg(short, long, default_value = "10")]
        entries: usize,
    },
    /// Export LLM decision examples (CoherenceGate dataset) to JSONL
    ExportExamples {
        /// Output file (default: llm_decision_examples.jsonl)
        #[arg(short, long)]
        out: Option<std::path::PathBuf>,
    },
    /// Generate a tylluan.toml for the given installation profile
    Install {
        /// Installation profile (portable|clinic|server)
        #[arg(long, value_enum)]
        profile: InstallProfile,
        /// Target directory (default: ~/.tylluan/)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Overwrite existing tylluan.toml if present
        #[arg(long)]
        force: bool,
        /// Write the config but do not start the kernel
        #[arg(long)]
        no_start: bool,
        /// Puerto que se escribe en el tylluan.toml (por defecto, el de la instancia)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Check for updates and (solo con orden explicita) instalar el binario
    Update {
        /// Only check for updates, don't download
        #[arg(long)]
        check: bool,
        /// Instalar la release nueva (orden explicita; nunca silencioso)
        #[arg(long)]
        install: bool,
        /// Clave publica minisign del equipo (fichero .pub). Si la fijas, la
        /// firma del manifiesto es obligatoria. Tambien: TYLLUAN_UPDATE_PUBKEY
        #[arg(long = "update-pubkey")]
        update_pubkey: Option<PathBuf>,
        /// Exigir firma del manifiesto aunque no haya clave fijada (error si falta)
        #[arg(long = "require-signature", conflicts_with = "no_require_signature")]
        require_signature: bool,
        /// No exigir firma aunque haya clave fijada (decision tuya, con aviso)
        #[arg(long = "no-require-signature")]
        no_require_signature: bool,
        /// Permitir volver a una version/secuencia anterior a proposito
        #[arg(long = "allow-downgrade")]
        allow_downgrade: bool,
        /// Recuperacion guiada: el estado anti-rollback se perdio o se dano;
        /// apartarlo en cuarentena y partir de cero solo en esta ejecucion
        #[arg(long = "reset-update-state")]
        reset_update_state: bool,
        /// No comprobar que el binario nuevo arranca (sin rollback automatico)
        #[arg(long = "no-health-check")]
        no_health_check: bool,
    },
    /// Servicio del sistema: instalar/desinstalar/estado (orden explicita;
    /// Linux systemd de usuario por defecto, Windows servicio)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Recuperacion familiar verificable (2-de-3 por defecto, configurable):
    /// reparte la clave que cifra un fichero entre personas de confianza
    Recovery {
        #[command(subcommand)]
        action: RecoveryAction,
    },
    /// Create a new guild or other scaffold
    New {
        #[command(subcommand)]
        what: NewWhat,
    },
    /// Manage the sandbox capability policy (global / per-guild / per-session)
    Sandbox {
        #[command(subcommand)]
        action: SandboxCommand,
        /// Bearer token for authenticated instances (or set TYLLUAN_TOKEN)
        #[arg(long, short)]
        token: Option<String>,
    },
    /// Resume a previous agent session — retrieve the last session summary from memory
    Resume {
        /// Agent identity to resume (e.g. 'claude-code', 'qwen')
        agent_id: String,
    },
    /// Create a hot-consistent backup of the hub databases (kernel may keep running)
    Backup {
        /// Directory to write the backup into (created if missing; .db files + manifest)
        dir: PathBuf,
        /// Extra database to include (file name relative to the data dir, or a full path)
        #[arg(long)]
        db: Vec<String>,
        /// Include the sensitive files identity.key, oauth_jwt_secret,
        /// the .tylluan-db-key seed, silva.authority.key and (if present)
        /// .tylluan-defense-key. Without the authority key a restored
        /// silva.db exists but search cannot find the old memories.
        /// Only to a trusted destination, preferably encrypted; never a repo
        #[arg(long = "with-secrets")]
        with_secrets: bool,
        /// Encrypt every backed-up file (XChaCha20-Poly1305). Requires
        /// TYLLUAN_BACKUP_KEY (64 hex chars) in the environment; without a
        /// valid key the backup fails and writes NOTHING (fail-closed,
        /// never a silent plaintext copy)
        #[arg(long)]
        encrypt: bool,
        /// Fail (writing nothing) if any expected database is missing,
        /// instead of recording it in the manifest as incomplete
        #[arg(long = "require-all")]
        require_all: bool,
    },
    /// Restore drill: restore a backup into a scratch directory and verify
    /// SHA-256 + quick_check of every file, without touching the live hub.
    /// Exits non-zero if one byte was altered or the backup is incomplete
    VerifyBackup {
        /// Backup directory containing backup-manifest.json
        dir: PathBuf,
        /// Scratch directory for the drill restore (default: temp dir,
        /// deleted afterwards unless --keep)
        #[arg(long = "target-dir")]
        target_dir: Option<PathBuf>,
        /// Keep the drill restore instead of deleting it
        #[arg(long)]
        keep: bool,
        /// Acepto un manifiesto sin verificar (sin firma o firmado por otra
        /// instalacion) tras revisar la preview; tu decision, con aviso
        #[arg(long = "accept-unverified-manifest")]
        accept_unverified_manifest: bool,
    },
    /// Restore hub databases from a directory produced by `tylluan-cli backup`
    /// (refuses to run while the kernel of the target is up; snapshots current state first)
    Restore {
        /// Backup directory containing backup-manifest.json + .db files
        dir: PathBuf,
        /// Restore into this directory instead of the original manifest paths
        #[arg(long = "target-dir")]
        target_dir: Option<PathBuf>,
        /// Port of the kernel instance to check for restore (default 47004)
        #[arg(long)]
        port: Option<u16>,
        /// Restaurar a las rutas originales aunque esten fuera de la carpeta
        /// de datos (por defecto todo queda confinado a esa carpeta)
        #[arg(long = "allow-outside-data-dir")]
        allow_outside_data_dir: bool,
        /// Acepto un manifiesto sin verificar (sin firma o firmado por otra
        /// instalacion) tras revisar la preview; tu decision, con aviso
        #[arg(long = "accept-unverified-manifest")]
        accept_unverified_manifest: bool,
    },
    /// Repair the SilvaDB FTS index, EXPLICITLY (T-DSH-171): backs up silva.db,
    /// rebuilds nodes_fts, verifies orphan=0/missing=0 and aborts untouched if
    /// the backup or the verification fail. Never runs automatically.
    RepairFts {
        /// Path to the silva.db to repair (explicit; there is no default)
        #[arg(long)]
        db: PathBuf,
        /// Directory for the previous backup (default: next to the db,
        /// fts_rebuild_backup_<timestamp>)
        #[arg(long = "backup-dir")]
        backup_dir: Option<PathBuf>,
        /// Actually apply the repair (without this flag it is a dry-run)
        #[arg(long)]
        yes: bool,
    },
    /// Inspect/repair MCP client configs written by setup-hint (U67e: token
    /// must never sit in a URL; the .bak is never deleted, only redacted)
    SetupHint {
        #[command(subcommand)]
        action: SetupHintAction,
    },
    /// Inference points registry (T-DSH-116): read or change a point (operator)
    Inference {
        #[command(subcommand)]
        action: InferenceAction,
        /// Port of the kernel instance (default 47004)
        #[arg(long)]
        port: Option<u16>,
        /// Bearer token for authenticated instances (or set TYLLUAN_TOKEN)
        #[arg(long, short)]
        token: Option<String>,
    },
    /// Circulos Nebula (sidecar MIT externo): emitir YAML + plan de
    /// certificados, o comprobar un circulo. Tylluan no arranca Nebula ni
    /// genera claves: eso lo hace el operador en su hogar.
    Nebula {
        #[command(subcommand)]
        action: NebulaAction,
    },
    /// Sentinel (write_gate L2 judge) control: status / mode
    Sentinel {
        #[command(subcommand)]
        action: SentinelAction,
        /// Port of the kernel instance (default 47004)
        #[arg(long)]
        port: Option<u16>,
        /// Bearer token for authenticated instances (or set TYLLUAN_TOKEN)
        #[arg(long, short)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
enum NebulaAction {
    /// Comprobar un circulo (JSON) sin escribir nada
    Check {
        /// Fichero JSON del circulo (ver docs/produccion/nebula-circulos.md)
        #[arg(long)]
        config: PathBuf,
    },
    /// Emitir YAML por miembro + plan-certificados.json en un directorio
    Emit {
        #[arg(long)]
        config: PathBuf,
        /// Directorio destino (se crea si no existe)
        #[arg(long)]
        out: PathBuf,
        /// Regenerar aunque los ficheros ya existan
        #[arg(long)]
        force: bool,
    },
}

/// Oleada2-D: lee y valida el circulo; errores en llano para el operador.
fn load_circle(config: &PathBuf) -> Result<tylluan_common::nebula_circle::Circle> {
    let raw = std::fs::read_to_string(config)
        .map_err(|e| anyhow::anyhow!("no se pudo leer {}: {e}", config.display()))?;
    let circle: tylluan_common::nebula_circle::Circle = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("{} no es un circulo valido: {e}", config.display()))?;
    circle
        .validate()
        .map_err(|e| anyhow::anyhow!("circulo invalido: {e}"))?;
    Ok(circle)
}

fn run_nebula(action: NebulaAction) -> Result<()> {
    match action {
        NebulaAction::Check { config } => {
            let circle = load_circle(&config)?;
            println!(
                "Circulo '{}' valido: {} miembros, red {}, faro '{}', enabled={}",
                circle.name,
                circle.members.len(),
                circle.cidr,
                circle.lighthouse,
                circle.enabled
            );
            if !circle.enabled {
                println!("Nota: enabled=false; el circulo no da red hasta que el operador lo encienda.");
            }
            Ok(())
        }
        NebulaAction::Emit { config, out, force } => {
            let circle = load_circle(&config)?;
            let written = circle
                .emit_to_dir(&out, force)
                .map_err(|e| anyhow::anyhow!(e))?;
            for path in &written {
                println!("escrito {}", path.display());
            }
            println!(
                "Siguiente paso del operador: instala Nebula (MIT) en cada hogar, \
                 ejecuta el plan de certificados en tu maquina y valida cada YAML \
                 con: nebula -config <miembro>.yml -test"
            );
            Ok(())
        }
    }
}

/// T-DSH-116: subcomandos del registro de puntos de inferencia.
#[derive(Subcommand)]
enum InferenceAction {
    /// Show the configured inference points (read; never returns key values)
    Points,
    /// Change one point (operator class; REST only, never MCP)
    SetPoint {
        /// decision | grammar_judge | sentinel | chat
        point: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long = "api-key-env")]
        api_key_env: Option<String>,
        #[arg(long = "cloud-enabled")]
        cloud_enabled: Option<bool>,
        /// Persistir el cambio en tylluan.toml (atomico, solo esa seccion)
        #[arg(long)]
        persist: bool,
    },
}

/// T-DSH-114: subcomandos del centinela.
#[derive(Subcommand)]
enum SentinelAction {
    /// Show the sentinel state (mode, loaded, verdict counters, fallbacks, cpu_skips)
    Status,
    /// Change the sentinel mode in hot: off | observe | enforce
    Mode {
        /// off | observe | enforce
        mode: String,
    },
}

/// T-DSH-114: valida el modo del centinela (mismo criterio que kernel/REST).
fn valid_sentinel_mode(mode: &str) -> bool {
    matches!(mode.trim().to_ascii_lowercase().as_str(), "off" | "observe" | "enforce")
}

#[derive(Subcommand)]
enum SetupHintAction {
    /// Redact ?token=... from the URLs of the client config and its .bak.
    /// Dry-run report by default; --confirm writes the redacted files.
    Repair {
        /// Client config to repair (only 'claude_desktop' for now)
        #[arg(long, default_value = "claude_desktop")]
        client: String,
        /// Actually write the redacted files (default: dry-run only)
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Instalar el servicio (idempotente; --dry-run muestra sin tocar)
    Install {
        /// user (default, sin admin) | system (requiere permisos)
        #[arg(long, default_value = "user")]
        scope: String,
        /// Mostrar la unidad que se escribiria sin tocar nada
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Sin endurecimiento systemd (si necesitas escribir fuera de tu carpeta)
        #[arg(long = "no-hardening")]
        no_hardening: bool,
        /// No arrancar el servicio ahora, solo dejarlo instalado
        #[arg(long = "no-start")]
        no_start: bool,
        /// Argumentos extra para `start` (p. ej. -- --port 47005)
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Retirar el servicio que instalamos
    Uninstall {
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// Estado del servicio
    Status {
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// Solo Windows: punto de entrada cuando el sistema lanza el servicio
    Run,
}

#[derive(Subcommand)]
enum RecoveryAction {
    /// Cifrar un fichero con age y repartir su clave en partes verificables
    Split {
        /// Fichero a proteger (p. ej. la clave de la base de datos)
        #[arg(long)]
        file: PathBuf,
        /// Carpeta donde dejar payload.age y share-<i>.json
        #[arg(long)]
        out: PathBuf,
        /// Partes necesarias para recuperar (default 2)
        #[arg(long, default_value_t = recovery::DEFAULT_THRESHOLD)]
        threshold: usize,
        /// Partes totales a repartir (default 3)
        #[arg(long, default_value_t = recovery::DEFAULT_SHARES)]
        shares: usize,
        /// Sobrescribir un reparto existente (las partes viejas dejan de servir)
        #[arg(long)]
        force: bool,
    },
    /// Reconstruir el fichero desde las partes (al menos el umbral)
    Combine {
        /// Ficheros share-<i>.json (uno por persona que aporta su parte)
        #[arg(long = "share")]
        share: Vec<PathBuf>,
        /// Fichero payload.age del reparto
        #[arg(long)]
        payload: PathBuf,
        /// Donde escribir el fichero recuperado (tu eliges; nunca la base viva)
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum SandboxCommand {
    /// Show the current effective sandbox profile and any active overrides
    Status,
    /// Set the global sandbox profile (persisted to tylluan.toml)
    Set {
        /// strict, balanced, or permissive
        profile: String,
    },
    /// Set a guild-level override (persisted to tylluan.toml)
    Guild {
        /// Target guild name
        name: String,
        /// strict, balanced, or permissive
        profile: String,
    },
    /// Set a session-level override (in-memory only, lost on kernel restart)
    Session {
        /// Target agent_id
        agent_id: String,
        /// strict, balanced, or permissive
        profile: String,
    },
    /// Remove a guild-level override, falling back to the global profile
    UnsetGuild {
        /// Target guild name
        name: String,
    },
    /// Clear a session-level override
    UnsetSession {
        /// Target agent_id
        agent_id: String,
    },
}

#[derive(Subcommand)]
enum NewWhat {
    /// Scaffold a new guild from a template
    Guild {
        /// Name of the guild (snake_case, e.g. 'my_tool')
        name: String,
    },
}

/// How long `start` keeps polling /health before declaring the kernel
/// un-ready. The kernel can legitimately take ~52s to boot when it preloads
/// its default embedding model (measured 2026-10-26, H-35: cold `start` with
/// no installer profile, Xeon E5-2680 v4). The old fixed 30s window declared
/// such kernels failed while they were still booting normally, and the CLI
/// returned as if it had given up on a healthy boot.
/// Raising the CLI-side window is safe by design: it never lowers any
/// kernel-side or guild-side timeout — polling stays 1s apart with a 2s
/// per-request HTTP timeout, so a kernel that answers is still reported
/// ready on the first successful poll.
const STARTUP_WAIT_SECS: u64 = 180;

// Compile-time guard (H-37 regression): the window must exceed the measured
// cold-preload boot of ~52s or `start` gives up on a healthy kernel again.
const _: () = assert!(STARTUP_WAIT_SECS > 60);

/// Poll `url` every second until it answers 2xx or `cap_secs` elapses.
/// Returns true on ready. Pure in its timing contract so it can be tested
/// against a port with nothing listening.
async fn wait_for_health(client: &reqwest::Client, url: &str, cap_secs: u64) -> bool {
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_secs(cap_secs);
    let mut next_report = std::time::Instant::now()
        + std::time::Duration::from_secs(15);
    // D5005: avisar UNA vez de que hay algo en el puerto que no es el kernel (no cada segundo).
    let mut avisado = false;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        match client.get(url).send().await {
            Ok(resp) => {
                let st = resp.status();
                // D5005 (H-HER-I-01 de Hermes): identificamos al kernel por el CUERPO. Un
                // `HealthResponse` lleva `version` (y `commit`); cualquier otro proceso que
                // escuche en el puerto —un 200 de otro servicio, un 401, una pagina web— hacia
                // que `start` anunciara «Kernel is ready» sin que Tylluan hubiera arrancado.
                let cuerpo = resp.text().await.unwrap_or_default();
                let es_kernel = cuerpo.contains("\"version\"");
                if es_kernel {
                    // D212/D5000: el kernel responde 200 SIEMPRE; la salud va en `readiness`.
                    if !st.is_success() {
                        println!(
                            "   ⚠ /health responde HTTP {} — el kernel está vivo; su readiness no es ok",
                            st.as_u16()
                        );
                    }
                    return true;
                }
                // Compatibilidad: kernels antiguos devolvian 503 (sin cuerpo) cuando
                // `readiness` era `failed`.
                if st.as_u16() == 503 {
                    println!(
                        "   ⚠ /health responde 503 sin cuerpo: se acepta como kernel antiguo con readiness `failed`"
                    );
                    return true;
                }
                if !avisado {
                    println!(
                        "   ⚠ hay algo escuchando en {url} pero no es el kernel (HTTP {}, sin `version` en el cuerpo): sigo esperando",
                        st.as_u16()
                    );
                    avisado = true;
                }
            }
            Err(_) => {
                let now = std::time::Instant::now();
                if now >= next_report && now < deadline {
                    let remaining =
                        deadline.checked_duration_since(now).map(|d| d.as_secs());
                    if let Some(rem) = remaining {
                        println!("   … still waiting for /health ({rem}s left)");
                    }
                    next_report = now + std::time::Duration::from_secs(15);
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
    }
}

// ── U65: el puerto del kernel no se da por bueno sin dueño verificado ──────
//
// `start` lanzaba el kernel sin mirar antes el puerto. Con el puerto ya
// ocupado, el kernel nuevo moría solo (D-46: bind fallido → shutdown limpio →
// exit 1, tras ~10s de reintentos de `bind_http_listener` en el kernel) y la
// CLI, sondeando el puerto, podía anunciar «Kernel is ready» con lo que
// respondiera el OCUPANTE — o con un 503 ajeno — y salir con 0. Dos capas:
//   1) Pre-vuelo ANTES de lanzar: si el puerto ya tiene dueño, no se lanza
//      nada — mensaje claro y salida con código distinto de 0 (exit 3).
//   2) Vigilancia del proceso lanzado mientras se espera /health: si nuestro
//      kernel muere antes de responder como kernel, cualquier respuesta en el
//      puerto ya no es la nuestra — mensaje claro y exit 4 en vez de «ready».
// (No se toca el contrato de /health del kernel: añadirle un PID rompería la
// interoperabilidad con kernels ya instalados que el CLI debe entenderse.)

/// U65: lo que devuelve el pre-vuelo cuando el puerto ya tiene dueño.
#[derive(Debug)]
struct PortOccupied {
    /// Puerto ocupado (para el mensaje del caller).
    port: u16,
    /// Código de salida con el que el caller debe terminar el proceso (≠ 0).
    exit_code: i32,
}

/// U65, capa 1: ¿ya hay alguien escuchando en `127.0.0.1:port`?
///
/// Un `TcpStream::connect_timeout` con éxito es la prueba mínima e
/// independiente del protocolo: si TCP conecta, hay un dueño; si el puerto
/// está libre, la conexión se rechaza al instante (localhost, sin pasar por
/// HTTP ni por lo que diga el cuerpo). Decisión pura y testeable: el caller
/// imprime el mensaje y sale con `occupied.exit_code`.
fn start_preflight_guard(port: u16) -> Result<(), PortOccupied> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let probe = std::net::TcpStream::connect_timeout(
        &addr,
        std::time::Duration::from_millis(500),
    );
    if probe.is_ok() {
        return Err(PortOccupied { port, exit_code: 3 });
    }
    Ok(())
}

/// Ejecuta la closure de arranque solo si el puerto pasa el pre-vuelo.
fn preflight_then_spawn<T>(port: u16, spawn: impl FnOnce() -> T) -> Result<T, PortOccupied> {
    start_preflight_guard(port)?;
    Ok(spawn())
}

/// U65, capa 2: vigila al hijo que lanzamos. Resuelve en cuanto el proceso
/// termina; si no se puede vigilar (`try_wait` erróneo), no resuelve nunca —
/// en el `select!` del caller decide entonces `wait_for_health`, igual que
/// hasta ahora (fail-soft: no inventamos una muerte que no vimos).
async fn wait_kernel_exit(child: &mut std::process::Child) -> std::process::ExitStatus {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
            Err(_) => std::future::pending().await,
        }
    }
}

// ── Resolución de `guilds/` para `tylluan doctor` ───────────────────────────
//
// INS-LINUX-DOCTOR-RUTA-GUILDS (2026-11-13): el paso [4/8] comprobaba solo
// `./guilds/core` y, al no encontrarlo, anunciaba `~/.tylluan/guilds` — una ruta
// que ningún instalador crea (install.sh deja las guilds en `<install>/bin/guilds`).
// En una instalación limpia desde release decía "not found" con las guilds
// instaladas. Se resuelve con el mismo orden de prioridad que el catálogo del
// kernel: cwd y su padre, el directorio del ejecutable hacia arriba, y las rutas
// reales de instalación.

/// Raíces candidatas que pueden contener `guilds/core`, en orden de prioridad.
///
/// Función pura (no toca el FS) para que el orden se pueda fijar con tests, igual
/// que `router::catalog::guild_root_candidates` en el kernel.
fn guilds_root_candidates(
    cwd: &Path,
    exe_dir: Option<&Path>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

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

    // Rutas que deja un instalador: `<install>/bin/guilds` (install.sh) y la
    // `~/.tylluan/guilds` que anunciaba el mensaje anterior, por si existe.
    if let Some(home) = home {
        candidates.push(home.join(".tylluan").join("bin"));
        candidates.push(home.join(".tylluan"));
    }

    candidates
}

/// Primer candidato que tiene `guilds/core` de verdad, o `None`.
fn resolve_guilds_core(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(|root| root.join("guilds").join("core"))
        .find(|core| core.is_dir())
}

/// D194/T4437: ¿la invocación solo pide el puerto por defecto?
///
/// Se resuelve **antes de clap** a propósito: `command` es un subcomando
/// obligatorio, así que `tylluan --print-default-port` no parsearía como flag de
/// clap sin inventar un subcomando. Puro para poder testearlo.
fn wants_default_port(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--print-default-port")
}

#[tokio::main]
async fn main() -> Result<()> {
    // Los instaladores preguntan aquí en vez de llevar el 47004 escrito: el dueño
    // del valor es `instances.rs`. Va antes de clap y antes de resolver la
    // instancia (si el registro está roto, esto tiene que responder igual).
    if wants_default_port(&std::env::args().collect::<Vec<_>>()) {
        println!("{}", instances::DEFAULT_PORT);
        return Ok(());
    }
    let cli = Cli::parse();
    // T4391: el nombre de instancia resuelve puerto y DATA_DIR. Fail-closed: una
    // instancia no declarada es un error, no un fallback silencioso al 47004.
    let inst = match instances::load(&cli.instance) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(2);
        }
    };
    let inst_port = inst.port;

    match cli.command {
        Commands::Start { headless, port, setup } => {
            if setup {
                run_setup_wizard()?;
            }
            println!("🚀 Starting TylluanNexus kernel...");
            let exe_path = find_kernel_exe()?;

            // U65: el puerto efectivo se resuelve antes de lanzar — es el que
            // comprobará el pre-vuelo y el que recibirá el kernel por `--port`.
            let effective_port = port.unwrap_or(inst_port);

            // U65, capa 1: si el puerto ya tiene dueño, no se lanza nada. Un
            // kernel lanzado a un puerto ocupado muere solo (D-46, exit 1 tras
            // ~10s de reintentos de bind) y la CLI anunciaba «Kernel is ready»
            // con lo que respondiera el ocupante, saliendo con 0.
            if let Err(occupied) = start_preflight_guard(effective_port) {
                eprintln!(
                    "❌ El puerto {} ya está ocupado por otro proceso: no se lanza el kernel. \
                     Si es un Tylluan ya en marcha, `tylluan-cli status` lo confirma; \
                     si es otro programa, ciérralo o cambia [nexus].port / usa `--port`.",
                    occupied.port
                );
                std::process::exit(occupied.exit_code);
            }

            // CAMINO 6.4/6.5: con el puerto libre (no hay kernel usando el
            // venv) se ponen al día las versiones fijadas y se dice qué falta.
            requisitos::on_start(exe_path.parent().unwrap_or(Path::new("")));

            // D-169 (decisión del TL, 2026-11-10): el kernel hereda el cwd del
            // operador y su raíz de modelos cae a `<cwd>/models` cuando
            // `TYLLUAN_MODELS_DIR` no está fijada, así que dos arranques desde
            // carpetas distintas usaban carpetas distintas (de ahí las cachés
            // de fastembed duplicadas). Se fija aquí, y sólo si el operador no
            // la puso. El cwd no se toca.
            let install_dir = default_install_dir();
            let models_env = std::env::var_os("TYLLUAN_MODELS_DIR");
            let mut cmd = kernel_command(
                &exe_path,
                headless,
                // Sin `--port`, manda el de la instancia (para `default` es el mismo
                // 47004 de siempre, así que no cambia nada).
                port.or(Some(inst_port)),
                install_dir.as_deref(),
                models_env.as_deref(),
                inst.data_dir.as_deref(),
                &inst.name,
                // D5017: el cwd del proceso que lanza la CLI. Es el criterio de la regla:
                // si ahi hay `tylluan.toml`, manda ese y no se añade `--config`.
                &std::env::current_dir().unwrap_or_default(),
            );

            // U65: `mut` para poder vigilar la salida del proceso (capa 2).
            let mut child = cmd.spawn()
                .with_context(|| format!("Failed to launch kernel at {}", exe_path.display()))?;
            
            println!("✅ Kernel started with PID: {}", child.id());

            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(2))
                .build()?;
            let url = format!("http://127.0.0.1:{effective_port}/health");

            // U65, capa 2: la espera de /health compite con la vigilancia del
            // proceso que lanzamos. Si nuestro kernel muere (puerto robado tras
            // el pre-vuelo, bind fallido, crash), nada de lo que responda en el
            // puerto es el kernel que lanzamos: se informa y se sale con código
            // distinto de 0 en vez de anunciar «ready» con un extraño.
            let kernel_pid = child.id();
            tokio::select! {
                ready = wait_for_health(&client, &url, STARTUP_WAIT_SECS) => {
                    if ready {
                        println!("✅ Kernel is ready at http://127.0.0.1:{effective_port}");
                        println!("🌐 Connect your MCP client to http://127.0.0.1:{effective_port}/mcp");
                    } else {
                        println!(
                            "⚠️ Kernel started but not ready within {STARTUP_WAIT_SECS}s. Check logs \
                             (a cold preload of the embedding model can legitimately exceed a minute — \
                             the kernel may still be booting; `tylluan-cli status` re-checks /health)."
                        );
                    }
                }
                died = wait_kernel_exit(&mut child) => {
                    let code = died.code().unwrap_or(-1);
                    eprintln!(
                        "❌ El proceso del kernel que lanzamos (PID {kernel_pid}) terminó \
                         (exit code {code}) antes de responder como kernel en /health. No hay \
                         kernel nuevo en marcha: si algo responde en el puerto {effective_port}, \
                         no es lo que lanzamos. Revisa el log del kernel."
                    );
                    std::process::exit(4);
                }
            }
        }
        Commands::Stop { port, data_dir, token, force } => {
            // T4391: parar la instancia que se pidió, no la de por defecto. Sin esto,
            // `stop --instance lab` apuntaba al PID/puerto de `default`.
            let dir = data_dir.or_else(|| inst.data_dir.clone());
            run_stop(port, inst_port, dir.as_deref(), token, &inst.name, force).await?;
        }
        Commands::Status => {
            println!("🔍 Checking hub status...");
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()?;
            let url = format!("http://127.0.0.1:{inst_port}/health");
            match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let json: serde_json::Value = resp.json().await?;
                    // Oleada 4-D: /health público ya no lleva versión
                    // salvo diagnóstico público u operador.
                    match json["version"].as_str() {
                        Some(v) => println!("✅ Hub is OPERATIONAL (v{v})"),
                        None => println!("✅ Hub is OPERATIONAL"),
                    }
                }
                _ => println!("❌ Hub is OFFLINE or unreachable (http://127.0.0.1:{inst_port})"),
            }
        }
        Commands::Doctor => {
            println!("🩺 Tylluan Diagnostic Scan (v{})", env!("CARGO_PKG_VERSION"));
            println!("{}\n", "─".repeat(48));

            let mut all_ok = true;

            // ── 1. Binary & version ──
            print!("[1/8] Binary version: {} ... ", env!("CARGO_PKG_VERSION"));
            println!("✅");

            // ── 2. Config file ──
            let config_paths = [
                PathBuf::from("tylluan.toml"),
                std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|h| PathBuf::from(h).join(".tylluan").join("tylluan.toml"))
                    .unwrap_or_default(),
            ];
            let config_ok = config_paths.iter().any(|p| p.exists() && p.is_file());
            if config_ok {
                let p = config_paths.iter().find(|p| p.exists()).unwrap();
                let raw = match std::fs::read_to_string(p) {
                    Ok(c) => c,
                    Err(e) => { println!("❌ (read error: {e})"); all_ok = false; String::new() }
                };
                if !raw.is_empty() {
                    match raw.parse::<toml::Value>() {
                        Ok(_) => println!("[2/8] Config file: {} ... ✅", p.display()),
                        Err(e) => { println!("[2/8] Config file: {} ... ❌ (invalid TOML: {})", p.display(), e); all_ok = false; }
                    }
                }
            } else {
                println!("[2/8] Config file: not found (tylluan.toml) ... ⚠️");
                println!("       Run 'tylluan install --profile portable' to create one.");
            }

            // ── 3. Python, dependencias y programas (misma comprobación que
            // en cada inicio; rango 3.11-3.14 como los instaladores) ──
            println!("[3/8] Requisitos:");
            let exe_dir_req = find_kernel_exe()
                .ok()
                .or_else(|| std::env::current_exe().ok())
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_default();
            let home_req = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let faltan = requisitos::missing(&requisitos::probe(&exe_dir_req, home_req.as_deref()));
            if faltan.is_empty() {
                println!("       Python, dependencias y git ... ✅");
            }
            if !requisitos::report(&faltan) {
                all_ok = false;
            }

            // ── 4. Guilds installed ──
            // INS-LINUX-DOCTOR-RUTA-GUILDS: se resuelve como el kernel
            // (`cwd -> ejecutable -> <install>/bin/guilds`), no solo
            // `./guilds/core`, y el mensaje de fallo nombra rutas que existen.
            let cwd = std::env::current_dir().unwrap_or_default();
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf));
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let guilds_core = resolve_guilds_core(&guilds_root_candidates(
                &cwd,
                exe_dir.as_deref(),
                home.as_deref(),
            ));
            match guilds_core {
                Some(guild_dir) => {
                    let count = match std::fs::read_dir(&guild_dir) {
                        Ok(entries) => entries.filter_map(|e| e.ok()).filter(|e| e.path().extension().is_some_and(|x| x == "py" || x == "rs")).count(),
                        Err(_) => 0,
                    };
                    println!("[4/8] Guilds core: {} guilds at {} ... ✅", count, guild_dir.display());
                }
                None => {
                    println!("[4/8] Guilds core: not found ... ⚠️");
                    println!("       Probed ./guilds/core, <install>/bin/guilds, ~/.tylluan/bin/guilds.");
                    println!("       Re-run install.sh (or the release archive) if the guilds are missing.");
                }
            }

            // ── 5. Embedding model cache ──
            let models_dir = PathBuf::from("models");
            let model_cache_ok = models_dir.exists() && std::fs::read_dir(&models_dir).is_ok_and(|mut e| e.next().is_some());
            if model_cache_ok {
                let size = models_dir_approx_size(&models_dir);
                println!("[5/8] Embedding model: cached (~{} MB) ... ✅", size / 1024 / 1024);
            } else {
                println!("[5/8] Embedding model: not cached ... ⚠️");
                println!("       BM25-only mode active. Run 'tylluan download-models' for semantic search.");
            }

            // ── 6. Port free ──
            let port_free = std::net::TcpListener::bind(("127.0.0.1", inst_port)).is_ok();
            if port_free {
                println!("[6/8] Port {inst_port}: available ... ✅");
            } else {
                println!("[6/8] Port {inst_port}: in use (kernel likely running) ... ✅");
            }

            // ── 7. Kernel health (online check) ──
            let kernel_running = !port_free;
            if kernel_running {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(5))
                    .build()?;
                let url = format!("http://127.0.0.1:{inst_port}/health");
                match client.get(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let json: serde_json::Value = resp.json().await?;
                        let status = json.get("status").and_then(|s| s.as_str()).unwrap_or("ok");
                        println!("[7/8] Kernel: running ({status}) ... ✅");
                        // Also fetch detailed doctor report
                        let doctor_url = format!("http://127.0.0.1:{inst_port}/api/v1/doctor");
                        if let Ok(resp) = client.get(&doctor_url).send().await
                            && let Ok(report) = resp.json::<serde_json::Value>().await {
                                if let Some(guilds) = report["guilds"].as_array() {
                                    let down: Vec<_> = guilds.iter()
                                        .filter(|g| g["running"].as_bool() == Some(false))
                                        .filter_map(|g| g["name"].as_str())
                                        .collect();
                                    if !down.is_empty() {
                                        println!("       Guilds DOWN: {}", down.join(", "));
                                    }
                                }
                                if let Some(suggestions) = report["suggestions"].as_array()
                                    && !suggestions.is_empty() {
                                        println!("\n   Suggestions:");
                                        for s in suggestions {
                                            if let Some(s) = s.as_str() {
                                                println!("   - {s}");
                                            }
                                        }
                                    }
                            }
                    }
                    Ok(resp) => println!("[7/8] Kernel: error {} ... ❌", resp.status()),
                    Err(_) => println!("[7/8] Kernel: unreachable despite port open ... ❌"),
                }
            } else {
                println!("[7/8] Kernel: not running ... ⚪");
                println!("       Start with 'tylluan start'");
            }

            println!("\n{}", "─".repeat(48));
            if all_ok {
                println!("✅ All checks passed — Tylluan is ready.");
            } else {
                println!("⚠️ Some checks failed — review items marked ❌ above.");
                println!("   Run 'tylluan doctor' again after resolving issues.");
            }
        }
        Commands::Link { host, my_id, addr, relay, listen } => {
            let dir = default_install_dir().context("no home directory")?;
            if my_id {
                println!("{}", link::load_or_create_key(&dir)?.public());
            } else {
                let host = host.context("give the host node id, or --my-id")?;
                link::run(&dir, &host, addr, &relay, listen).await?;
            }
        }
        Commands::Nebula { action } => {
            run_nebula(action)?;
        }
        Commands::Inference { action, port, token } => {
            run_inference(action, port.unwrap_or(inst_port), token).await?;
        }
        Commands::Sentinel { action, port, token } => {
            run_sentinel(action, port.unwrap_or(inst_port), token).await?;
        }
        Commands::Logs { follow } => {
            let log_file = logs_file_path_from(std::env::var("TYLLUAN_DATA_DIR").ok().as_deref());
            if !log_file.exists() {
                println!("⚠️ No log file found at {}", log_file.display());
                return Ok(());
            }

            if follow {
                // Simplified tail -f
                let mut cmd = Command::new("powershell");
                cmd.args(["-NoProfile", "-Command", "Get-Content -LiteralPath $env:TYLLUAN_LOG_PATH -Wait -Tail 20"])
                    .env("TYLLUAN_LOG_PATH", &log_file)
                    .env_remove("PSModulePath");
                cmd.spawn()?.wait()?;
            } else {
                let content = std::fs::read_to_string(&log_file)?;
                println!("{content}");
            }
        }
        Commands::DownloadModels => {
            let exe_path = find_kernel_exe()?;
            Command::new(exe_path)
                .arg("--download-models")
                .status()?;
        }
        Commands::Join { name, url, client, server_name, print_only } => {
            let install_dir = default_install_dir().context("no home directory")?;
            let url = url.unwrap_or_else(|| format!("http://127.0.0.1:{inst_port}"));
            join::join(&install_dir, join::JoinOptions { name, client, url, server_name, print_only }).await?;
        }
        Commands::AgentHeaders { name, port } => {
            let install_dir = default_install_dir().context("no home directory")?;
            join::agent_headers(&install_dir, port, &name)?;
        }
        Commands::Agents { url, token, action } => {
            let token = resolve_cli_token(token).or_else(|| {
                let file = std::fs::read_to_string(default_install_dir()?.join(".tylluan-token")).ok();
                pick_token(None, None, file)
            });
            let url = url.unwrap_or_else(|| format!("http://127.0.0.1:{inst_port}"));
            join::agents(&url, token, action, join::confirm_in_terminal).await?;
        }
        Commands::Connect { url, host, token } => {
            let base = resolve_url(url, host)?;
            let identity_url = format!("{}/api/v1/federation/identity", base.trim_end_matches('/'));

            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;

            let mut req = client.get(&identity_url);
            if let Some(ref t) = token {
                req = req.bearer_auth(t);
            }

            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let json: serde_json::Value = resp.json().await?;
                    println!("✅ Connected to Tylluan at {base}");
                    println!("   Node ID:    {}", json["node_id"].as_str().unwrap_or("?"));
                    println!("   Public Key: {}", json["public_key"].as_str().unwrap_or("?"));
                    println!("   Version:    {}", json["tylluan_version"].as_str().unwrap_or("?"));
                    if let Some(addr) = json["external_address"].as_str().filter(|a| !a.is_empty()) {
                        println!("   External:   {addr}");
                    }
                }
                Ok(resp) => {
                    anyhow::bail!("remote returned {} — check URL and auth token", resp.status());
                }
                Err(e) => {
                    anyhow::bail!("could not reach {base}: {e}");
                }
            }
        }
        Commands::Audit { .. } => {
            println!("🔍 Audit chain verification...");
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let verify_url = format!("http://127.0.0.1:{inst_port}/api/v1/audit/verify");
            // CLI-AUDIT-RESUME-SIN-TOKEN: con `dev_mode = false` este GET sin bearer devolvia 401 y
            // la CLI decia "Hub returned error status: 401" en vez de verificar la cadena.
            let token = resolve_cli_token(None);
            match with_optional_bearer(client.get(&verify_url), &token).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let json: serde_json::Value = resp.json().await?;
                    let status = json["status"].as_str().unwrap_or("unknown");
                    let icon = match status {
                        "clean" => "✅",
                        "tampered" => "🚨",
                        _ => "⚠️",
                    };
                    println!("{icon} Chain integrity: {status}");
                    println!("   Valid entries:   {}", json["valid_count"]);
                    println!("   Tampered entries: {}", json["tampered_count"]);
                }
                Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
            }
        }
        Commands::ExportExamples { out } => {
            println!("📦 Exporting LLM decision examples (CoherenceGate dataset)...");
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()?;
            let url = format!("http://127.0.0.1:{inst_port}/api/v1/llm-examples/export");
            match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let stats_json = resp
                        .headers()
                        .get("X-Export-Stats")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("{}")
                        .to_string();
                    let body = resp.text().await?;
                    let path = out.unwrap_or_else(|| {
                        std::path::PathBuf::from("llm_decision_examples.jsonl")
                    });
                    std::fs::write(&path, &body)?;
                    let stats: serde_json::Value = serde_json::from_str(&stats_json).unwrap_or_default();
                    let total = stats["total"].as_u64().unwrap_or(0);
                    let train = stats["train"].as_u64().unwrap_or(0);
                    let heldout = stats["heldout"].as_u64().unwrap_or(0);
                    let agreement = stats["gate_llm_agreement"].as_f64().unwrap_or(0.0);
                    println!("✅ Exported {total} examples to {}", path.display());
                    println!("   Split:        {train} train / {heldout} heldout (determinista por node_id, sin leak)");
                    println!("   Acuerdo gate↔LLM: {:.1}%", agreement * 100.0);
                }
                Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
            }
        }
        Commands::Eval { action } => match action {            EvalAction::Longmemevals { num_queries, seed } => {
                println!("🧪 Running LongMemEval-S benchmark...");
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(300))
                    .build()?;
                let url = format!("http://127.0.0.1:{inst_port}/api/v1/eval/run");
                let body = serde_json::json!({
                    "benchmark": "longmemeval-s",
                    "num_queries": num_queries.unwrap_or(30),
                    "seed": seed.unwrap_or(42),
                });
                match client.post(&url).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let json: serde_json::Value = resp.json().await?;
                        if json["ok"] == false {
                            println!("❌ Benchmark failed: {}", json["error"]);
                        } else if let Some(r) = json["result"].as_object() {
                            let recall_1 = r["recall_at_1"].as_f64().unwrap_or(0.0);
                            let recall_5 = r["recall_at_5"].as_f64().unwrap_or(0.0);
                            let recall_10 = r["recall_at_10"].as_f64().unwrap_or(0.0);
                            let mean_lat = r["mean_latency_ms"].as_f64().unwrap_or(0.0);
                            let p95_lat = r["p95_latency_ms"].as_f64().unwrap_or(0.0);
                            let hash = r["result_hash"].as_str().unwrap_or("?");
                            let n = r["num_queries"].as_u64().unwrap_or(0);
                            println!("✅ LongMemEval-S complete ({n} queries):");
                            println!("   Recall@1:  {recall_1:.1}%");
                            println!("   Recall@5:  {recall_5:.1}%");
                            println!("   Recall@10: {recall_10:.1}%");
                            println!("   Latency:   mean={mean_lat:.0}ms p95={p95_lat:.0}ms");
                            println!("   Hash:      {hash}");
                            println!("   (Run 'tylluan eval list' to see all results)");
                        }
                    }
                    Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                    Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                }
            }
            EvalAction::List => {
                println!("📊 Past benchmark results...");
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(10))
                    .build()?;
                let url = format!("http://127.0.0.1:{inst_port}/api/v1/eval/results");
                match client.get(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let json: serde_json::Value = resp.json().await?;
                        let empty_vec = vec![];
                        let results = json["results"].as_array().unwrap_or(&empty_vec);
                        if results.is_empty() {
                            println!("   No results yet. Run 'tylluan eval longmemeval-s' first.");
                        } else {
                            for (i, r) in results.iter().enumerate() {
                                let recall_1 = r["recall_at_1"].as_f64().unwrap_or(0.0);
                                let recall_5 = r["recall_at_5"].as_f64().unwrap_or(0.0);
                                let recall_10 = r["recall_at_10"].as_f64().unwrap_or(0.0);
                                let mean_lat = r["mean_latency_ms"].as_f64().unwrap_or(0.0);
                                let hash = r["result_hash"].as_str().unwrap_or("?");
                                let n = r["num_queries"].as_u64().unwrap_or(0);
                                println!("   {}. {} ({} queries)", i + 1, r["benchmark"], n);
                                println!("      R@1={recall_1:.1}% R@5={recall_5:.1}% R@10={recall_10:.1}%  lat={mean_lat:.0}ms");
                                println!("      hash: {hash}");
                            }
                        }
                    }
                    Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                    Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                }
            }
        },
        Commands::Install { profile, dir, force, no_start, port } => {
            let install_port = port.unwrap_or(inst_port);
            let install_dir = dir.unwrap_or_else(|| {
                let home = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .expect("Cannot determine home directory — use --dir");
                PathBuf::from(home).join(".tylluan")
            });

            std::fs::create_dir_all(&install_dir)
                .with_context(|| format!("Failed to create directory: {}", install_dir.display()))?;

            let config_path = install_dir.join("tylluan.toml");

            if config_path.exists() && !force {
                anyhow::bail!(
                    "{} already exists. Use --force to overwrite.",
                    config_path.display()
                );
            }

            // D192: el config de una instancia declara SU puerto. El valor por
            // defecto sigue siendo el de la instancia del CLI (47004 para `default`).
            let toml = generate_config(profile, install_port);
            std::fs::write(&config_path, &toml)
                .with_context(|| format!("Failed to write {}", config_path.display()))?;

            println!("✅ tylluan.toml written to {}", config_path.display());
            println!("   Profile: {profile}");

            if profile != InstallProfile::Portable {
                let model_name = match profile {
                    InstallProfile::Clinic => "BGE-Small (134MB)",
                    _ => "mxbai-embed-large (1024d)",
                };
                println!("📥 Downloading {model_name} embedding model...");
                let exe_path = find_kernel_exe()?;
                let status = Command::new(exe_path)
                    .arg("--download-models")
                    .status()
                    .with_context(|| "Failed to run model download")?;
                if !status.success() {
                    anyhow::bail!("Model download failed (exit code: {:?})", status.code());
                }
                println!("✅ Model download complete.");
            } else {
                println!("   BM25-only mode. No downloads needed.");
            }

            if no_start {
                println!("Kernel not started (--no-start).");
                return Ok(());
            }

            let original_dir = std::env::current_dir()?;
            std::env::set_current_dir(&install_dir)?;

            let exe_path = find_kernel_exe()?;
            if start_preflight_guard(install_port).is_ok() {
                requisitos::on_start(exe_path.parent().unwrap_or(Path::new("")));
            }
            let child = match preflight_then_spawn(install_port, || {
                println!("🚀 Starting Tylluan kernel...");
                Command::new(&exe_path).spawn()
            }) {
                Ok(child) => child
                    .with_context(|| format!("Failed to launch kernel at {}", exe_path.display()))?,
                Err(occupied) => {
                    eprintln!(
                        "❌ El puerto {} ya está ocupado por otro proceso: no se lanza el kernel. \
                         Si es un Tylluan ya en marcha, `tylluan-cli status` lo confirma; \
                         si es otro programa, ciérralo o cambia [nexus].port / usa `--port`.",
                        occupied.port
                    );
                    std::process::exit(occupied.exit_code);
                }
            };

            println!("✅ Kernel started with PID: {}", child.id());

            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(2))
                .build()?;
            let url = format!("http://127.0.0.1:{inst_port}/health");

            for i in 1..=30 {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                match client.get(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        println!();
                        println!("🎉 Tylluan is running at http://127.0.0.1:{inst_port}");
                        println!();
                        println!("   Connect your MCP client:");
                        println!("     Claude Desktop -> Settings > Connectors > Custom Connector, URL http://127.0.0.1:{inst_port}/mcp");
                        println!("                      (no escribir type:http en claude_desktop_config.json: no documentado para Desktop)");
                        println!("     Claude Code   -> /mcp add tylluan --transport http http://127.0.0.1:{inst_port}/mcp --header \"Authorization: Bearer <token>\"");
                        println!("     curl          -> curl http://127.0.0.1:{inst_port}/health");
                        break;
                    }
                    _ if i == 30 => {
                        println!("⚠️ Kernel started but not ready within 30s.");
                        println!("   Check logs: {}", install_dir.join("logs").join("kernel.log").display());
                    }
                    _ => {}
                }
            }

            let _ = std::env::set_current_dir(&original_dir);
        }
        Commands::Update { check, install, update_pubkey, require_signature, no_require_signature, allow_downgrade, reset_update_state, no_health_check } => {
            println!("🔍 Checking for updates...");
            let repo = "Forja-orca/tylluan";
            let current_ver = env!("CARGO_PKG_VERSION");
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .user_agent("tylluan-update/1.0")
                .build()?;

            let release_url = format!("https://api.github.com/repos/{repo}/releases/latest");
            let resp = client.get(&release_url).send().await?;

            if !resp.status().is_success() {
                println!("❌ Failed to check updates: HTTP {}", resp.status());
                return Ok(());
            }

            let release: serde_json::Value = resp.json().await?;
            let latest_tag = release["tag_name"]
                .as_str()
                .filter(|tag| !tag.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("Latest release has no usable tag_name; refusing to update"))?;
            let latest_ver = latest_tag.trim_start_matches('v');

            match compare_versions(current_ver, latest_ver)? {
                std::cmp::Ordering::Equal => {
                    println!("✅ Tylluan v{current_ver} is up to date.");
                    return Ok(());
                }
                std::cmp::Ordering::Less => {
                    if allow_downgrade {
                        println!("⚠️ Vuelta atras explicita (--allow-downgrade): v{current_ver} → v{latest_ver}. Tu decides.");
                    } else {
                        println!("✅ Tylluan v{current_ver} is already newer than v{latest_ver}; not downgrading. (Para volver atras a proposito: --allow-downgrade)");
                        return Ok(());
                    }
                }
                std::cmp::Ordering::Greater => {
                    println!("📦 Update available: v{current_ver} → v{latest_ver}");
                }
            }

            match update_action(check, install) {
                "check" => {
                    println!("   Run 'tylluan update --install' para instalar (orden explicita).");
                    return Ok(());
                }
                "notice" => {
                    println!("   Aviso: hay una version nueva. NO se instala nada sin orden.");
                    println!("   Para instalar: tylluan update --install");
                    return Ok(());
                }
                _ => {} // "install": continua con la descarga
            }

            // Detect current platform.
            let target = detect_update_target();
            let archive_name = format!("tylluan-{target}.tar.gz");
            let base_url = format!("https://github.com/{repo}/releases/download/{latest_tag}");
            let download_url = format!("{base_url}/{archive_name}");
            let checksums_url = format!("{base_url}/checksums.txt");

            // E-03: the checksum must come from a different transport object than
            // the archive it authenticates. A checksum embedded in the same tar
            // only detects accidental corruption, not substitution.
            println!("🔐 Verifying release checksum from {checksums_url} ...");
            let checksums_resp = client.get(&checksums_url).send().await.with_context(|| {
                format!("Could not download checksums.txt for {latest_tag}")
            })?;
            if !checksums_resp.status().is_success() {
                anyhow::bail!(
                    "Release {latest_tag} does not publish a separate checksums.txt (HTTP {}). \
                     Refusing to update without an independent checksum.",
                    checksums_resp.status()
                );
            }
            let checksums_text = checksums_resp
                .text()
                .await
                .context("Could not read checksums.txt")?;
            let expected_hash = checksum_for_asset(&checksums_text, &archive_name)
                .ok_or_else(|| anyhow::anyhow!(
                    "checksums.txt has no entry for {archive_name}; refusing to update"
                ))?;

            // Oleada2-C bloque 5: manifiesto firmado (minisign) + anti-rollback.
            // Interruptores del operador documentados en update_manifest.rs.
            let policy = if no_require_signature {
                update_manifest::SignaturePolicy::Relaxed
            } else if require_signature {
                update_manifest::SignaturePolicy::Require
            } else {
                update_manifest::SignaturePolicy::Default
            };
            // F oleada2: TYLLUAN_UPDATE_PUBKEY fijada pero ilegible = error
            // duro (resolve_pubkey), nunca fail-open silencioso a sin-clave.
            let pubkey_text: Option<String> = update_manifest::resolve_pubkey(
                update_pubkey.as_deref(),
                std::env::var("TYLLUAN_UPDATE_PUBKEY").ok().as_deref(),
            )?;
            let manifest_url = format!("{base_url}/update-manifest.json");
            let manifest_resp = client.get(&manifest_url).send().await.ok();
            let manifest_bytes: Option<Vec<u8>> = match manifest_resp {
                Some(resp) if resp.status().is_success() => {
                    resp.bytes().await.ok().map(|b| b.to_vec())
                }
                _ => None,
            };
            let signature_text: Option<String> = match client
                .get(format!("{manifest_url}.minisig")).send().await {
                Ok(resp) if resp.status().is_success() => resp.text().await.ok(),
                _ => None,
            };
            let mut verified_manifest: Option<update_manifest::UpdateManifest> = None;
            let mut verified_state = update_manifest::UpdateState::default();
            match (&manifest_bytes, policy) {
                (Some(bytes), _) => {
                    let decision = update_manifest::decide_signature(
                        policy, pubkey_text.as_deref(), bytes, signature_text.as_deref())?;
                    match decision {
                        update_manifest::SignatureDecision::Verified =>
                            println!("🔏 Firma del manifiesto verificada (minisign)."),
                        update_manifest::SignatureDecision::ChecksumOnlyNoKey =>
                            println!("⚠️ Sin clave publica fijada: se verifica solo el checksum. Fija la clave del equipo con --update-pubkey para exigir firma."),
                        update_manifest::SignatureDecision::RelaxedByOperator =>
                            println!("⚠️ Firma no exigida por decision tuya (--no-require-signature)."),
                    }
                    let manifest = update_manifest::parse_manifest(bytes)?;
                    if manifest.version.trim_start_matches('v') != latest_ver
                        || manifest.archive != archive_name {
                        anyhow::bail!(
                            "el manifiesto no corresponde a esta release ({} / {}); no se instala",
                            manifest.version, manifest.archive);
                    }
                    if !manifest.sha256.eq_ignore_ascii_case(&expected_hash) {
                        anyhow::bail!("el manifiesto firmado y checksums.txt no coinciden; no se instala");
                    }
                    let bin_dir = std::env::current_exe()?
                        .parent().map(|p| p.to_path_buf())
                        .unwrap_or_else(|| PathBuf::from("."));
                    // B23: estado corrupto/borrado para con recuperacion
                    // guiada; nunca secuencia 0 en silencio.
                    let (state, cuarentena) = update_manifest::load_state_recovering(
                        &bin_dir,
                        reset_update_state,
                    )?;
                    if let Some(cuarentena) = cuarentena {
                        println!(
                            "⚠️ Estado anti-rollback apartado en cuarentena: {} (recuperacion guiada tuya, --reset-update-state; no se ha borrado)",
                            cuarentena.display()
                        );
                    }
                    update_manifest::check_anti_rollback(&manifest, &state, allow_downgrade)?;
                    verified_state = state;
                    verified_manifest = Some(manifest);
                }
                (None, update_manifest::SignaturePolicy::Default)
                    if pubkey_text.is_none() => {
                    println!("⚠️ La release no publica manifiesto firmado y no tienes clave fijada: se sigue con checksum independiente (uso normal).");
                }
                (None, update_manifest::SignaturePolicy::Relaxed) => {
                    println!("⚠️ Sin manifiesto firmado; sigues por decision tuya (--no-require-signature).");
                }
                (None, _) => {
                    anyhow::bail!(
                        "la release no publica update-manifest.json y la firma es obligatoria                          en tu configuracion; no se instala. Relaja con --no-require-signature si es tu decision.");
                }
            }

            println!("📦 Downloading {archive_name} ...");
            let download_resp = client.get(&download_url).send().await?;
            if !download_resp.status().is_success() {
                println!("❌ Download failed: HTTP {} — unsupported platform: {}", download_resp.status(), target);
                println!("   Manual download: https://github.com/{repo}/releases");
                return Ok(());
            }

            let bytes = download_resp.bytes().await?;
            verify_sha256(&bytes, &expected_hash)?;

            let current_exe = std::env::current_exe()?;
            let parent = current_exe.parent().unwrap_or(std::path::Path::new("."));
            let stage = parent.join(format!(".tylluan-update-{}.stage", std::process::id()));
            if stage.exists() {
                std::fs::remove_dir_all(&stage)
                    .with_context(|| format!("Could not clear stale staging dir {}", stage.display()))?;
            }
            std::fs::create_dir_all(&stage)
                .with_context(|| format!("Could not create staging dir {}", stage.display()))?;

            let names = update_binary_names();
            let names_vec: Vec<String> = names.to_vec();
            let staged = extract_update_binaries(&bytes, &stage);
            let result = staged.and_then(|staged| {
                let parent_buf = parent.to_path_buf();
                let cli_name = names_vec[1].clone();
                update_manifest::install_with_rollback(
                    parent,
                    &names_vec,
                    || install_staged_binaries(&staged, &parent_buf).map(|_| ()),
                    || {
                        if no_health_check {
                            println!("⚠️ Health-check desactivado por ti (--no-health-check): sin rollback automatico si no arranca.");
                            return Ok("sin health-check".to_string());
                        }
                        update_manifest::health_check_binary(&parent_buf.join(&cli_name))
                    },
                )?;
                Ok(names_vec.iter().map(|n| parent.join(n)).collect::<Vec<PathBuf>>())
            });
            let _ = std::fs::remove_dir_all(&stage);
            let installed = result?;
            if let Some(manifest) = &verified_manifest {
                update_manifest::save_state_after_load(parent, manifest, &verified_state)?;
            }
            for path in &installed {
                println!("✅ Installed {}", path.display());
            }
            // Guilds and their pinned versions travel in the same verified archive.
            match update_guilds::refresh(&bytes, parent, current_ver) {
                Ok(update_guilds::Refresh::Updated { previous }) => {
                    println!("✅ Guilds refreshed; the next start applies their pinned dependencies.");
                    if let Some(previous) = previous {
                        println!("   Previous copy kept at {}", previous.display());
                    }
                }
                Ok(update_guilds::Refresh::NotShipped) => {
                    println!("⚠️ This release ships no guilds/: the installed ones stay.");
                }
                Err(error) => anyhow::bail!(
                    "The binaries were updated but the guilds were not ({error:#}). Stop the kernel and run the installer of v{latest_ver}."
                ),
            }
            println!("✅ Updated to Tylluan v{latest_ver}");
            println!("   Restart the kernel with 'tylluan start' for changes to take effect.");
        }
        Commands::Service { action } => {
            handle_service(action)?;
        }
        Commands::Recovery { action } => {
            handle_recovery(action)?;
        }
        Commands::New { what } => match what {
            NewWhat::Guild { name } => {
                let snake = name.trim().to_lowercase().replace(' ', "_");
                if !snake.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    anyhow::bail!("Guild name must be snake_case (letters, numbers, underscores only). Got: '{name}'");
                }

                let guild_dir = std::path::Path::new("guilds").join("core");
                let tests_dir = std::path::Path::new("tests").join("guilds");
                let guild_path = guild_dir.join(format!("{snake}.py"));
                let test_path = tests_dir.join(format!("test_{snake}.py"));

                if guild_path.exists() {
                    anyhow::bail!("Guild already exists at {}", guild_path.display());
                }

                std::fs::create_dir_all(&guild_dir)
                    .with_context(|| format!("Failed to create {}", guild_dir.display()))?;
                std::fs::create_dir_all(&tests_dir)
                    .with_context(|| format!("Failed to create {}", tests_dir.display()))?;

                let display_name = snake.replace('_', " ").split(' ').map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        None => String::new(),
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    }
                }).collect::<Vec<_>>().join(" ");

                let guild_src = format!(
                    r##"""TylluanNexus {display_name} Guild — <description>

Status: draft
"""

CAPABILITIES = {{
    "process_execution": False,
    "filesystem_scope": ["/"],
    "network_hosts": [],
}}

from mcp.server.fastmcp import FastMCP
from guilds.core import utils

mcp = FastMCP("tylluan-{snake}")


@mcp.tool()
async def my_tool(query: str) -> str:
    """Describe what this tool does.

    Args:
        query: Input parameter description.
    """
    return f"Hello from {snake}! You said: {{query}}"
"##
                );

                let test_src = format!(
                    r##"""Tests for the {snake} guild."""

import pytest
from guilds.core.{snake} import mcp


def test_{snake}_tool_registered():
    """Verify the tool is registered."""
    tools = mcp._tool_manager.list_tools()
    assert len(tools) >= 1
    names = [t.name for t in tools]
    assert "my_tool" in names
"##
                );

                std::fs::write(&guild_path, &guild_src)
                    .with_context(|| format!("Failed to write {}", guild_path.display()))?;
                std::fs::write(&test_path, &test_src)
                    .with_context(|| format!("Failed to write {}", test_path.display()))?;

                println!("✅ Created guild: {}", guild_path.display());
                println!("✅ Created test:  {}", test_path.display());
                println!();
                println!("📋 Next steps:");
                println!("   1. Edit  {}  to add your tool logic", guild_path.display());
                println!("   2. Run   pytest {}  to verify", test_path.display());
                println!("   3. Your guild auto-registers on next kernel restart");
            }
        },
        Commands::Sandbox { action, token } => {
            // T-DSH-83: same bearer pattern as `stop` (main.rs stop_instance),
            // but with the env/file fallback the operator asked for. No token
            // resolved => no Authorization header (dev_mode=true behaviour).
            let token = resolve_cli_token(token);
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let base = format!("http://127.0.0.1:{inst_port}");
            match action {
                SandboxCommand::Status => {
                    let url = format!("{base}/api/v1/config");
                    match with_optional_bearer(client.get(&url), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let config: serde_json::Value = resp.json().await?;
                            let sb = &config["security"]["sandbox"];
                            println!("🔒 Sandbox Profile");
                            println!("   Enabled: {}", sb["enabled"].as_bool().unwrap_or(false));
                            println!("   Global:  {}", sb["profile"].as_str().unwrap_or("balanced"));
                            if let Some(overrides) = sb["guild_overrides"].as_object()
                                && !overrides.is_empty() {
                                    println!("   Guild overrides:");
                                    for (guild, profile) in overrides {
                                        println!("     {} → {}", guild, profile.as_str().unwrap_or("?"));
                                    }
                                }
                        }
                        Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
                SandboxCommand::Set { profile } => {
                    let url = format!("{base}/api/v1/config/sandbox-profile");
                    match with_optional_bearer(client.post(&url).json(&serde_json::json!({ "profile": profile })), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let json: serde_json::Value = resp.json().await?;
                            println!("✅ Global sandbox profile set to: {}", json["profile"]);
                        }
                        Ok(resp) => {
                            let json: serde_json::Value = resp.json().await.unwrap_or_default();
                            println!("❌ {}", json["error"].as_str().unwrap_or("unknown error"));
                        }
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
                SandboxCommand::Guild { name, profile } => {
                    let url = format!("{base}/api/v1/config/sandbox-profile/guild");
                    match with_optional_bearer(client.post(&url).json(&serde_json::json!({ "guild": name, "profile": profile })), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let json: serde_json::Value = resp.json().await?;
                            println!("✅ Guild '{}' sandbox override set to: {}", name, json["profile"]);
                        }
                        Ok(resp) => {
                            let json: serde_json::Value = resp.json().await.unwrap_or_default();
                            println!("❌ {}", json["error"].as_str().unwrap_or("unknown error"));
                        }
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
                SandboxCommand::Session { agent_id, profile } => {
                    let url = format!("{base}/api/v1/config/sandbox-profile/session");
                    match with_optional_bearer(client.post(&url).json(&serde_json::json!({ "agent_id": agent_id, "profile": profile })), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            println!("✅ Session override for agent '{agent_id}' set to: {profile} (in-memory, lost on restart)");
                        }
                        Ok(resp) => {
                            let json: serde_json::Value = resp.json().await.unwrap_or_default();
                            println!("❌ {}", json["error"].as_str().unwrap_or("unknown error"));
                        }
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
                SandboxCommand::UnsetGuild { name } => {
                    let url = format!("{base}/api/v1/config/sandbox-profile/guild/{name}");
                    match with_optional_bearer(client.delete(&url), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            println!("✅ Guild '{name}' override removed — falls back to global profile");
                        }
                        Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                            println!("ℹ️ Guild '{name}' had no override set");
                        }
                        Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
                SandboxCommand::UnsetSession { agent_id } => {
                    let url = format!("{base}/api/v1/config/sandbox-profile/session/{agent_id}");
                    match with_optional_bearer(client.delete(&url), &token).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            println!("✅ Session override for '{agent_id}' cleared");
                        }
                        Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                        Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
                    }
                }
            }
        }
        Commands::Resume { agent_id } => {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let url = format!("http://127.0.0.1:{inst_port}/api/v1/sessions/resume");
            // CLI-AUDIT-RESUME-SIN-TOKEN: mismo caso que `audit`; el helper ya existia.
            let token = resolve_cli_token(None);
            match with_optional_bearer(client.get(&url).query(&[("agent_id", &agent_id)]), &token)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let json: serde_json::Value = resp.json().await?;
                    println!("📋 Resume session for agent: {}", json["agent_id"]);
                    if json["found"].as_bool().unwrap_or(false) {
                        println!("   Summary: {}", json["summary"].as_str().unwrap_or("(empty)"));
                        println!("   Node:    {} ({})", json["node_id"].as_str().unwrap_or("?"), json["node_type"].as_str().unwrap_or("?"));
                        println!("   Created: {}", json["created_at"].as_str().unwrap_or("?"));
                    } else {
                        println!("   Summary: (no session digest yet)");
                    }
                    if let Some(lt) = json.get("last_task").filter(|v| !v.is_null()) {
                        let stale = lt["stale"].as_bool().unwrap_or(false);
                        let stale_mark = if stale { " ⚠️ stale" } else { "" };
                        println!("   Last task: {}{}", lt["task"].as_str().unwrap_or("?"), stale_mark);
                    }
                    let pending = json["pending_actions_for_me"].as_array().map(|a| a.len()).unwrap_or(0);
                    if pending > 0 {
                        println!("   Pending actions: {pending}");
                    }
                    if json["identity"]["registered"].as_bool().unwrap_or(false) {
                        println!("   Identity: registered");
                    }
                }
                Ok(resp) => println!("❌ Hub returned error status: {}", resp.status()),
                Err(_) => println!("❌ Hub is OFFLINE — start it with 'tylluan start'"),
            }
        }
        Commands::Backup { dir, db, with_secrets, encrypt, require_all } => {
            backup::run_backup(&dir, &db, with_secrets, encrypt, require_all)?;
        }
        Commands::VerifyBackup { dir, target_dir, keep, accept_unverified_manifest } => {
            backup::run_verify_backup(&dir, target_dir.as_deref(), keep, accept_unverified_manifest)?;
        }
        Commands::Restore { dir, target_dir, port, allow_outside_data_dir, accept_unverified_manifest } => {
            backup::run_restore(&dir, port.unwrap_or(inst_port), target_dir.as_deref(), allow_outside_data_dir, accept_unverified_manifest).await?;
        }
        Commands::RepairFts { db, backup_dir, yes } => {
            repair_fts::run_repair_fts(&db, backup_dir.as_deref(), yes)?;
        }
        Commands::SetupHint { action } => match action {
            SetupHintAction::Repair { client, confirm } => {
                let reports = setup_hint::repair_client(&client, confirm)
                    .context("setup-hint repair")?;
                for r in &reports {
                    if !r.existed {
                        println!("  {} : no existe, nada que reparar", r.path.display());
                    } else if r.redactions == 0 {
                        println!("  {} : limpio (0 token en URLs)", r.path.display());
                    } else if r.written {
                        println!("  {} : REDACTADOS {} token(s) de URLs (fichero escrito)", r.path.display(), r.redactions);
                    } else {
                        println!("  {} : {} token(s) en URLs - dry-run, usa --confirm para redactar", r.path.display(), r.redactions);
                    }
                }
                if !confirm && reports.iter().any(|r| r.redactions > 0) {
                    println!("dry-run: ningun fichero fue modificado; repite con --confirm para redactar (nunca se borra nada)");
                }
            }
        },
    }

    Ok(())
}

/// Detects RAM and (best-effort) GPU presence and returns the recommended
/// InstallProfile. Never fabricates a signal it can't check: RAM comes from
/// `sysinfo` (real), GPU detection is a real `nvidia-smi` PATH probe (finds
/// an actual NVIDIA driver install) -- if that check is inconclusive on a
/// platform, this defaults to "no GPU assumed" rather than guessing yes.
///
/// Mapping (deliberately not "≤8GB->clinic" as an early draft of the roadmap
/// item phrased it -- that would recommend a 134MB model download for a
/// machine that can't spare the RAM; Portable/BM25-only is the correct
/// bottom tier, matching its own doc comment "runs on a potato"):
///   RAM < 8GB            -> Portable (BM25-only, zero downloads)
///   RAM >= 8GB, no GPU   -> Clinic   (BGE-Small, light semantic)
///   RAM >= 8GB, GPU seen -> Server   (mxbai-embed-large, full semantic)
fn detect_recommended_profile() -> (InstallProfile, String) {
    let mut sys = System::new();
    sys.refresh_memory();
    let total_ram_gb = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);

    let has_gpu = find_executable_in_path("nvidia-smi").is_some();

    let profile = if total_ram_gb < 8.0 {
        InstallProfile::Portable
    } else if has_gpu {
        InstallProfile::Server
    } else {
        InstallProfile::Clinic
    };

    let reason = format!(
        "{:.1} GB RAM detected, {} -> recommending '{}'",
        total_ram_gb,
        if has_gpu { "NVIDIA GPU detected (nvidia-smi found)" } else { "no GPU detected" },
        profile,
    );
    (profile, reason)
}

/// Best-effort executable lookup on PATH -- does not run the binary, only
/// checks presence, so this can't hang or fail on a system without a GPU.
fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let exe_name = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(&exe_name))
        .find(|candidate| candidate.is_file())
}

/// `tylluan start --setup`: detect hardware, print the recommendation, and
/// write tylluan.toml to the current directory -- but ONLY if none exists
/// there yet. Never overwrites an existing config; "sin editar TOML" is the
/// M19-P2 closure criterion, not "silently replace whatever the user has."
fn run_setup_wizard() -> Result<()> {
    let config_path = PathBuf::from("tylluan.toml");
    if config_path.exists() {
        println!("ℹ️  tylluan.toml already exists in this directory -- --setup does not overwrite it.");
        println!("   Delete it first (or run in an empty directory) to re-run the wizard.");
        return Ok(());
    }

    println!("🔍 Detecting hardware...");
    let (profile, reason) = detect_recommended_profile();
    println!("   {reason}");

    // `--setup` no acepta --port: usa el de la instancia del CLI (47004 en `default`).
    let toml = generate_config(profile, instances::DEFAULT_PORT);
    std::fs::write(&config_path, &toml)
        .with_context(|| format!("Failed to write {}", config_path.display()))?;

    println!("✅ tylluan.toml written ({profile} profile) -- no manual editing needed.");
    Ok(())
}

/// Generate a complete tylluan.toml for the given profile as a string with human-readable comments.
fn generate_config(profile: InstallProfile, port: u16) -> String {
    let (embedding_model, vector_dimensions) = match profile {
        InstallProfile::Portable => ("none", 0),
        InstallProfile::Clinic => ("bge-small", 384),
        InstallProfile::Server => ("mxbai-embed-large", 1024),
    };

    // T1102(a): portable ships with the reranker explicitly OFF. Portable's
    // promise is "boots offline with zero external dependencies", and the
    // cross-encoder needs an ONNX Runtime new enough for the pinned ort
    // (GetVersionString 1.22.x): a machine whose PATH carries an older
    // system dylib (1.5.2 reproduced on a Windows runner, 2026-10-12) would
    // otherwise reach ort on the boot path. Release builds use
    // panic="abort", so ort's version panic is a hard process kill — no
    // catch_unwind exists to soften it. The kernel ALSO re-verifies the
    // dylib version at every boot (onnx_runtime_ort_compatible) and falls
    // back to pure RRF if it is too old, so flipping this to `true` after
    // installing a current onnxruntime is safe and self-checked.
    // Clinic/Server keep SilvaConfig's default (true): they already ship
    // with ONNX models, and the boot-time compat probe is their safety net.
    let silva_block = match profile {
        InstallProfile::Portable => r#"# ── Silva graph search ─────────────────────────────────────────────
[silva]
# Portable assumes NO compatible ONNX Runtime on the machine: reranker OFF.
# Needs ONNX Runtime >= 1.22 for the pinned ort; an older system dylib
# would abort a release boot (panic="abort") before any fallback could run.
# Enable only after installing a current onnxruntime or setting
# ORT_DYLIB_PATH — the kernel re-checks the version at every boot anyway.
reranker_enabled = false
"#,
        InstallProfile::Clinic | InstallProfile::Server => "",
    };

    format!(
        r##"# ── TylluanNexus o3 Configuration ──────────────────────────────────
# Generated by: tylluan install --profile={profile}
# Edit this file to tune your hub instance.

# ── Core settings ───────────────────────────────────────────────────
[nexus]
host = "127.0.0.1"       # Listen address (localhost-only for security)
port = {port}               # HTTP/MCP gateway port (architecture invariant)
dev_mode = false          # NEVER enable in production — disables auth
# http+sse only: `tylluan install`/`tylluan start` spawn the kernel detached from
# any terminal. With "stdio" in this list the kernel reads EOF on its closed stdin
# and shuts down (HTTP included) a millisecond after "operational" -- seen on every
# fresh install in the v0.17.1 release smoke. Stdio is for MCP clients that launch
# the kernel themselves (--stdio).
transport = ["http", "sse"]

# ── Security ─────────────────────────────────────────────────────────
[security]
# encrypt_at_rest left unset on purpose: defaults to true only on binaries built
# with --features encryption (bundles SQLCipher+OpenSSL; Windows native
# supported with nasm, CI sqlcipher-vendored). Setting it to `true` here
# would be misleading on standard builds,
# which log a warning and run unencrypted instead of silently failing.
# Key resolved from: TYLLUAN_DB_KEY env var > OS keychain > file fallback.

# Agents join with `POST /api/v1/acl/enroll` and you approve them as
# `reader` or `writer`; both must be defined here. Anything else is `guest`,
# which can use no guild. Both start minimal on purpose: add guilds that read
# files or run commands (filesystem, git, code_analysis, bash) only for agents
# you would trust with your whole user account (a guild added to `writer` is
# granted to every enrolled writer).
[security.acl]
default_role = "guest"

[security.acl.roles]
guest = []
reader = ["knowledge", "coloquio"]
writer = ["knowledge", "coloquio"]

# ── Data paths ──────────────────────────────────────────────────────
[memory]
db_path = "./data/tylluan.db"

# ── Embedding model ─────────────────────────────────────────────────
# | profile  | model             | dim  | use case                  |
# |----------|-------------------|------|---------------------------|
# | portable | none              | 0    | BM25-only, offline-first  |
# | clinic   | bge-small         | 384  | light semantic (~134MB)   |
# | server   | mxbai-embed-large | 1024 | full semantic (1024d)     |
embedding_model = "{embedding_model}"
vector_dimensions = {vector_dimensions}
{silva_block}
# ── Vision (SmolVLM2) ───────────────────────────────────────────────
[vision]
model_path = "HuggingFaceTB/SmolVLM2-256M-Instruct"

# ── Timeouts (safe for CPU inference — do not lower) ────────────────
[timeouts]
system_guild_ms = 15_000
analysis_guild_ms = 60_000
heavy_guild_ms = 180_000
tool_call_secs = 3_600
handshake_secs = 120
mcp_heartbeat_ms = 8_000
lazy_timeout_secs = 300

# ── Guilds ──────────────────────────────────────────────────────────
# Always-on guilds that start with the kernel.
[guilds.core]
always_on = ["bash", "memory", "filesystem"]
"##
    )
}

#[derive(Subcommand)]
enum EvalAction {
    /// Run the LongMemEval-S benchmark (tests memory recall accuracy)
    Longmemevals {
        /// Number of query-document pairs (default: 30, max: 200)
        #[arg(short, long)]
        num_queries: Option<usize>,
        /// Random seed for reproducible results (default: 42)
        #[arg(short, long)]
        seed: Option<u64>,
    },
    /// List past benchmark results with hashes for reproducibility verification
    List,
}

/// R3 (Hermes/T4441): ¿este `stop` se apoya en un puerto/carpeta que pidió el
/// operador, o puede caer al camino de candidatos?
///
/// El CLI inyecta SIEMPRE el puerto de la instancia, así que el valor resuelto
/// nunca es `None`; si eso contara como "explícito", `stop` no podría caer nunca
/// al camino de candidatos (con un PID file ausente decía "no hay kernel" y
/// salía 0, sin parar nada). Solo cuentan las banderas del operador, y `--force`
/// las relaja a propósito.
fn stop_is_explicit(
    port: Option<u16>,
    data_dir: Option<&std::path::Path>,
    force: bool,
) -> bool {
    (port.is_some() || data_dir.is_some()) && !force
}

async fn run_stop(
    port: Option<u16>,
    instance_port: u16,
    data_dir: Option<&std::path::Path>,
    token: Option<String>,
    instance: &str,
    force: bool,
) -> Result<()> {
    // Hallazgo #3 fix: resolve the EXACT instance instead of sweeping every
    // process whose name contains "tylluan-nexus". The PID file here is the
    // same one the kernel writes at boot (anti_orphan_protection_and_gc) and
    // removes at shutdown, resolved with the same precedence the kernel uses.
    let resolved_port = port.unwrap_or(instance_port);
    let data_dir_resolved = stop::resolve_pid_data_dir(data_dir, Some(resolved_port));
    let pid_file = data_dir_resolved.join(stop::PID_FILE_NAME);
    let (pid_from_file, declared_instance) = match stop::read_pid_file_full(&pid_file) {
        Some((pid, declared)) => (Some(pid), declared),
        // Fichero ausente/ilegible: el resto de la resolución decide (y avisa).
        None => (None, None),
    };

    // C-17 (TL): si el PID file dice que ese kernel es de OTRA instancia, `stop`
    // ABORTA. Un aviso que no frena acaba parando el kernel equivocado; `--force`
    // es la salida explícita. Se comprueba antes de mirar procesos.
    stop::instance_allows_stop(declared_instance.as_deref(), instance, force)
        .map_err(|e| anyhow::anyhow!(e))?;

    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let mut candidates: Vec<u32> = Vec::new();
    for (pid, process) in sys.processes() {
        if stop::is_kernel_process_name(&process.name().to_string_lossy()) {
            candidates.push(pid.as_u32());
        }
    }

    // T-DSH-162: --port o --data-dir explicitos => SOLO se puede parar el kernel
    // que indique el PID file de ESA instancia; jamas el fallback a candidatos.
    // R3: ver `stop_is_explicit` — el puerto inyectado por el CLI NO cuenta.
    let explicit = stop_is_explicit(port, data_dir, force);
    let pid_alive = |pid: u32| sys.process(sysinfo::Pid::from_u32(pid)).is_some();
    let pid_is_kernel = |pid: u32| {
        sys.process(sysinfo::Pid::from_u32(pid))
            .map(|p| stop::is_kernel_process_name(&p.name().to_string_lossy()))
            .unwrap_or(false)
    };

    match stop::resolve_stop_target(pid_from_file, explicit, pid_alive, pid_is_kernel, &candidates)? {
        StopAction::Nothing => {
            if explicit {
                // T-DSH-162: mensaje claro y sin tocar otros kernels.
                println!("No hay kernel de esa instancia (puerto/carpeta); no toco otros kernels.");
            } else {
                println!("No running TylluanNexus kernel found.");
            }
            if pid_from_file.is_some() {
                println!(
                    "   (el PID file {} esta obsoleto: el kernel que describia ya no existe)",
                    pid_file.display()
                );
            }
        }
        StopAction::Ambiguous(ids) => {
            return Err(anyhow::anyhow!(
                "Multiple TylluanNexus kernels are running (PIDs: {ids:?}) and none was specified. Refusing to kill blindly. Disambiguate with: tylluan-cli stop --port <port> (matches the kernel's --port), or tylluan-cli stop --data-dir <dir> (matches that instance's TYLLUAN_DATA_DIR)."
            ));
        }
        StopAction::Target(pid) => {
            // Graceful shutdown (HTTP) is only attempted when we can be sure the
            // target listens on the port we hit: an explicit --port, or the
            // single-candidate case where any kernel answering on the default
            // port IS that candidate.
            let graceful_port = if port.is_some() || candidates.len() == 1 {
                Some(resolved_port)
            } else {
                None
            };
            // La carpeta solo cuenta si se indico (flag, instancia o entorno);
            // sin ella el kernel escribe el token en su directorio de trabajo.
            let carpeta_explicita = data_dir.is_some()
                || std::env::var("TYLLUAN_DATA_DIR").is_ok_and(|v| !v.trim().is_empty());
            let token = token_de_parada(
                token,
                std::env::var("TYLLUAN_TOKEN").ok(),
                carpeta_explicita.then_some(data_dir_resolved.as_path()),
                pid_from_file == Some(pid),
            );
            stop_instance(pid, graceful_port, token, &pid_file, pid_from_file, &mut sys).await?;
        }
    }
    Ok(())
}

/// Token del apagado ordenado. `--token` manda siempre. El de la instalación
/// (entorno o fichero de ESA carpeta de datos) solo se envía si el proceso a
/// parar es el del PID file: así no acaba en quien ocupe el puerto. Sin él,
/// con `dev_mode=false` el kernel rechazaba la parada y se mataba el proceso.
fn token_de_parada(
    flag: Option<String>,
    env: Option<String>,
    carpeta: Option<&std::path::Path>,
    pid_del_pid_file: bool,
) -> Option<String> {
    if !pid_del_pid_file {
        return flag;
    }
    let ruta = match carpeta {
        Some(dir) => token_file_path_from(dir.to_str()),
        None => token_file_path(),
    };
    let fichero = std::fs::read_to_string(ruta).ok();
    pick_token(flag, env, fichero)
}

async fn stop_instance(
    pid: u32,
    graceful_port: Option<u16>,
    token: Option<String>,
    pid_file: &std::path::Path,
    pid_from_file: Option<u32>,
    sys: &mut System,
) -> Result<()> {
    println!("🛑 Stopping TylluanNexus kernel (PID {pid})...");

    // 1. Graceful shutdown via the kernel's localhost-only admin endpoint so
    //    guilds and auxiliary services shut down cleanly (same endpoint the
    //    kernel's own hot-swap path uses).
    if let Some(p) = graceful_port {
        let url = format!("http://127.0.0.1:{p}/api/v1/admin/shutdown");
        // Loopback con credencial: ni proxy del sistema ni redirecciones.
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut req = client.post(&url).header("host", "127.0.0.1");
        if let Some(t) = token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                println!("   ✅ graceful shutdown accepted on port {p} — waiting for exit...");
                // The kernel's graceful path announces to coloquio, tears down
                // tunnels/guilds/services — measured live it can take >15s, so
                // wait up to 30s before falling back to a hard kill.
                for _ in 0..30 {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    sys.refresh_processes(
                        sysinfo::ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
                        true,
                    );
                    if sys.process(sysinfo::Pid::from_u32(pid)).is_none() {
                        println!("✅ Kernel exited cleanly.");
                        let _ = std::fs::remove_file(pid_file);
                        return Ok(());
                    }
                }
                println!("   ⚠️ still running after graceful shutdown — falling back to hard kill.");
            }
            Ok(resp)
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                    || resp.status() == reqwest::StatusCode::FORBIDDEN =>
            {
                println!(
                    "   ⚠️ graceful shutdown refused ({}) — this instance requires a bearer token; pass --token.",
                    resp.status()
                );
            }
            _ => {
                // T-DSH-162: si nada contesta en el puerto, solo se hace hard kill
                // del PID si procede del PID file de ESTA instancia; nunca de un
                // PID ajeno (el incidente de produccion).
                if pid_from_file != Some(pid) {
                    println!(
                        "   (nada contesta en el puerto {p} y el PID {pid} no sale del PID file de esta instancia: no hago hard kill)"
                    );
                    return Ok(());
                }
                println!("   (no kernel answered on port {p} - stopping PID directly)");
            }
        }
    }

    // 2. Hard kill of the VERIFIED PID only — never a name sweep.
    if let Some(process) = sys.process(sysinfo::Pid::from_u32(pid)) {
        process.kill();
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            sys.refresh_processes(
                sysinfo::ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
                true,
            );
            if sys.process(sysinfo::Pid::from_u32(pid)).is_none() {
                break;
            }
        }
    }
    let _ = std::fs::remove_file(pid_file);
    println!("✅ Kernel stopped (PID {pid}).");
    Ok(())
}

fn resolve_url(url: Option<String>, host: Option<String>) -> Result<String> {
    if let Some(u) = url {
        // Normalise: strip /sse or /messages or trailing slash to get base
        let base = u
            .trim_end_matches('/')
            .trim_end_matches("/sse")
            .trim_end_matches("/messages")
            .trim_end_matches("/api/v1/federation/identity");
        return Ok(base.to_string());
    }
    if let Some(h) = host {
        let base = if h.contains("://") { h } else { format!("http://{h}") };
        return Ok(base.trim_end_matches('/').to_string());
    }
    Err(anyhow::anyhow!("Provide a URL or --host"))
}

/// Directorio de instalación por defecto: `<HOME|USERPROFILE>/.tylluan`.
///
/// D-169: ahí viven los binarios (`bin/`), la configuración (`tylluan.toml`) y,
/// desde este cambio, la raíz de modelos (`models/`).
fn default_install_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".tylluan"))
}

/// `TYLLUAN_MODELS_DIR` que esta CLI debe exportar al kernel.
///
/// D-169 (decisión del TL, 2026-11-10): si el operador **no** fijó la variable,
/// se exporta `<install_dir>/models`, para que la raíz de modelos deje de
/// depender del cwd con el que se lanzó `tylluan-cli start` (la del kernel caía
/// a `<cwd>/models`, y cada arranque desde otra carpeta usaba otra carpeta).
/// Si el operador la fijó, manda su valor y aquí no se devuelve nada: misma
/// precedencia que `config::models_dir_absolute()`.
fn models_dir_override(current: Option<&std::ffi::OsStr>, install_dir: &Path) -> Option<PathBuf> {
    let already_set = current.map(|value| !value.is_empty()).unwrap_or(false);
    if already_set {
        return None;
    }
    Some(install_dir.join("models"))
}

/// D5017: el config de la instalación no debe perderse por lanzar la CLI desde otro
/// directorio. `install` escribe `tylluan.toml` en `--dir` (main.rs:922-937) y
/// `find_kernel_exe()` encuentra el binario ahí, pero el kernel solo descubre config en
/// el **cwd** o en `dirs::config_dir()/tylluan-nexus` (kernel `config.rs:3284`). Medido
/// 2026-11-25: `tylluan-cli --instance <x> start` desde un cwd ajeno arrancó el kernel con
/// `📄 No tylluan.toml found, using defaults.` — el config de la instalación (puerto,
/// `transport`, `embedding_model`) quedó ignorado. Mismo criterio que D-169 hizo para los
/// modelos: el cwd sigue mandando; solo cuando ahí no hay config se le pasa al kernel el
/// de la instalación por `--config`, que el kernel registra antes de `load_cached()`
/// (kernel `main.rs:539-544`), así que el arranque y la caché ven el mismo fichero.
///
/// **Solo el config hermano del binario que se va a lanzar.** La primera versión ofrecía
/// también `<install_dir>/tylluan.toml`; medido 2026-11-25 con el CLI del target de cargo,
/// esa rama elegía `~/.tylluan/tylluan.toml` — el config de OTRA instancia (la del
/// operador) — y el kernel de prueba arrancaba con él:
/// `📄 Loading config from: C:\Users\<user>\.tylluan\tylluan.toml`. Un config viaja con el
/// binario que lo acompañó al instalar, no con el registro de instancias.
fn kernel_config_override(exe: &Path, cwd: &Path) -> Option<PathBuf> {
    if cwd.join("tylluan.toml").is_file() {
        return None;
    }
    let side = exe.parent()?;
    if side.as_os_str().is_empty() {
        return None;
    }
    let candidate = side.join("tylluan.toml");
    candidate.is_file().then_some(candidate)
}

// D5017: el cwd del operador entro como parametro para poder afirmar las dos ramas del
// descubrimiento de config en un test con tempdirs propias (turno 5287 del TL, punto b).
// Son 8 argumentos; el repo ya usa este allow cuando la firma refleja un conjunto de flags
// (vease `crates/tylluan-kernel/src/main.rs:2528`).
#[allow(clippy::too_many_arguments)]
/// Construye el comando del kernel con lo que la CLI decide por él.
///
/// Separado del arranque para poder afirmarlo en un test: el kernel recibe
/// `--headless`/`--port` y, desde D-169, `TYLLUAN_MODELS_DIR`. El **cwd no se
/// toca** (decisión del TL: sólo la variable).
fn kernel_command(
    exe: &Path,
    headless: bool,
    port: Option<u16>,
    install_dir: Option<&Path>,
    models_env: Option<&std::ffi::OsStr>,
    data_dir: Option<&Path>,
    instance: &str,
    // D5017: el cwd entra como parametro para poder afirmar las dos ramas en un test con
    // tempdirs propias. Antes `kernel_command` leia `std::env::current_dir()` y el test
    // correspondiente tenia que saltarse (con un `return` silencioso) cuando el cwd del
    // proceso tenia config: pasaba en verde sin probar nada (turno 5287 del TL, punto b).
    operator_cwd: &Path,
) -> Command {
    let mut cmd = Command::new(exe);
    if headless {
        cmd.arg("--headless");
    }
    if let Some(p) = port {
        cmd.args(["--port", &p.to_string()]);
    }
    if let Some(dir) = install_dir
        && let Some(models_dir) = models_dir_override(models_env, dir)
    {
        cmd.env("TYLLUAN_MODELS_DIR", models_dir);
    }
    // T4391: instancia con nombre — su DATA_DIR viaja al kernel. Sin esto, dos
    // instancias en la misma máquina compartirían base de datos.
    // T4391: instancia con nombre — su DATA_DIR viaja al kernel. Sin esto, dos
    // instancias en la misma máquina compartirían base de datos.
    if let Some(dir) = data_dir {
        cmd.env("TYLLUAN_DATA_DIR", dir);
    }
    // D5017: sin `tylluan.toml` en el cwd del operador, el kernel se quedaba en defaults y
    // el config que escribió `install` (junto al exe) no se leía nunca. Se le pasa por
    // `--config`; si el cwd sí tiene config, no se añade nada y manda el cwd como siempre.
    if let Some(cfg) = kernel_config_override(exe, operator_cwd) {
        cmd.args(["--config", &cfg.display().to_string()]);
    }
    // C-17 (TL): el kernel escribe su instancia en el PID file, y para saberlo hay
    // que decírselo al arrancar. Sin esto el PID file siempre diría `default`.
    cmd.env("TYLLUAN_INSTANCE", instance);
    cmd
}

fn find_kernel_exe() -> Result<PathBuf> {
    let names = ["tylluan-nexus.exe", "tylluan-nexus"];

    // 1. Same directory as the CLI (install.sh/install.ps1 place both here)
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(dir) = current_exe.parent()
    {
        for name in &names {
            let full = dir.join(name);
            if full.exists() {
                return Ok(full);
            }
        }
    }

    // 2. ~/.tylluan/bin/ (install script install path)
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let install_dir = PathBuf::from(home).join(".tylluan").join("bin");
        for name in &names {
            let full = install_dir.join(name);
            if full.exists() {
                return Ok(full);
            }
        }
    }

    // 3. Search PATH
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in &names {
                if dir.join(name).exists() {
                    return Ok(PathBuf::from(name));
                }
            }
        }
    }

    // 4. Dev/build paths
    for path in &[PathBuf::from("."), PathBuf::from("target/release"), PathBuf::from("target/debug")] {
        for name in &names {
            let full = path.join(name);
            if full.exists() {
                return Ok(full);
            }
        }
    }

    Err(anyhow::anyhow!(
        "Could not find tylluan-nexus binary.\n\
         After installation: Make sure ~/.tylluan/bin/ is in your PATH and open a NEW terminal.\n\
         Build from source: cargo build --release -p tylluan-kernel --features encryption"
    ))
}

fn models_dir_approx_size(dir: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                total += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            } else if path.is_dir() {
                total += models_dir_approx_size(&path);
            }
        }
    }
    total
}

#[cfg(not(windows))]
fn parse_scope(scope: &str) -> Result<service_install::Scope> {
    match scope.trim().to_ascii_lowercase().as_str() {
        "user" => Ok(service_install::Scope::User),
        "system" => Ok(service_install::Scope::System),
        other => anyhow::bail!("--scope debe ser user o system (recibido: {other})"),
    }
}

#[cfg(not(windows))]
fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .ok_or_else(|| anyhow::anyhow!("no se encontro tu carpeta personal (HOME)"))
}

/// Bloque 6: servicio idempotente. Linux systemd; Windows windows-service.
fn handle_service(action: ServiceAction) -> Result<()> {
    match action {
        ServiceAction::Run => {
            #[cfg(windows)]
            {
                windows_service_impl::run()
            }
            #[cfg(not(windows))]
            {
                anyhow::bail!(
                    "`service run` es el punto de entrada de Windows; en Linux el servicio                      lo lanza systemd y a mano se arranca con `tylluan start`."
                )
            }
        }
        ServiceAction::Install { scope, dry_run, no_hardening, no_start, extra_args } => {
            let exe = std::env::current_exe()?;
            #[cfg(windows)]
            {
                let _ = (scope, no_hardening);
                if dry_run {
                    println!("(dry-run) Se crearia el servicio Windows 'tylluan' -> {} service run {}",
                        exe.display(), extra_args.join(" "));
                    println!("Requiere consola de administrador. Sin --dry-run se instala de verdad.");
                    return Ok(());
                }
                println!("{}", windows_service_impl::install(exe, &extra_args, !no_start)?);
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let scope = parse_scope(&scope)?;
                let home = home_dir()?;
                let workdir = home.join(".tylluan");
                std::fs::create_dir_all(&workdir).ok();
                let cfg = service_install::ServiceConfig {
                    name: "tylluan".into(),
                    exe,
                    workdir,
                    scope,
                    hardening: !no_hardening,
                    extra_args,
                };
                match service_install::install_unit(&cfg, &home, dry_run)? {
                    service_install::InstallOutcome::DryRun(path, content) => {
                        println!("(dry-run) Se escribiria {}:\n{content}", path.display());
                        println!("Sin --dry-run: se escribe y se activa con systemctl. Tu decides.");
                    }
                    service_install::InstallOutcome::Unchanged(path) => {
                        println!("✅ Servicio ya instalado e identico ({}); no se toco nada.", path.display());
                    }
                    outcome => {
                        let path = match outcome {
                            service_install::InstallOutcome::Created(p)
                            | service_install::InstallOutcome::Updated(p) => p,
                            _ => unreachable!(),
                        };
                        println!("✅ Unidad escrita en {}", path.display());
                        if no_start {
                            println!("   No arrancado (--no-start). Activalo con: systemctl {} enable --now tylluan.service",
                                if scope == service_install::Scope::User { "--user" } else { "" });
                        } else {
                            service_install::run_systemctl(scope, "tylluan", "install")?;
                            println!("✅ Servicio activado. Logs: journalctl {} -u tylluan.service -f",
                                if scope == service_install::Scope::User { "--user" } else { "" });
                            if scope == service_install::Scope::User {
                                println!("   Para que arranque sin sesion grafica: loginctl enable-linger $USER");
                            }
                        }
                    }
                }
                Ok(())
            }
        }
        ServiceAction::Uninstall { scope } => {
            #[cfg(windows)]
            {
                let _ = scope;
                println!("{}", windows_service_impl::uninstall()?);
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let scope = parse_scope(&scope)?;
                let home = home_dir()?;
                let cfg = service_install::ServiceConfig {
                    name: "tylluan".into(),
                    exe: std::env::current_exe()?,
                    workdir: home.join(".tylluan"),
                    scope,
                    hardening: true,
                    extra_args: vec![],
                };
                let _ = service_install::run_systemctl(scope, "tylluan", "uninstall");
                if service_install::uninstall_unit(&cfg, &home)? {
                    println!("✅ Servicio retirado. Tus datos en ~/.tylluan no se tocaron.");
                } else {
                    println!("El servicio no estaba instalado; nada que retirar.");
                }
                Ok(())
            }
        }
        ServiceAction::Status { scope } => {
            #[cfg(windows)]
            {
                let _ = scope;
                println!("{}", windows_service_impl::status()?);
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let scope = parse_scope(&scope)?;
                let home = home_dir()?;
                let path = service_install::unit_dir(scope, &home).join("tylluan.service");
                if path.exists() {
                    println!("Unidad instalada en {}", path.display());
                    let _ = service_install::run_systemctl(scope, "tylluan", "status");
                } else {
                    println!("Servicio no instalado. Instalarlo (tu decision): tylluan service install");
                    println!("O sigue arrancando a mano con `tylluan start`: nada se bloquea sin servicio.");
                }
                Ok(())
            }
        }
    }
}

/// Bloque 9b: recuperacion familiar verificable, opt-in.
fn handle_recovery(action: RecoveryAction) -> Result<()> {
    match action {
        RecoveryAction::Split { file, out, threshold, shares, force } => {
            let payload = std::fs::read(&file)
                .with_context(|| format!("no se pudo leer {}", file.display()))?;
            let paths = recovery::split_recovery(&payload, &out, threshold, shares, force)?;
            println!("✅ Reparto {threshold}-de-{shares} creado en {}", out.display());
            println!("   payload.age: el fichero cifrado (guardalo con la copia de seguridad).");
            for path in &paths {
                println!("   {} -> una persona de confianza distinta", path.display());
            }
            println!("   Con {threshold} partes se recupera; con menos, no. Ensayalo ahora con:");
            println!("   tylluan recovery combine --share {} --share {} --payload {} --out /tmp/ensayo",
                paths[0].display(), paths[1].display(), out.join("payload.age").display());
            Ok(())
        }
        RecoveryAction::Combine { share, payload, out } => {
            let recovered = recovery::combine_recovery(&share, &payload)?;
            if out.exists() {
                anyhow::bail!(
                    "{} ya existe; no lo sobrescribo. Elige otro --out o muevelo tu primero.",
                    out.display());
            }
            std::fs::write(&out, recovered)
                .with_context(|| format!("no se pudo escribir {}", out.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600));
            }
            println!("✅ Fichero recuperado en {} (solo tu puedes leerlo).", out.display());
            Ok(())
        }
    }
}

/// Parse a release version, accepting the optional `v` prefix.
fn parse_release_version(raw: &str) -> Result<semver::Version> {
    let trimmed = raw.trim().trim_start_matches('v');
    semver::Version::parse(trimmed)
        .with_context(|| format!("Invalid release version '{raw}' (expected semver)"))
}

/// Compare the installed and published versions without ever treating a
/// downgrade as an update. Returns `Greater` when `latest` is newer.
fn compare_versions(current: &str, latest: &str) -> Result<std::cmp::Ordering> {
    Ok(parse_release_version(latest)?.cmp(&parse_release_version(current)?))
}

/// Extract the SHA-256 for `asset` from a release-level checksums.txt.
fn checksum_for_asset(text: &str, asset: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let name = name.trim_start_matches('*');
        let name = name.strip_prefix("./").unwrap_or(name);
        if name == asset {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<()> {
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        anyhow::bail!(
            "SHA-256 mismatch for release archive: expected {expected}, got {actual}"
        );
    }
    Ok(())
}

/// The two binaries every release archive must contain. The suffix is empty on
/// Unix and `.exe` on Windows, matching the release workflow.
fn update_binary_names() -> [String; 2] {
    let suffix = std::env::consts::EXE_SUFFIX;
    [
        format!("tylluan-nexus{suffix}"),
        format!("tylluan-cli{suffix}"),
    ]
}

/// Extract exactly the two expected binaries, each into its own path. Entry
/// paths from the archive are never used as destinations, so a malicious `../`
/// member cannot escape the staging directory.
const MAX_UPDATE_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

fn extract_update_binaries(bytes: &[u8], stage: &Path) -> Result<Vec<(String, PathBuf)>> {
    use std::collections::HashMap;

    let names = update_binary_names();
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    let mut extracted_bytes: u64 = 0;
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);

    for entry in archive.entries().context("Could not read release archive")? {
        let mut entry = entry.context("Could not read archive entry")?;
        let path = entry.path().context("Could not read archive entry path")?;
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if !names.contains(&name) {
            continue;
        }
        if found.contains_key(&name) {
            anyhow::bail!("Release archive contains duplicate {name}");
        }
        // D-70: only regular files are installable. This rejects symlinks,
        // directories, hardlinks and device entries with a familiar name.
        if !entry.header().entry_type().is_file() {
            anyhow::bail!(
                "Release archive entry {name} is not a regular file (type {:?})",
                entry.header().entry_type()
            );
        }
        let size = entry
            .header()
            .size()
            .with_context(|| format!("Could not read declared size of {name}"))?;
        extracted_bytes = extracted_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("Release archive size overflow"))?;
        if extracted_bytes > MAX_UPDATE_UNCOMPRESSED_BYTES {
            anyhow::bail!(
                "Release archive expands beyond the {} MiB update limit",
                MAX_UPDATE_UNCOMPRESSED_BYTES / 1024 / 1024
            );
        }
        let destination = stage.join(&name);
        entry
            .unpack(&destination)
            .with_context(|| format!("Could not extract {name}"))?;
        found.insert(name, destination);
    }

    let mut binaries = Vec::with_capacity(names.len());
    for name in names {
        let path = found
            .remove(&name)
            .ok_or_else(|| anyhow::anyhow!("Release archive is missing {name}"))?;
        binaries.push((name, path));
    }
    Ok(binaries)
}

/// Install each staged binary under its own name. On Windows, rename the old
/// file aside before moving the new one into place; if that is impossible
/// because the old binary is running, leave the new binary beside it and fail
/// instead of overwriting a live executable.
fn install_staged_binaries(
    staged: &[(String, PathBuf)],
    destination_dir: &Path,
) -> Result<Vec<PathBuf>> {
    let mut installed = Vec::with_capacity(staged.len());
    for (name, staged_path) in staged {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(staged_path, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("Could not make {name} executable"))?;
        }
        let destination = destination_dir.join(name);
        replace_update_binary(staged_path, &destination)?;
        installed.push(destination);
    }
    Ok(installed)
}

#[cfg(not(windows))]
fn replace_update_binary(new_path: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(new_path, destination).with_context(|| {
        format!(
            "Could not replace {} with {}",
            destination.display(),
            new_path.display()
        )
    })?;
    Ok(())
}

#[cfg(windows)]
fn replace_update_binary(new_path: &Path, destination: &Path) -> Result<()> {
    if !destination.exists() {
        std::fs::rename(new_path, destination).with_context(|| {
            format!("Could not install {}", destination.display())
        })?;
        return Ok(());
    }

    let file_name = destination
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let aside = destination.with_file_name(format!("{file_name}.old-{}", std::process::id()));

    match std::fs::rename(destination, &aside) {
        Ok(()) => match std::fs::rename(new_path, destination) {
            Ok(()) => {
                let _ = std::fs::remove_file(&aside);
                Ok(())
            }
            Err(error) => {
                let _ = std::fs::rename(&aside, destination);
                Err(error).with_context(|| {
                    format!("Could not install {}", destination.display())
                })
            }
        },
        Err(error) => {
            let fallback = destination.with_file_name(format!("{file_name}.new"));
            std::fs::rename(new_path, &fallback).with_context(|| {
                format!("Could not save replacement for {}", destination.display())
            })?;
            anyhow::bail!(
                "Could not replace {} because the old binary is in use; \
                 new binary saved at {} (rename-aside failed: {error})",
                destination.display(),
                fallback.display()
            )
        }
    }
}

/// Detect the current platform target triple for update downloads.
/// Must match the release artifact naming in .github/workflows/release.yml.
fn detect_update_target() -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    match (os, arch) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu".into(),
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu".into(),
        ("macos", "x86_64") => "x86_64-apple-darwin".into(),
        ("macos", "aarch64") => "aarch64-apple-darwin".into(),
        ("windows", "x86_64") => "x86_64-pc-windows-msvc".into(),
        ("windows", "aarch64") => "aarch64-pc-windows-msvc".into(),
        _ => format!("{arch}-{os}"),
    }
}

#[cfg(test)]
mod installer_flag_tests {
    use super::*;
    use clap::CommandFactory;
    use std::collections::BTreeSet;

    const INSTALL_SH: &str = include_str!("../../../install.sh");
    const INSTALL_PS1: &str = include_str!("../../../install.ps1");

    fn accepted_flags(subcommand: &str) -> BTreeSet<String> {
        let cmd = Cli::command();
        // D192: los flags globales de la raíz (`--instance`) los acepta clap en
        // cualquier subcomando, así que el modelo tiene que incluirlos. Antes
        // solo miraba los argumentos del subcomando y habría rechazado
        // `start --instance lab`, que el CLI acepta de verdad.
        let mut flags: BTreeSet<String> = cmd
            .get_arguments()
            .filter(|a| a.is_global_set())
            .filter_map(|a| a.get_long().map(|l| l.to_string()))
            .collect();
        flags.extend(
            cmd.find_subcommand(subcommand)
                .unwrap_or_else(|| panic!("CLI lost its `{subcommand}` subcommand"))
                .get_arguments()
                .filter_map(|a| a.get_long().map(|l| l.to_string())),
        );
        // D195: clap genera `--help`/`--version` en todos los subcomandos, así que
        // preguntar por la ayuda (`tylluan install --help`) es legítimo aunque no
        // estén declarados como argumentos.
        flags.insert("help".to_string());
        flags.insert("version".to_string());
        flags
    }

    /// D192: `--instance` es global, y el instalador lo usa con `start`. Si
    /// alguien le quita `global = true`, este test lo dice sin rodeos.
    /// D194/T4437: el instalador no lleva el puerto escrito, lo pregunta; y lo
    /// que imprime el CLI es exactamente `instances::DEFAULT_PORT`.
    ///
    /// Doble red: (1) el valor no puede divergir del constante, (2) el número no
    /// puede reaparecer en los scripts (era lo que hacía saltar el aviso de
    /// "contrato de puerto" del gate de no-depredación, falso positivo del modo
    /// instancia: los puertos van a `instances.toml`, que no se commitea).
    /// R3 (Hermes/T4441): el puerto que inyecta el CLI **no** hace que `stop` sea
    /// explícito. Si contara, `stop` no podría caer nunca al camino de candidatos
    /// y un PID file ausente se reportaba como "no hay kernel" (rc=0) sin parar
    /// nada. Mutación: quitar `&& !force` deja `--force` sin efecto.
    #[test]
    fn d195_el_puerto_inyectado_no_hace_explicito_el_stop() {
        // Sin banderas del operador: puede caer a candidatos (comportamiento previo).
        assert!(!stop_is_explicit(None, None, false));
        // `--port` o `--data-dir` explícitos: solo el kernel de esa instancia.
        assert!(stop_is_explicit(Some(47009), None, false));
        assert!(stop_is_explicit(None, Some(std::path::Path::new("/tmp/x")), false));
        // `--force` relaja a propósito.
        assert!(!stop_is_explicit(Some(47009), None, true));
        assert!(!stop_is_explicit(None, Some(std::path::Path::new("/tmp/x")), true));
    }

    /// D195/H1 (Hermes, pedido del TL en D198): candado del arreglo del Install
    /// Smoke. El rojo del run 44050072960 fue `install … --port` con el CLI
    /// publicado, que no lo conoce. Los scripts tienen que **preguntar**
    /// (`install --help`) y pasar el puerto por variable, nunca escrito a mano.
    /// Mutación: volver a `… --dir "${DATA_DIR}" --port "${PORT}"` lo tumba.
    #[test]
    fn d195_el_port_se_pasa_solo_tras_preguntar_al_cli() {
        for (nombre, script, var, pregunta) in [
            ("install.sh", INSTALL_SH, "${INSTALL_PORT_ARG}", "install --help"),
            ("install.ps1", INSTALL_PS1, "@InstallPortArg", "install --help"),
        ] {
            assert!(
                script.contains(pregunta),
                "{nombre}: debe preguntar al CLI si soporta --port ({pregunta})"
            );
            assert!(
                script.contains(var),
                "{nombre}: la invocación debe pasar el puerto por {var}"
            );
            for linea in script.lines().filter(|l| l.contains("install --profile")) {
                assert!(
                    !linea.contains("--port"),
                    "{nombre}: `--port` escrito en la invocación de install: {linea}"
                );
            }
        }
    }

    #[test]
    fn d194_el_puerto_por_defecto_solo_vive_en_instances_rs() {
        let pide = |args: &[&str]| {
            wants_default_port(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert!(pide(&["tylluan", "--print-default-port"]));
        assert!(!pide(&["tylluan", "status"]));
        assert!(!pide(&["tylluan", "--instance", "lab", "start"]));

        // El número solo puede vivir en el fallback documentado para CLIs
        // publicados anteriores a D194 (T4441), y el script tiene que preguntar
        // PRIMERO al CLI.
        for (nombre, script) in [("install.sh", INSTALL_SH), ("install.ps1", INSTALL_PS1)] {
            assert!(
                script.contains("--print-default-port"),
                "{nombre} debe preguntar el puerto al CLI"
            );
            assert!(
                script.contains("FALLBACK"),
                "{nombre}: el valor histórico tiene que estar marcado como fallback"
            );
            let con_numero: Vec<&str> = script
                .lines()
                .filter(|linea| linea.contains("47004"))
                .collect();
            assert_eq!(
                con_numero.len(),
                1,
                "{nombre}: el 47004 solo puede estar en la línea del fallback, hay {con_numero:?}"
            );
            let linea = con_numero[0];
            assert!(
                linea.contains("DEFAULT_INSTANCE_PORT=47004")
                    || linea.contains("$DefaultInstancePort = 47004"),
                "{nombre}: el 47004 está fuera del fallback: {linea}"
            );
        }
    }

    #[test]
    fn d192_instance_es_un_flag_global_aceptado_en_start() {
        assert!(
            accepted_flags("start").contains("instance"),
            "--instance debe ser aceptado por `tylluan start`: {:?}",
            accepted_flags("start")
        );
        assert!(accepted_flags("install").contains("port"));
    }

    #[test]
    fn test_cli_command_debug_assert() {
        // Validates all Clap derive definitions, ensuring no flag collisions
        // (such as `-h` for both `--help` and `--host` in `connect`).
        Cli::command().debug_assert();
    }

    /// Every `<cli-binary> <subcommand> [--flag ...]` invocation found in an
    /// installer script, as (1-based line number, flags used). Covers both
    /// shapes present in the repo:
    ///   `"${BIN_DIR}/tylluan" start --profile portable &`   (install.sh)
    ///   `-ArgumentList "start --profile portable"`          (install.ps1)
    fn invocations_with_flags(script: &str, subcommand: &str) -> Vec<(usize, Vec<String>)> {
        let mut found = Vec::new();
        for (idx, line) in script.lines().enumerate() {
            if !line.contains("tylluan") {
                continue;
            }
            let mut search_from = 0;
            while let Some(rel) = line[search_from..].find(subcommand) {
                let start = search_from + rel;
                let end = start + subcommand.len();
                let before_ok = matches!(
                    line[..start].chars().next_back(),
                    None | Some(' ') | Some('\t') | Some('"') | Some('\'') | Some('(')
                );
                let after_ok = matches!(
                    line[end..].chars().next(),
                    None | Some(' ')
                        | Some('\t')
                        | Some('"')
                        | Some('\'')
                        | Some(')')
                        | Some('&')
                        | Some(';')
                        | Some('|')
                );
                if before_ok && after_ok {
                    let rest = &line[end..];
                    let stop = rest
                        .find(['&', ';', '|', '`'])
                        .unwrap_or(rest.len());
                    let flags: Vec<String> = rest[..stop]
                        .split_whitespace()
                        .filter_map(|tok| tok.strip_prefix("--"))
                        .map(|flag| {
                            // Strip trailing shell/paren/quote noise so a
                            // token like `--flag)` still compares as `--flag`.
                            flag.trim_end_matches(|c: char| {
                                !(c.is_ascii_alphanumeric() || c == '-' || c == '_')
                            })
                                .split('=')
                                .next()
                                .unwrap_or("")
                                .to_string()
                        })
                        .filter(|f| !f.is_empty())
                        .collect();
                    found.push((idx + 1, flags));
                    break;
                }
                search_from = end;
            }
        }
        found
    }

    /// CLI-AUDIT-RESUME-SIN-TOKEN (hallazgo abierto, reproducido el 2026-11-19): con
    /// `dev_mode = false` los dos verbos respondían 401 porque su GET no llevaba bearer.
    ///
    /// Es un pin de fuente, no un test de comportamiento: lo que fija es que las dos ramas pasan por
    /// `resolve_cli_token` + `with_optional_bearer`. Un 401/200 real necesitaría un kernel con
    /// `dev_mode = false`, que es el ensayo de D213d, no un unit test.
    #[test]
    fn cli_audit_y_resume_adjuntan_el_bearer() {
        const SRC: &str = include_str!("main.rs");
        for rama in ["Commands::Audit { .. } => {", "Commands::Resume { agent_id } => {"] {
            let i = SRC.find(rama).expect("la rama sigue existiendo");
            let fin = (i + 1400).min(SRC.len());
            let region = &SRC[i..fin];
            assert!(
                region.contains("resolve_cli_token"),
                "{rama} no resuelve el token: con dev_mode=false responderá 401"
            );
            assert!(
                region.contains("with_optional_bearer"),
                "{rama} no adjunta el bearer a la petición"
            );
        }
    }

    /// CLI-SIN-VERSION (hallazgo abierto, reproducido el 2026-11-19): `tylluan --version` respondía
    /// `error: unexpected argument '--version' found` con rc=2. La version tiene que ser la del
    /// Cargo.toml del crate, no una copia a mano.
    #[test]
    fn cli_sin_version_el_flag_existe_y_dice_la_version_del_crate() {
        use clap::CommandFactory;

        let cmd = Cli::command();
        assert_eq!(
            cmd.get_version(),
            Some(env!("CARGO_PKG_VERSION")),
            "la version del CLI tiene que venir de CARGO_PKG_VERSION"
        );

        // `--version` y `-V` salen por DisplayVersion (rc=0 en el binario real), no por error.
        for flag in ["--version", "-V"] {
            // `Command::try_get_matches_from` en vez de `Cli::try_parse_from`: así no hace falta
            // que `Cli` sea `Debug` sólo por el `unwrap_err`.
            let err = cmd.clone().try_get_matches_from(["tylluan", flag]).unwrap_err();
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::DisplayVersion,
                "{flag} tiene que imprimir la version, no fallar: {err}"
            );
            assert!(
                err.to_string().contains(env!("CARGO_PKG_VERSION")),
                "{flag} no menciona la version del crate: {err}"
            );
        }
    }

    #[test]
    fn installer_scripts_only_use_flags_the_cli_actually_accepts() {
        for (name, script) in [("install.sh", INSTALL_SH), ("install.ps1", INSTALL_PS1)] {
            for subcommand in ["start", "install"] {
                let accepted = accepted_flags(subcommand);
                let invocations = invocations_with_flags(script, subcommand);
                assert!(
                    !invocations.is_empty(),
                    "{name}: no `{subcommand}` invocation found — installer changed shape; \
                     update this test to match"
                );
                for (line_no, flags) in invocations {
                    for flag in flags {
                        assert!(
                            accepted.contains(&flag),
                            "{name}:{line_no}: `{subcommand} --{flag}` — clap rejects --{flag} \
                             on `tylluan {subcommand}` (accepted flags: {accepted:?})"
                        );
                    }
                }
            }
        }
    }

    /// D212e (Hermes T4673): `install.sh` no puede volver a un temporal de nombre **predecible**
    /// (`/tmp/.algo.$$`): en un directorio compartido eso es symlink/race. `mktemp` da nombre único.
    #[test]
    fn d212e_install_sh_usa_mktemp_y_no_un_temporal_predecible() {
        assert!(
            !INSTALL_SH.contains("$$"),
            "install.sh: nombre de temporal predecible (`$$`); usa `mktemp`"
        );
        assert!(
            INSTALL_SH.contains("mktemp"),
            "install.sh: los temporales se crean con `mktemp`"
        );
    }

    #[test]
    fn test_generated_config_never_enables_stdio_transport() {
        // A kernel spawned by the installer has no usable stdin: stdio in the
        // transport list makes it exit on EOF and take HTTP down with it.
        for profile in [
            InstallProfile::Portable,
            InstallProfile::Clinic,
            InstallProfile::Server,
        ] {
            let cfg = generate_config(profile, instances::DEFAULT_PORT);
            let line = cfg
                .lines()
                .find(|l| l.trim_start().starts_with("transport"))
                .expect("generated config must declare a transport");
            assert!(
                !line.contains("stdio"),
                "generated config must not enable stdio, got: {line}"
            );
            assert!(line.contains("http"), "generated config must serve http, got: {line}");
        }
    }

    #[test]
    fn d5015_el_ejemplo_de_config_tampoco_enciende_stdio() {
        // El otro test cubre el config GENERADO; este cubre el que se copia a mano:
        // CONTRIBUTING.md manda `cp tylluan.example.toml tylluan.toml`. Medido 2026-11-25 con el
        // ejemplo verbatim (solo cambiado el puerto) y stdin cerrado: el kernel escucha y se
        // autocierra rc=0 ~1,3 s despues; con `["http","sse"]` sigue vivo 45 s. Mutación: volver
        // a poner "stdio" en el ejemplo hace caer este test.
        // Lectura en tiempo de ejecucion y no `include_str!`: el gate check_build_inputs exige que un
        // include fuera del crate lo copie el Dockerfile, y la imagen no compila tests.
        let ejemplo = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tylluan.example.toml"))
            .expect("leer tylluan.example.toml de la raiz del repo");
        let linea = ejemplo
            .lines()
            .find(|l| l.trim_start().starts_with("transport"))
            .expect("tylluan.example.toml debe declarar transport");
        assert!(
            !linea.contains("stdio"),
            "el ejemplo no puede encender stdio (EOF = autocierre), got: {linea}"
        );
        assert!(linea.contains("http"), "el ejemplo debe servir http, got: {linea}");
    }

    /// D192: el config de una instancia declara SU puerto. Mutación: volver a
    /// un 47004 literal en la plantilla hace caer este test (y, en produccion,
    /// el kernel de la instancia arrancaria en el puerto de `default`).
    #[test]
    fn d192_el_puerto_de_la_instancia_va_al_config() {
        let cfg = generate_config(InstallProfile::Portable, 47005);
        let line = cfg
            .lines()
            .find(|l| l.trim_start().starts_with("port"))
            .expect("el config generado debe declarar el puerto");
        assert!(line.contains("47005"), "el puerto pedido debe ir al config: {line}");
        assert!(!line.contains("47004"), "no debe quedar el puerto de default: {line}");
        // El valor por defecto sigue siendo el historico.
        let default_cfg = generate_config(InstallProfile::Portable, instances::DEFAULT_PORT);
        assert!(default_cfg.contains("47004"));
    }

    #[test]
    fn test_generate_config_profiles() {
        let portable = generate_config(InstallProfile::Portable, instances::DEFAULT_PORT);
        assert!(portable.contains(r#"embedding_model = "none""#));
        assert!(portable.contains("vector_dimensions = 0"));
        // T1102(a): portable must ship with the reranker explicitly off so a
        // machine without (or with a too-old) ONNX Runtime still boots — its
        // whole promise is zero external dependencies.
        assert!(
            portable.contains("[silva]"),
            "portable must emit a [silva] section to carry the reranker override"
        );
        assert!(
            portable.contains("reranker_enabled = false"),
            "portable must disable the reranker (needs ONNX Runtime >= 1.22)"
        );

        let clinic = generate_config(InstallProfile::Clinic, instances::DEFAULT_PORT);
        assert!(clinic.contains(r#"embedding_model = "bge-small""#));
        assert!(clinic.contains("vector_dimensions = 384"));
        // Clinic/Server keep SilvaConfig's default (reranker_enabled = true);
        // the boot-time onnx_runtime_ort_compatible() probe is their safety
        // net — they must NOT inherit portable's override.
        assert!(
            !clinic.contains("reranker_enabled"),
            "clinic must not override the SilvaConfig reranker default"
        );

        let server = generate_config(InstallProfile::Server, instances::DEFAULT_PORT);
        assert!(server.contains(r#"embedding_model = "mxbai-embed-large""#));
        assert!(server.contains("vector_dimensions = 1024"));
        assert!(
            !server.contains("reranker_enabled"),
            "server must not override the SilvaConfig reranker default"
        );
    }
}

/// T-DSH-116: `tylluan inference points|set-point`.
async fn run_inference(action: InferenceAction, port: u16, token: Option<String>) -> Result<()> {
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let token = resolve_cli_token(token);
    match action {
        InferenceAction::Points => {
            let req = with_optional_bearer(
                client.get(format!("{base}/api/v1/inference/points")),
                &token,
            );
            let resp = req.send().await.context("no pude contactar el kernel")?;
            if !resp.status().is_success() {
                anyhow::bail!("kernel respondió {} (¿token?)", resp.status());
            }
            let json: serde_json::Value = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
        InferenceAction::SetPoint {
            point,
            provider,
            endpoint,
            model,
            api_key_env,
            cloud_enabled,
            persist,
        } => {
            let mut body = serde_json::Map::new();
            if let Some(v) = provider { body.insert("provider".into(), v.into()); }
            if let Some(v) = endpoint { body.insert("endpoint".into(), v.into()); }
            if let Some(v) = model { body.insert("model".into(), v.into()); }
            if let Some(v) = api_key_env { body.insert("api_key_env".into(), v.into()); }
            if let Some(v) = cloud_enabled { body.insert("cloud_enabled".into(), v.into()); }
            if persist { body.insert("persist".into(), true.into()); }
            if body.is_empty() {
                anyhow::bail!("set-point sin cambios: pasa --provider/--endpoint/--model/--api-key-env/--cloud-enabled");
            }
            let req = with_optional_bearer(
                client
                    .post(format!("{base}/api/v1/inference/points/{point}"))
                    .json(&serde_json::Value::Object(body)),
                &token,
            );
            let resp = req.send().await.context("no pude contactar el kernel")?;
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                anyhow::bail!("kernel respondió {status}: {text}");
            }
            let json: serde_json::Value = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
    }
    Ok(())
}

/// T-DSH-114: `tylluan sentinel status|mode <off|observe|enforce>`.
async fn run_sentinel(action: SentinelAction, port: u16, token: Option<String>) -> Result<()> {
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let token = resolve_cli_token(token);
    match action {
        SentinelAction::Status => {
            let req = with_optional_bearer(
                client.get(format!("{base}/api/v1/security/sentinel")),
                &token,
            );
            let resp = req
                .send()
                .await
                .context("no pude contactar el kernel (¿está arrancado?)")?;
            if !resp.status().is_success() {
                anyhow::bail!(
                    "kernel respondió {} (¿token? usa --token o TYLLUAN_TOKEN)",
                    resp.status()
                );
            }
            let json: serde_json::Value = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
        SentinelAction::Mode { mode } => {
            if !valid_sentinel_mode(&mode) {
                anyhow::bail!("modo inválido '{mode}': usa off|observe|enforce");
            }
            let body = serde_json::json!({ "mode": mode.trim().to_ascii_lowercase() });
            let req = with_optional_bearer(
                client
                    .post(format!("{base}/api/v1/security/sentinel/mode"))
                    .json(&body),
                &token,
            );
            let resp = req
                .send()
                .await
                .context("no pude contactar el kernel (¿está arrancado?)")?;
            if !resp.status().is_success() {
                anyhow::bail!(
                    "kernel respondió {} (¿token? usa --token o TYLLUAN_TOKEN)",
                    resp.status()
                );
            }
            let json: serde_json::Value = resp.json().await?;
            println!(
                "sentinel mode: {} (antes {})",
                json["mode"], json["previous"]
            );
            println!("{}", serde_json::to_string_pretty(&json["state"])?);
        }
    }
    Ok(())
}

/// T-DSH-115: accion de `tylluan update` — sin orden explicita solo avisa.
fn update_action(check: bool, install: bool) -> &'static str {
    if check {
        "check"
    } else if install {
        "install"
    } else {
        "notice"
    }
}

/// Resolve the bearer token for a CLI HTTP call: explicit `--token` flag wins
/// over `TYLLUAN_TOKEN`, which wins over `.tylluan-token` in the current
/// directory (the same file the kernel reads at startup). `None` means "send
/// no Authorization header", preserving the dev_mode=true behaviour.
fn resolve_cli_token(flag: Option<String>) -> Option<String> {
    let env = std::env::var("TYLLUAN_TOKEN").ok();
    let file = std::fs::read_to_string(token_file_path()).ok();
    pick_token(flag, env, file)
}

/// AISLAMIENTO (TL 27-dic): el token que el kernel escribió. Con carpeta de
/// datos propia (`TYLLUAN_DATA_DIR`) vive dentro de ella; sin ella, el
/// histórico `.tylluan-token` del directorio actual.
fn token_file_path() -> std::path::PathBuf {
    token_file_path_from(std::env::var("TYLLUAN_DATA_DIR").ok().as_deref())
}

/// AISLAMIENTO: `tylluan logs` lee el log de la instancia con carpeta
/// propia si la hay; sin ella, el histórico `logs/kernel.log`.
fn logs_file_path_from(data_dir: Option<&str>) -> std::path::PathBuf {
    match data_dir.filter(|v| !v.trim().is_empty()) {
        Some(dir) => std::path::PathBuf::from(dir).join("logs").join("kernel.log"),
        None => std::path::PathBuf::from("logs").join("kernel.log"),
    }
}

fn token_file_path_from(data_dir: Option<&str>) -> std::path::PathBuf {
    token_file_in(data_dir, std::path::Path::new(".tylluan-token"))
}

/// La misma regla que `config::legacy_if_upgrading` del kernel: solo el `data/`
/// de la propia instalación, sin fichero propio, sigue con el histórico.
fn token_file_in(data_dir: Option<&str>, historico: &std::path::Path) -> std::path::PathBuf {
    let Some(dir) = data_dir.filter(|v| !v.trim().is_empty()).map(std::path::PathBuf::from) else {
        return historico.to_path_buf();
    };
    let propio = dir.join(".tylluan-token");
    let instalacion = match historico.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let es_su_data = matches!(
        (std::fs::canonicalize(&dir), std::fs::canonicalize(instalacion.join("data"))),
        (Ok(a), Ok(b)) if a == b
    );
    if !propio.exists() && historico.is_file() && es_su_data {
        historico.to_path_buf()
    } else {
        propio
    }
}

/// Pure precedence helper (unit-tested): first non-empty value wins after trim.
fn pick_token(flag: Option<String>, env: Option<String>, file: Option<String>) -> Option<String> {
    [flag, env, file]
        .into_iter()
        .flatten()
        .map(|value| value.trim().to_string())
        .find(|value| !value.is_empty())
}

/// Attach `Authorization: Bearer <token>` only when a token was resolved.
fn with_optional_bearer(
    req: reqwest::RequestBuilder,
    token: &Option<String>,
) -> reqwest::RequestBuilder {
    match token {
        Some(t) => req.bearer_auth(t),
        None => req,
    }
}

#[cfg(test)]
mod sandbox_token_tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn actualizar_instancia_cli_usa_el_fichero_historico() {
        let raiz = std::env::temp_dir().join(format!("tylluan_cli_upg_{}", std::process::id()));
        let datos = raiz.join("data");
        std::fs::create_dir_all(&datos).expect("data");
        let historico = raiz.join("estado");
        std::fs::write(&historico, "x").expect("historico");
        let dir = datos.to_str().expect("utf8");
        assert_eq!(token_file_in(Some(dir), &historico), historico);
        let otra = raiz.join("pruebas");
        std::fs::create_dir_all(&otra).expect("pruebas");
        std::fs::write(otra.join("silva.db"), "x").expect("db");
        let ajena = otra.to_str().expect("utf8");
        assert_eq!(token_file_in(Some(ajena), &historico), otra.join(".tylluan-token"));
        let _ = std::fs::remove_dir_all(&raiz);
    }

    #[test]
    fn aislamiento_token_cli_sigue_al_data_dir_propio() {
        assert_eq!(
            token_file_path_from(Some("/tmp/instancia-aislada")),
            std::path::PathBuf::from("/tmp/instancia-aislada/.tylluan-token")
        );
        assert_eq!(token_file_path_from(None), std::path::PathBuf::from(".tylluan-token"));
        assert_eq!(token_file_path_from(Some("")), std::path::PathBuf::from(".tylluan-token"));
        assert_eq!(
            logs_file_path_from(Some("/tmp/instancia-aislada")),
            std::path::PathBuf::from("/tmp/instancia-aislada/logs/kernel.log")
        );
        assert_eq!(logs_file_path_from(None), std::path::PathBuf::from("logs/kernel.log"));
    }

    #[test]
    fn update_without_order_only_notifies() {
        assert_eq!(update_action(false, false), "notice");
        assert_eq!(update_action(true, false), "check");
        assert_eq!(update_action(false, true), "install");
        assert_eq!(update_action(true, true), "check");
    }

    #[test]
    fn sentinel_mode_validation_matches_kernel() {
        for ok in ["off", "observe", "enforce", " ENFORCE "] {
            assert!(valid_sentinel_mode(ok), "{ok}");
        }
        for bad in ["", "on", "basura", "true"] {
            assert!(!valid_sentinel_mode(bad), "{bad}");
        }
    }

    #[test]
    fn pick_token_prefers_flag_then_env_then_file() {
        assert_eq!(
            pick_token(Some("flag".into()), Some("env".into()), Some("file".into())).as_deref(),
            Some("flag")
        );
        assert_eq!(
            pick_token(None, Some("env".into()), Some("file".into())).as_deref(),
            Some("env"),
            "el env debe ganar al fichero"
        );
        assert_eq!(
            pick_token(None, None, Some("file".into())).as_deref(),
            Some("file")
        );
        assert_eq!(pick_token(None, None, None), None, "sin fichero ni env => None");
    }

    #[test]
    fn pick_token_ignores_empty_and_whitespace() {
        assert_eq!(
            pick_token(Some("   ".into()), Some(" env \n".into()), None).as_deref(),
            Some("env")
        );
        assert_eq!(pick_token(Some(String::new()), None, None), None);
        assert_eq!(pick_token(None, Some("\t\n".into()), None), None);
    }

    #[test]
    fn sandbox_subcommand_accepts_token_flag() {
        let cmd = Cli::command();
        let sandbox = cmd
            .find_subcommand("sandbox")
            .expect("el CLI debe conservar el subcomando sandbox");
        let has_token = sandbox
            .get_arguments()
            .any(|arg| arg.get_long() == Some("token"));
        assert!(has_token, "`tylluan sandbox` debe aceptar --token");
    }

    #[test]
    fn la_parada_solo_manda_el_token_de_su_propia_instancia() {
        let dir = std::env::temp_dir().join(format!("tylluan-parada-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".tylluan-token"), "de-la-carpeta\n").unwrap();
        let de_su_carpeta = token_de_parada(None, None, Some(&dir), true);
        let proceso_ajeno = token_de_parada(None, Some("env".into()), Some(&dir), false);
        let con_flag = token_de_parada(Some("flag".into()), None, Some(&dir), false);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(de_su_carpeta.as_deref(), Some("de-la-carpeta"));
        assert_eq!(proceso_ajeno, None);
        assert_eq!(con_flag.as_deref(), Some("flag"));
    }
}

#[cfg(test)]
mod startup_wait_tests {
    use super::*;

    #[tokio::test]
    async fn wait_for_health_honors_cap_when_nothing_listens() {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let ready = wait_for_health(&client, "http://127.0.0.1:9/health", 2).await;
        let elapsed = started.elapsed();
        assert!(!ready, "no listener => never ready");
        assert!(elapsed.as_secs() >= 2, "must wait the full cap (got {elapsed:?})");
        assert!(elapsed.as_secs() <= 5, "must stop at the cap (got {elapsed:?})");
    }

    #[tokio::test]
    async fn wait_for_health_turns_ready_once_the_server_answers() {
        // One-shot std server: answers a single GET with 200, then done.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut sock, _)) = listener.accept() {
                // Drain the request first: closing with unread request bytes
                // pending makes Windows send RST and the response is lost.
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf);
                // D5005: el kernel se reconoce por el CUERPO, asi que el fixture sirve un
                // `/health` de verdad. Antes iba con `content-length: 0`, y ese caso es hoy
                // justo «hay algo en el puerto pero NO es el kernel».
                let body = r#"{"status":"ok","version":"0.17.3","commit":"abcdef12","readiness":"ok","guilds_down":[]}"#;
                let mut resp = Vec::new();
                for part in [
                    b"HTTP/1.1 200 OK".as_slice(),
                    b"content-type: application/json",
                    format!("content-length: {}", body.len()).as_bytes(),
                    b"connection: close",
                    b"",
                ]
                {
                    resp.extend_from_slice(part);
                    resp.extend_from_slice(&[13u8, 10u8]);
                }
                resp.extend_from_slice(body.as_bytes());
                let _ = sock.write_all(&resp);
                let _ = sock.flush();
                // Stay alive briefly so the client can read before FIN.
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let ready = wait_for_health(&client, &format!("http://{addr}/health"), 30).await;
        assert!(ready, "a server answering 200 must flip the wait to ready");
        let elapsed = started.elapsed();
        assert!(elapsed.as_secs() >= 1, "first poll happens after the 1s sleep");
        assert!(elapsed.as_secs() <= 3, "ready must be reported on the first 200, got {elapsed:?}");
    }
    /// **D5005 (H-HER-I-01)**: un 200 de OTRO proceso en el puerto no es el kernel.
    ///
    /// Antes bastaba cualquier respuesta HTTP: `start` anunciaba «Kernel is ready» con el
    /// puerto ocupado por un servicio ajeno. Se exige `version` en el cuerpo (lo que lleva
    /// el `HealthResponse` del kernel).
    ///
    /// Mutacion: quitar la comprobacion del cuerpo (volver a «cualquier respuesta cuenta»)
    /// deja este test en rojo.
    #[tokio::test]
    async fn d5005_un_200_ajeno_no_es_el_kernel() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..4 {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut req_buf = [0u8; 1024];
                    let _ = sock.read(&mut req_buf);
                    let body = r#"{"ok":true,"service":"otra-cosa"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(), body
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    let _ = sock.flush();
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let ready = wait_for_health(&client, &format!("http://{addr}/health"), 2).await;
        assert!(
            !ready,
            "un 200 de otro servicio NO es el kernel: la respuesta no trae `version`"
        );
    }

    /// **D5005 (el otro lado)**: un 401/4xx tampoco es el kernel arrancado; se sigue esperando.
    /// Antes daba `true` y ademas avisaba como si fuera un kernel degradado.
    ///
    /// Mutacion: devolver `true` en la rama de estado no-2xx deja este test en rojo.
    #[tokio::test]
    async fn d5005_un_401_no_es_el_kernel() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..4 {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut req_buf = [0u8; 1024];
                    let _ = sock.read(&mut req_buf);
                    let resp = "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes());
                    let _ = sock.flush();
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let ready = wait_for_health(&client, &format!("http://{addr}/health"), 2).await;
        assert!(!ready, "un 401 de otro servicio no es el kernel arrancado");
    }

    /// **D5000**: el caso que el kernel produce **de verdad** — `200` + `readiness: failed`
    /// (el kernel devuelve 200 para los tres estados de `readiness`). `start` tiene que darlo
    /// por arrancado y decir lo que ve, no esperar 180 s.
    ///
    /// Mutación: exigir `readiness == "ok"` para darlo por arrancado deja este test en rojo
    /// (se quedaría esperando hasta el presupuesto ya agotado).
    #[tokio::test]
    async fn d5000_un_200_con_readiness_failed_cuenta_como_kernel_arrancado() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut sock, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf);
                let body = r#"{"status":"ok","version":"0.0.0","readiness":"failed","guilds_down":["bash"]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
                let _ = sock.flush();
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let ready = wait_for_health(&client, &format!("http://{addr}/health"), 30).await;
        assert!(
            ready,
            "un 200 con readiness `failed` es un kernel ARRANCADO (vivo, sin guilds siempre-arriba)"
        );
        assert!(
            started.elapsed().as_secs() <= 3,
            "tiene que decidirlo en la primera respuesta, no esperar el presupuesto: {:?}",
            started.elapsed()
        );
    }

    /// Compatibilidad: kernels antiguos devolvían **503** cuando `readiness` era `failed`.
    /// Se conserva porque el CLI tiene que entenderse con un kernel ya instalado.
    ///
    /// (Su docstring anterior decía que el kernel devuelve 503 con `readiness: failed`; hoy
    /// no es cierto — ver `d5000_*` — pero el comportamiento se mantiene a propósito.)
    #[tokio::test]
    async fn d212_un_503_cuenta_como_kernel_arrancado() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut sock, _)) = listener.accept() {
                // Drenar la petición antes de responder: si no, Windows manda RST.
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf);
                let mut resp = Vec::new();
                for part in [b"HTTP/1.1 503 Service Unavailable".as_slice(),
                    b"content-length: 0", b"connection: close", b""]
                {
                    resp.extend_from_slice(part);
                    resp.extend_from_slice(&[13u8, 10u8]);
                }
                let _ = sock.write_all(&resp);
                let _ = sock.flush();
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let ready = wait_for_health(&client, &format!("http://{addr}/health"), 30).await;
        assert!(
            ready,
            "un 503 (kernel vivo con readiness `failed`) cuenta como arrancado, no como fallo"
        );
    }

    // ══ U65: `start` no da por bueno un puerto que ya tenía dueño ════════════

    /// **U65 (capa 1)**: puerto ocupado ANTES de lanzar → error y código de
    /// salida distinto de 0. Antes `start` lanzaba el kernel igual; el kernel
    /// moría solo (D-46: exit 1 tras ~10s de reintentos de bind) y la CLI
    /// anunciaba «Kernel is ready» con lo que respondiera el ocupante,
    /// saliendo con 0. El puerto del fixture sale de
    /// `TcpListener::bind("127.0.0.1:0")` — uno libre al azar, nunca el 47004
    /// del kernel real.
    ///
    /// Mutación: hacer que `start_preflight_guard` devuelva siempre `Ok(())`
    /// (quitar la comprobación) deja este test en rojo.
    #[test]
    fn u65_puerto_ocupado_da_error_y_codigo_de_salida_no_cero() {
        let ocupante = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let puerto = ocupante.local_addr().unwrap().port();
        assert_ne!(
            puerto, 47004,
            "el fixture nunca puede pisar el puerto del kernel real"
        );

        let veredicto = start_preflight_guard(puerto);
        let ocupado = veredicto.expect_err("un puerto con dueño no puede pasar el pre-vuelo");
        assert_eq!(ocupado.port, puerto, "el error nombra el puerto ocupado");
        assert_ne!(
            ocupado.exit_code, 0,
            "el código de salida tiene que ser distinto de 0"
        );
    }

    /// **U65c**: Install debe aplicar el pre-vuelo antes de su spawn.
    /// El listener ocupa un puerto efímero; al rechazarlo, la closure de spawn
    /// no debe ejecutarse. La comprobación estructural mantiene el cableado de
    /// Install al helper por delante de `.spawn()`.
    #[test]
    fn u65c_install_no_spawnea_si_el_puerto_esta_ocupado() {
        let ocupante = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let puerto = ocupante.local_addr().unwrap().port();
        assert_ne!(puerto, 47004, "el fixture nunca puede usar el puerto real");

        let mut spawn_invocado = false;
        let resultado = preflight_then_spawn(puerto, || {
            spawn_invocado = true;
        });
        let ocupado =
            resultado.expect_err("un puerto ocupado debe bloquear el arranque de Install");
        assert_eq!(ocupado.port, puerto);
        assert!(
            !spawn_invocado,
            "Install no debe invocar spawn si el puerto está ocupado"
        );

        let source = include_str!("main.rs");
        let install = source
            .find("Commands::Install { profile, dir, force, no_start, port } => {")
            .expect("el brazo Install debe existir");
        let install_source = &source[install..];
        let guard = install_source.find("preflight_then_spawn(");
        let spawn = install_source
            .find(".spawn()")
            .expect("el brazo Install debe lanzar el kernel");
        assert!(
            guard.is_some_and(|guard| guard < spawn),
            "Install debe rechazar el puerto ocupado antes de hacer spawn"
        );
    }

    /// **U65 (el otro lado de la capa 1)**: un puerto sin nadie escuchando
    /// pasa el pre-vuelo. Puerto 9 (discard) por la misma convención que
    /// `wait_for_health_honors_cap_when_nothing_listens` más arriba.
    #[test]
    fn u65_puerto_libre_pasa_el_prevuelo() {
        let veredicto = start_preflight_guard(9);
        assert!(
            veredicto.is_ok(),
            "sin nadie escuchando, el pre-vuelo no puede bloquear el arranque"
        );
    }

    /// **U65 (capa 2)**: el vigilante devuelve el estado del hijo en cuanto
    /// termina. El kernel NO se lanza aquí (regla del encargo: ni un kernel
    /// real): un proceso trivial con exit 7 hace de hijo. Regla del repo: el
    /// `#[cfg(...)]` va dentro del cuerpo del test, nunca encima del `#[test]`.
    #[tokio::test]
    async fn u65_vigilante_devuelve_el_estado_del_hijo_muerto() {
        #[cfg(windows)]
        let mut hijo = std::process::Command::new("cmd")
            .args(["/C", "exit", "7"])
            .stdin(std::process::Stdio::null())
            .spawn()
            .expect("spawn trivial de prueba (cmd /C exit 7)");
        #[cfg(not(windows))]
        let mut hijo = std::process::Command::new("sh")
            .args(["-c", "exit 7"])
            .spawn()
            .expect("spawn trivial de prueba (sh -c exit 7)");

        let status = wait_kernel_exit(&mut hijo).await;
        assert_eq!(
            status.code(),
            Some(7),
            "el vigilante tiene que devolver el estado del proceso terminado"
        );
    }

    /// **U65 (el otro lado de la capa 2)**: mientras el hijo vive, el
    /// vigilante no resuelve (no inventa muertes).
    #[tokio::test]
    async fn u65_vigilante_no_resuelve_mientras_el_hijo_vive() {
        #[cfg(windows)]
        let mut hijo = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "5", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn trivial de prueba (ping ~4s)");
        #[cfg(not(windows))]
        let mut hijo = std::process::Command::new("sh")
            .args(["-c", "sleep 5"])
            .spawn()
            .expect("spawn trivial de prueba (sleep 5)");

        let res = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            wait_kernel_exit(&mut hijo),
        )
        .await;
        assert!(
            res.is_err(),
            "hijo vivo => el vigilante no puede dar salida (timeout de 800ms agotado)"
        );
    }

}

#[cfg(test)]
mod update_tests {
    use super::*;
    use std::io::Write;

    fn gzip_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, name, *bytes)
                .expect("append test tar entry");
        }
        let tar_bytes = builder.into_inner().expect("finish test tar");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).expect("gzip test tar");
        encoder.finish().expect("finish test gzip")
    }

    #[test]
    fn semver_never_downgrades_and_rejects_invalid_versions() {
        assert_eq!(
            compare_versions("0.17.2", "0.17.1").unwrap(),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_versions("0.17.2", "0.17.2").unwrap(),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            compare_versions("0.17.2", "v0.17.3").unwrap(),
            std::cmp::Ordering::Greater
        );
        assert!(compare_versions("not-a-version", "0.17.3").is_err());
    }

    #[test]
    fn checksum_parser_selects_asset_and_detects_mismatch() {
        let archive = b"release-archive-bytes";
        let hash = sha256_hex(archive);
        let text = format!(
            "{}  unrelated.tar.gz\n{} *tylluan-x86_64-unknown-linux-gnu.tar.gz\n",
            "0".repeat(64),
            hash
        );
        let selected = checksum_for_asset(&text, "tylluan-x86_64-unknown-linux-gnu.tar.gz")
            .expect("archive entry must be found");
        assert_eq!(selected, hash);
        assert!(verify_sha256(archive, &selected).is_ok());
        assert!(verify_sha256(b"tampered", &selected).is_err());
        assert!(checksum_for_asset(&text, "missing.tar.gz").is_none());
    }

    #[test]
    fn archive_extraction_keeps_each_binary_under_its_own_name() {
        let names = update_binary_names();
        let entries: Vec<(&str, &[u8])> = vec![
            (names[0].as_str(), b"nexus-payload"),
            (names[1].as_str(), b"cli-payload"),
        ];
        let archive = gzip_tar(&entries);
        let stage = tempfile::tempdir().expect("tempdir");
        let found = extract_update_binaries(&archive, stage.path()).expect("extract both binaries");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, names[0]);
        assert_eq!(found[1].0, names[1]);
        assert_eq!(std::fs::read(&found[0].1).unwrap(), b"nexus-payload");
        assert_eq!(std::fs::read(&found[1].1).unwrap(), b"cli-payload");
    }

    #[test]
    fn archive_extraction_rejects_a_missing_binary() {
        let names = update_binary_names();
        let archive = gzip_tar(&[(names[0].as_str(), b"only-nexus")]);
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(
            error.to_string().contains(&names[1]),
            "error must name the missing binary, got: {error}"
        );
    }
}

#[cfg(test)]
mod d70_tests {
    use super::*;
    use std::io::Write;

    fn archive_with(name: &str, entry_type: tar::EntryType, size: u64, data: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_size(size);
        header.set_mode(0o755);
        if entry_type.is_symlink() {
            header.set_link_name("target").expect("set symlink target");
        }
        header.set_cksum();
        builder
            .append_data(&mut header, name, data)
            .expect("append synthetic tar entry");
        let tar_bytes = builder.into_inner().expect("finish synthetic tar");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).expect("gzip synthetic tar");
        encoder.finish().expect("finish synthetic gzip")
    }

    #[test]
    fn rejects_symlink_named_like_a_release_binary() {
        let names = update_binary_names();
        let archive = archive_with(&names[0], tar::EntryType::Symlink, 0, b"");
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(error.to_string().contains("not a regular file"), "got: {error}");
    }

    #[test]
    fn rejects_directory_named_like_a_release_binary() {
        let names = update_binary_names();
        let archive = archive_with(&names[0], tar::EntryType::Directory, 0, b"");
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(error.to_string().contains("not a regular file"), "got: {error}");
    }

    #[test]
    fn rejects_an_entry_that_exceeds_the_decompression_limit() {
        let names = update_binary_names();
        let archive = archive_with(
            &names[0],
            tar::EntryType::Regular,
            MAX_UPDATE_UNCOMPRESSED_BYTES + 1,
            b"",
        );
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(error.to_string().contains("update limit"), "got: {error}");
    }
}

/// B-8 — ataques que D-70 deja sin test propio: `..` en el nombre, entradas
/// duplicadas, hardlink y la matriz de comparación de versiones (el caso
/// «versión menor» de la COLA).
#[cfg(test)]
mod b8_tests {
    use super::*;
    use std::cmp::Ordering;
    use std::io::Write;

    /// Construye un `.tar.gz` con entradas de nombre arbitrario. A diferencia
    /// de `Builder::append_data` (que valida la ruta), aquí el nombre se
    /// escribe tal cual en la cabecera ustar: es la única forma de fabricar un
    /// miembro con `..` como el de un archivo hostil real.
    fn tar_gz_raw(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar_bytes = Vec::new();
        for (name, typeflag, data) in entries {
            let mut header = [0u8; 512];
            let name_bytes = name.as_bytes();
            assert!(name_bytes.len() <= 100, "name too long for ustar: {name}");
            header[..name_bytes.len()].copy_from_slice(name_bytes);
            // mode 0000755\0, uid/gid 0, size octal, mtime 0.
            header[100..108].copy_from_slice(b"0000755\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size = format!("{:011o}\0", data.len());
            header[124..136].copy_from_slice(size.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = *typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            let sum: u32 = header.iter().map(|b| *b as u32).sum();
            let cksum = format!("{:06o}\0 ", sum);
            header[148..156].copy_from_slice(cksum.as_bytes());
            tar_bytes.extend_from_slice(&header);
            tar_bytes.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar_bytes.extend(std::iter::repeat_n(0u8, pad));
        }
        tar_bytes.extend(std::iter::repeat_n(0u8, 1024));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).expect("gzip archive");
        encoder.finish().expect("finish archive")
    }

    const REGULAR: u8 = b'0';
    const HARDLINK: u8 = b'1';

    #[test]
    fn parent_traversal_in_entry_name_cannot_escape_the_stage() {
        let names = update_binary_names();
        let nested = format!("../../{}", names[0]);
        let archive = tar_gz_raw(&[
            (nested.as_str(), REGULAR, b"nexus-payload"),
            (names[1].as_str(), REGULAR, b"cli-payload"),
        ]);
        let stage = tempfile::tempdir().expect("tempdir");
        let found = extract_update_binaries(&archive, stage.path()).expect("extract both");

        // El destino se elige por `file_name()`, nunca por la ruta del miembro:
        // el fichero queda dentro del stage con el nombre desnudo y su contenido.
        assert_eq!(found[0].1.file_name().and_then(|n| n.to_str()), Some(names[0].as_str()));
        assert_eq!(std::fs::read(&found[0].1).unwrap(), b"nexus-payload");
        assert!(found[0].1.starts_with(stage.path()));

        // Y ningún ancestro del stage recibió un fichero con ese nombre.
        for ancestor in stage.path().ancestors().skip(1).take(3) {
            assert!(
                !ancestor.join(&names[0]).exists(),
                "the binary escaped into {}",
                ancestor.display()
            );
        }
    }

    #[test]
    fn nested_entry_path_cannot_choose_the_destination() {
        let names = update_binary_names();
        let nested = format!("sub/dir/{}", names[0]);
        let archive = tar_gz_raw(&[
            (nested.as_str(), REGULAR, b"nexus-payload"),
            (names[1].as_str(), REGULAR, b"cli-payload"),
        ]);
        let stage = tempfile::tempdir().expect("tempdir");
        let found = extract_update_binaries(&archive, stage.path()).expect("extract both");
        assert_eq!(std::fs::read(&found[0].1).unwrap(), b"nexus-payload");
        assert!(
            !stage.path().join("sub").exists(),
            "the archive path must not be recreated inside the stage"
        );
    }

    #[test]
    fn duplicate_binaries_are_rejected() {
        let names = update_binary_names();
        let archive = tar_gz_raw(&[
            (names[0].as_str(), REGULAR, b"first"),
            (names[0].as_str(), REGULAR, b"second"),
            (names[1].as_str(), REGULAR, b"cli"),
        ]);
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(
            error.to_string().contains("duplicate"),
            "got: {error}"
        );
    }

    #[test]
    fn hardlink_named_like_a_binary_is_rejected() {
        let names = update_binary_names();
        let archive = tar_gz_raw(&[(names[0].as_str(), HARDLINK, b"")]);
        let stage = tempfile::tempdir().expect("tempdir");
        let error = extract_update_binaries(&archive, stage.path()).unwrap_err();
        assert!(
            error.to_string().contains("not a regular file"),
            "got: {error}"
        );
    }

    /// El caso «versión menor» de la COLA: una release publicada más antigua
    /// que la instalada no puede tratarse como actualización.
    #[test]
    fn a_lower_published_version_is_never_an_update() {
        assert_eq!(
            compare_versions("0.17.2", "0.17.1").unwrap(),
            Ordering::Less,
            "latest older than current must sort as Less (no downgrade)"
        );
        assert_eq!(
            compare_versions("0.17.2", "0.17.3").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.17.2", "0.17.2").unwrap(),
            Ordering::Equal
        );
        // Prefijo `v` y comparación numérica, no léxica: 0.17.10 > 0.17.9.
        assert_eq!(
            compare_versions("v0.17.9", "0.17.10").unwrap(),
            Ordering::Greater
        );
        // Pre-release no puede colarse como más nueva que la estable.
        assert_eq!(
            compare_versions("0.17.2", "0.17.2-rc.1").unwrap(),
            Ordering::Less
        );
    }

    /// Un checksums.txt que solo autentica otro asset no sirve para éste.
    #[test]
    fn checksum_for_another_asset_does_not_authorize_this_one() {
        let archive_name = "tylluan-x86_64-unknown-linux-gnu.tar.gz";
        let other = format!("{}  tylluan-aarch64-unknown-linux-gnu.tar.gz\n", "a".repeat(64));
        assert!(checksum_for_asset(&other, archive_name).is_none());
        // Línea con hash malformado: se ignora aunque el nombre coincida.
        let malformed = format!("deadbeef  {archive_name}\n");
        assert!(checksum_for_asset(&malformed, archive_name).is_none());
        // Y un hash válido pero del archivo equivocado falla la verificación.
        let right = "b".repeat(64);
        assert!(verify_sha256(b"payload", &right).is_err());
    }
}

#[cfg(test)]
mod doctor_guilds_root_tests {
    use super::*;

    /// INS-LINUX-DOCTOR-RUTA-GUILDS: una instalación desde release deja las
    /// guilds en `<install>/bin/guilds`. Antes el doctor miraba solo
    /// `./guilds/core` desde el cwd del operador y decía «not found» con las
    /// guilds instaladas. Mutación: quitar los candidatos del ejecutable deja
    /// este test en `None`.
    #[test]
    fn doctor_encuentra_las_guilds_en_el_bin_de_la_instalacion() {
        let dir = tempfile::tempdir().unwrap();
        let install_bin = dir.path().join("install").join("bin");
        let core = install_bin.join("guilds").join("core");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(core.join("memory.py"), b"").unwrap();

        let cwd = dir.path().join("cualquier-cwd");
        std::fs::create_dir_all(&cwd).unwrap();

        let encontrado = resolve_guilds_core(&guilds_root_candidates(
            &cwd,
            Some(&install_bin),
            None,
        ))
        .expect("debe encontrar <install>/bin/guilds/core");

        assert_eq!(encontrado, core);
    }

    /// Y también la ruta de instalación por defecto en `$HOME`.
    #[test]
    fn doctor_encuentra_las_guilds_bajo_home() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join(".tylluan").join("bin").join("guilds").join("core");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(core.join("filesystem.py"), b"").unwrap();

        let cwd = dir.path().join("cualquier-cwd");
        std::fs::create_dir_all(&cwd).unwrap();

        // Sin HOME y sin ejecutable delante: solo el candidato de $HOME puede
        // resolverlo.
        assert_eq!(
            resolve_guilds_core(&guilds_root_candidates(&cwd, None, Some(dir.path()))),
            Some(core)
        );
    }

    /// El checkout manda: si se ejecuta desde el repo, gana `./guilds/core`.
    #[test]
    fn doctor_prefiere_el_checkout_del_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("repo");
        let checkout = cwd.join("guilds").join("core");
        std::fs::create_dir_all(&checkout).unwrap();
        let instalado = dir.path().join("install").join("bin").join("guilds").join("core");
        std::fs::create_dir_all(&instalado).unwrap();

        let encontrado = resolve_guilds_core(&guilds_root_candidates(
            &cwd,
            Some(&dir.path().join("install").join("bin")),
            Some(dir.path()),
        ))
        .unwrap();

        assert_eq!(encontrado, checkout);
    }

    /// Sin guilds en ningún sitio el doctor no inventa una ruta.
    #[test]
    fn doctor_sin_guilds_no_devuelve_ruta() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("vacio");
        std::fs::create_dir_all(&cwd).unwrap();

        assert_eq!(
            resolve_guilds_core(&guilds_root_candidates(&cwd, None, Some(dir.path()))),
            None
        );
    }
}

/// D-169: la raíz de modelos que recibe el kernel al lanzarlo `tylluan-cli start`.
///
/// El criterio del TL se afirma sobre el `Command` real (no sobre una copia de
/// la lógica): `get_envs()` dice lo que de verdad se exporta y
/// `get_current_dir()` que el cwd no se toca.
#[cfg(test)]
mod d169_models_dir_tests {
    use super::*;

    // En los tests de este modulo el cwd se pasa como `Path::new("/")`: una ruta absoluta
    // donde no hay `tylluan.toml`. Existe solo para cumplir el parametro D5017 de
    // `kernel_command`; ninguno de estos tests mira los argumentos `--config`, que son los
    // que afirma `d5017_config_discovery_tests`.
    use std::ffi::OsStr;

    fn envs(cmd: &Command) -> Vec<(String, Option<String>)> {
        cmd.get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().to_string(),
                    value.map(|value| value.to_string_lossy().to_string()),
                )
            })
            .collect()
    }

    fn models_entry(cmd: &Command) -> Option<Option<String>> {
        envs(cmd)
            .into_iter()
            .find(|(key, _)| key == "TYLLUAN_MODELS_DIR")
            .map(|(_, value)| value)
    }

    /// T4391: la instancia manda su `DATA_DIR` al kernel. Mutación: quitar el
    /// `cmd.env("TYLLUAN_DATA_DIR", …)` de `kernel_command` hace caer este test.
    #[test]
    fn d191_exporta_el_data_dir_de_la_instancia() {
        let instancia = Path::new(r"D:\tylluan-lab\data");
        let cmd = kernel_command(
            Path::new("tylluan-nexus"),
            false,
            Some(47009),
            None,
            None,
            Some(instancia),
            "default",
            Path::new("/"),
        );
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|v| v.to_string_lossy().to_string()),
                )
            })
            .collect();
        let data = envs.iter().find(|(k, _)| k == "TYLLUAN_DATA_DIR");
        assert!(data.is_some(), "el kernel debe recibir TYLLUAN_DATA_DIR: {envs:?}");
        assert_eq!(
            data.unwrap().1.as_deref(),
            Some(instancia.to_string_lossy().as_ref())
        );
    }

    /// C-17 (TL): el arranque le dice al kernel a qué instancia pertenece, porque
    /// es lo que luego escribe en el PID file. Mutación: quitar el
    /// `cmd.env("TYLLUAN_INSTANCE", …)` hace caer este test.
    #[test]
    fn c17_el_kernel_recibe_su_instancia() {
        let cmd = kernel_command(
            Path::new("tylluan-nexus"),
            false,
            Some(47009),
            None,
            None,
            None,
            "lab",
            Path::new("/"),
        );
        let encontrado = envs(&cmd)
            .into_iter()
            .find(|(k, _)| k == "TYLLUAN_INSTANCE");
        let (_, valor) = encontrado.expect("el kernel debe recibir TYLLUAN_INSTANCE");
        assert_eq!(valor.as_deref(), Some("lab"));
    }

    /// Sin variable del operador, el kernel recibe `<install>/models`.
    ///
    /// Mutación: quitar el `cmd.env(...)` de `kernel_command` hace caer este
    /// test (y con él la garantía de que la raíz no dependa del cwd).
    #[test]
    fn d169_exporta_el_models_dir_del_install_dir() {
        let install = Path::new(r"D:\casa\.tylluan");
        let cmd = kernel_command(
            Path::new("tylluan-nexus.exe"),
            false,
            None,
            Some(install),
            None,
            None,
            "default",
            Path::new("/"),
        );
        let entry = models_entry(&cmd).expect("D-169: el kernel debe recibir TYLLUAN_MODELS_DIR");
        assert_eq!(
            entry.expect("la variable debe llevar valor"),
            install.join("models").to_string_lossy(),
            "la raíz debe ser <install>/models"
        );
    }

    /// Si el operador la fijó, manda él: la CLI no la pisa.
    #[test]
    fn d169_respeta_la_variable_del_operador() {
        let install = Path::new("/opt/tylluan");
        let operator = OsStr::new("/datos/modelos");
        let cmd = kernel_command(
            Path::new("tylluan-nexus"),
            false,
            None,
            Some(install),
            Some(operator),
            None,
            "default",
            Path::new("/"),
        );
        assert!(
            models_entry(&cmd).is_none(),
            "la CLI no debe reescribir la variable del operador"
        );
        assert_eq!(models_dir_override(Some(operator), install), None);
        // Y una variable vacía cuenta como no fijada.
        assert_eq!(
            models_dir_override(Some(OsStr::new("")), install),
            Some(install.join("models"))
        );
    }

    /// No se toca el cwd (decisión del TL: sólo la variable), y los flags
    /// existentes siguen viajando.
    #[test]
    fn d169_no_cambia_el_cwd_y_conserva_los_flags() {
        let cmd = kernel_command(
            Path::new("tylluan-nexus"),
            true,
            Some(47151),
            Some(Path::new("/opt/tylluan")),
            None,
            None,
            "default",
            Path::new("/"),
        );
        assert!(
            cmd.get_current_dir().is_none(),
            "D-169: el cwd no se toca; solo se exporta la variable"
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"--headless".to_string()), "args: {args:?}");
        assert!(args.contains(&"--port".to_string()), "args: {args:?}");
        assert!(args.contains(&"47151".to_string()), "args: {args:?}");
    }

    /// Sin directorio de instalación resoluble no se inventa una ruta: se deja
    /// el comportamiento anterior (el kernel decide, como hasta ahora).
    #[test]
    fn d169_sin_install_dir_no_exporta_nada() {
        let cmd =
            kernel_command(Path::new("tylluan-nexus"), false, None, None, None, None, "default", Path::new("/"));
        assert!(models_entry(&cmd).is_none(), "sin install dir no hay export");
    }
}

/// D5017: `install` deja `tylluan.toml` junto al binario, pero el kernel solo mira el cwd
/// del proceso y `dirs::config_dir()/tylluan-nexus`. Estos tests fijan la regla: manda el
/// cwd; si ahí no hay config, se pasa el de la instalación por `--config`.
#[cfg(test)]
mod d5017_config_discovery_tests {
    use super::*;

    fn args_of(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect()
    }

    /// Con config en el cwd no se añade `--config`: el cwd manda como hasta ahora.
    #[test]
    fn d5017_el_cwd_manda_cuando_tiene_config() {
        let raiz = tempfile::tempdir().unwrap();
        let cwd = raiz.path().join("cwd");
        let instalacion = raiz.path().join("instalacion");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&instalacion).unwrap();
        std::fs::write(cwd.join("tylluan.toml"), "[nexus]\nport = 47203\n").unwrap();
        std::fs::write(instalacion.join("tylluan.toml"), "[nexus]\nport = 47204\n").unwrap();
        let exe = instalacion.join("tylluan-nexus.exe");
        assert_eq!(
            kernel_config_override(&exe, &cwd),
            None,
            "el config del cwd no debe pisarse"
        );
    }

    /// Sin config en el cwd se usa el que está junto al binario (donde lo escribe `install`).
    #[test]
    fn d5017_sin_config_en_el_cwd_usa_el_del_binario() {
        let raiz = tempfile::tempdir().unwrap();
        let cwd = raiz.path().join("cwd");
        let instalacion = raiz.path().join("instalacion");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&instalacion).unwrap();
        std::fs::write(instalacion.join("tylluan.toml"), "[nexus]\nport = 47204\n").unwrap();
        let exe = instalacion.join("tylluan-nexus.exe");
        assert_eq!(kernel_config_override(&exe, &cwd), Some(instalacion.join("tylluan.toml")));
    }

    /// Regresión de la primera versión del parche: el config de `install_dir` (p.ej.
    /// `~/.tylluan/tylluan.toml`, el de OTRA instancia) NO se presta nunca si el binario que
    /// se va a lanzar vive en otro sitio. Medido 2026-11-25: esa rama arrancaba un kernel de
    /// prueba con el config del operador (`Loading config from: C:\\Users\\…\\.tylluan\\tylluan.toml`).
    #[test]
    fn d5017_no_presta_el_config_de_otra_instalacion() {
        let raiz = tempfile::tempdir().unwrap();
        let cwd = raiz.path().join("cwd");
        let instalacion = raiz.path().join("instalacion");
        let exe_sueltos = raiz.path().join("path");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&instalacion).unwrap();
        std::fs::create_dir_all(&exe_sueltos).unwrap();
        std::fs::write(instalacion.join("tylluan.toml"), "[nexus]\nport = 47204\n").unwrap();
        assert_eq!(
            kernel_config_override(&exe_sueltos.join("tylluan-nexus.exe"), &cwd),
            None,
            "el config de otra instalación no viaja con este binario"
        );
    }

    /// Un binario invocado por nombre suelto tiene `parent() == Some("")`: de ahí no puede
    /// salir una ruta relativa vacía.
    #[test]
    fn d5017_binario_por_nombre_no_produce_ruta_vacia() {
        let raiz = tempfile::tempdir().unwrap();
        assert_eq!(kernel_config_override(Path::new("tylluan-nexus"), raiz.path()), None);
    }

    /// Cableado, rama 1: con un cwd **sin** config, `kernel_command` añade
    /// `--config <instalacion/tylluan.toml>`. El cwd es una tempdir propia del test, no el
    /// cwd del proceso: ya no hay `return` silencioso (turno 5287 del TL, punto b).
    /// Mutación: quitar el `cmd.args(["--config", …])` de `kernel_command` tumba este test.
    #[test]
    fn d5017_kernel_command_pasa_el_config_de_la_instalacion() {
        let raiz = tempfile::tempdir().unwrap();
        let cwd = raiz.path().join("cwd_sin_config");
        let instalacion = raiz.path().join("instalacion");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&instalacion).unwrap();
        std::fs::write(instalacion.join("tylluan.toml"), "[nexus]\nport = 47204\n").unwrap();
        assert!(
            !cwd.join("tylluan.toml").is_file(),
            "precondición: el cwd de prueba no puede tener config"
        );

        let cmd = kernel_command(
            &instalacion.join("tylluan-nexus.exe"),
            false,
            Some(47204),
            Some(&instalacion),
            None,
            None,
            "deepcfg",
            &cwd,
        );
        let args = args_of(&cmd);
        let pos = args
            .iter()
            .position(|arg| arg == "--config")
            .unwrap_or_else(|| panic!("falta --config en {args:?}"));
        assert_eq!(
            args.get(pos + 1).map(String::as_str),
            Some(instalacion.join("tylluan.toml").to_str().unwrap()),
            "el --config debe apuntar al de la instalación: {args:?}"
        );
    }

    /// Cableado, rama 2: con un cwd **con** config no se añade ningún `--config`, aunque el
    /// binario traiga el suyo. El cwd manda, como hasta D5017. Mutación: hacer que
    /// `kernel_config_override` ignore el cwd (devolver siempre el hermano del binario)
    /// tumba este test.
    #[test]
    fn d5017_kernel_command_no_pisa_el_config_del_cwd() {
        let raiz = tempfile::tempdir().unwrap();
        let cwd = raiz.path().join("cwd_con_config");
        let instalacion = raiz.path().join("instalacion");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&instalacion).unwrap();
        std::fs::write(cwd.join("tylluan.toml"), "[nexus]\nport = 47203\n").unwrap();
        std::fs::write(instalacion.join("tylluan.toml"), "[nexus]\nport = 47204\n").unwrap();

        let cmd = kernel_command(
            &instalacion.join("tylluan-nexus.exe"),
            false,
            Some(47203),
            Some(&instalacion),
            None,
            None,
            "deepcfg",
            &cwd,
        );
        let args = args_of(&cmd);
        assert!(
            !args.iter().any(|arg| arg == "--config"),
            "el config del cwd no debe pisarse con --config: {args:?}"
        );
    }
}

/// U67b: el binario no debe recomendar /sse como endpoint de cliente.
/// Este test falla si el texto de ayuda (connect o raíz) vuelve a recomendar /sse.
/// Los dos imports se usan (Cli y el trait CommandFactory para `command()`), pero
/// `unused_imports` no los detecta al resolver `command()` por trait; se permite
/// explícitamente para no romper `clippy -D warnings`.
#[allow(unused_imports)]
mod u67b_no_sse_advice {
    use crate::Cli;
    use clap::CommandFactory as _;

    #[test]
    fn help_connect_no_recomienda_sse() {
        let mut cmd = Cli::command();
        let connect = cmd
            .find_subcommand_mut("connect")
            .expect("el subcomando `connect` debe existir");
        let help = connect.render_help().to_string();
        assert!(
            !help.contains("/sse"),
            "el help de `connect` todavía menciona /sse: {help}"
        );
        assert!(
            !help.contains("SSE URL"),
            "el help de `connect` todavía recomienda 'SSE URL': {help}"
        );
        assert!(
            help.contains("Remote base URL"),
            "el help de `connect` perdió la nueva descripción 'Remote base URL': {help}"
        );
    }

    #[test]
    fn help_root_no_recomienda_sse() {
        let mut cmd = Cli::command();
        let help = cmd.render_help().to_string();
        assert!(
            !help.contains("/sse"),
            "el help raíz todavía menciona /sse: {help}"
        );
    }
}
