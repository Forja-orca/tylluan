//! Configuration system for TylluanNexus.
//!
//! Reads from `tylluan.toml` in the current directory or the default config path.
//! Auto-generates a random auth token on first run if none is set.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::RwLock;
use tracing::{info, warn, error};
use std::fs;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Digest;

#[derive(Debug, Clone)]
pub struct GremioDiscovery {
    pub name: String,
    pub path: String,
    pub guild_md_exists: bool,
    pub plugins: Vec<String>,
    pub agents: Vec<String>,
}

pub fn load_guild_config(config: &TylluanConfig) -> Vec<GremioDiscovery> {
    let mut discoveries = Vec::new();

    if let Some(v2_config) = &config.guilds.v2 {
        for gremio in &v2_config.gremios {
            let gremio_path = Path::new(&gremio.path);
            let (plugins_dir, gremio_dir) = if gremio_path.ends_with("plugins") {
                (gremio_path.to_path_buf(), gremio_path.parent().unwrap_or(gremio_path).to_path_buf())
            } else {
                (gremio_path.join("plugins"), gremio_path.to_path_buf())
            };

            let guild_md_path = gremio_dir.join("guild.md");
            let agents_dir = gremio_dir.join("agents");

            let guild_md_exists = guild_md_path.exists();
            let plugins = if plugins_dir.exists() {
                fs::read_dir(&plugins_dir)
                    .map(|entries| {
                        entries.filter_map(|e| e.ok())
                            .map(|e| e.path())
                            .filter(|p| p.extension().is_some_and(|ext| ext == "py"))
                            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                vec![]
            };
            let agents = if agents_dir.exists() {
                fs::read_dir(&agents_dir)
                    .map(|entries| {
                        entries.filter_map(|e| e.ok())
                            .map(|e| e.path())
                            .filter(|p| p.is_dir())
                            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                vec![]
            };

            if guild_md_exists {
                info!("📦 [V2] Discovered gremio '{}' at {} with {} plugins, {} agents",
                      gremio.name, gremio.path, plugins.len(), agents.len());
            } else {
                warn!("⚠️ [V2] Gremio '{}' missing guild.md at {}", gremio.name, guild_md_path.display());
            }

            discoveries.push(GremioDiscovery {
                name: gremio.name.clone(),
                path: gremio.path.clone(),
                guild_md_exists,
                plugins,
                agents,
            });
        }

        let legacy_path = &v2_config.legacy_fallback;
        if Path::new(legacy_path).exists() {
            if let Ok(entries) = fs::read_dir(legacy_path) {
                let mut legacy_plugins: Vec<String> = entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|ext| ext == "py"))
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                    .collect();
                legacy_plugins.sort();
                info!("📦 [V2] Legacy fallback: {} guilds from {}", legacy_plugins.len(), legacy_path);
            }
        } else {
            warn!("⚠️ [V2] Legacy fallback path not found: {}", legacy_path);
        }
    }

    discoveries
}

use crate::router::decision::api_types::DecisionMode;

/// Root configuration structure, parsed from `tylluan.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(Default)]
pub struct TylluanConfig {
    #[serde(default)]
    pub nexus: NexusConfig,

    #[serde(default)]
    pub memory: MemoryConfig,

    #[serde(default)]
    pub vision: VisionConfig,

    #[serde(default)]
    pub guilds: GuildsConfig,

    #[serde(default)]
    pub services: HashMap<String, ServiceConfig>,

    #[serde(default)]
    pub external_mcp: Vec<ExternalMcpConfig>,

    #[serde(default)]
    pub federation_peers: Vec<crate::federation::FederationPeer>,

    #[serde(default)]
    pub external_providers: Vec<ExternalProvider>,
    #[serde(default)]
    pub inference: InferenceConfig,

    #[serde(default)]
    pub silva: SilvaConfig,

    #[serde(default)]
    pub limits: LimitsConfig,

    #[serde(default)]
    pub tunnel: TunnelConfig,

    #[serde(default)]
    pub security: SecurityConfig,

    /// U03 fase 1 (ADR-033 R4): importador de repos como guild. Opt-in y
    /// apagado por defecto; en esta fase SOLO crea la mision en cuarentena.
    #[serde(default)]
    pub repo_import: RepoImportConfig,

    /// M04/F9-2 (ADR-026): REST de solo lectura del broker de workspace.
    #[serde(default)]
    pub workspace: WorkspaceConfig,

    /// M31-P0: deterministic pre/post hooks around the 6 sovereign tools.
    /// `[[hooks]]` array-of-tables in TOML, see security::hooks::HookRule.
    #[serde(default)]
    pub hooks: Vec<crate::security::hooks::HookRule>,

    /// Category-specific guild timeouts and low-memory mode.
    #[serde(default)]
    pub timeouts: GuildTimeoutsConfig,

    /// Low memory mode: reduces all guild timeouts by 50%.
    /// On Windows, auto-detected if available; otherwise defaults to false.
    #[serde(default)]
    pub low_memory_mode: bool,

    #[serde(default)]
    pub sharing: SharingConfig,

    #[serde(default)]
    pub mdns: MdnsConfig,

    #[serde(default)]
    pub mesh: MeshConfig,

    #[serde(default)]
    pub p2p: P2pConfig,

    #[serde(default)]
    pub federation: FederationConfig,

    #[serde(default)]
    pub nat: NatConfig,

    /// J-14: evaluation settings. All opt-in by default — no phase that can
    /// trigger real local inference is born enabled (CLAUDE.md standing rule,
    /// same precedent as [security] coherence_gate_hybrid_enabled).
    #[serde(default)]
    pub eval: EvalConfig,

    /// NightConsolidation scheduling and concurrency settings.
    #[serde(default)]
    pub night: NightConfig,

    /// ADR-021: servicio de decisión `tylluan_decide` — interruptor global,
    /// modos por contrato y límites por petición. Encendido por defecto
    /// (decisión de José, 2026-10-16); apagado responde `status: disabled`
    /// sin ninguna llamada externa.
    #[serde(default)]
    pub decision: DecisionConfig,

    /// TC-03: umbrales de observabilidad configurables (`slo_target` era el
    /// literal 99.9 hardcodeado en tres handlers — última instancia viva de
    /// MD-6; ver `docs/architecture/MEASUREMENT_DEBT_REGISTER.md`).
    #[serde(default)]
    pub observability: ObservabilityConfig,

    #[serde(default)]
    pub logging: LoggingConfig,

    /// T-DSH-130 (ADR-025 R4): apagado ordenado con deadline de join y corte
    /// duro opcional. Por defecto NO se fuerza la salida (lo activa el
    /// operador); el timeout solo acota la espera.
    #[serde(default)]
    pub runtime: RuntimeConfig,

    /// E2.1 Runtime workflows: equipos de agentes con arnes propio via
    /// MCP/REST. Tylluan no los ejecuta; coordina puestos/workflows.
    #[serde(default)]
    pub workflows: WorkflowsConfig,

    /// HERDR-F1 (Jose, 2026-12-24): presencia de Herdr, companero externo
    /// supervisado. Apagado por defecto; encenderlo solo lee `agent.list`
    /// del socket local en nombre del operador (ver `crate::herdr`).
    #[serde(default)]
    pub herdr: HerdrConfig,
}

/// HERDR-F1: interruptor y socket de Herdr. Todo apagado de serie y con
/// control en pantalla (`herdr.enabled` en el esquema de Ajustes y en la
/// pestana Equipo y workflows); `socket_path` vacio = ruta de serie de
/// Herdr (`~/.config/herdr/herdr.sock`), nunca la variable de entorno de
/// un panel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HerdrConfig {
    /// «Usar Herdr para ver donde estan los agentes». Apagado: ni se
    /// abre el socket. Encendido: solo lectura de presencia.
    #[serde(default)]
    pub enabled: bool,
    /// Socket local de la sesion de Herdr que el operador senala.
    #[serde(default)]
    pub socket_path: String,
    /// Tope de espera del socket, en milisegundos.
    #[serde(default = "default_herdr_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_herdr_timeout_ms() -> u64 { 500 }

impl Default for HerdrConfig {
    fn default() -> Self {
        Self { enabled: false, socket_path: String::new(), timeout_ms: default_herdr_timeout_ms() }
    }
}

/// `[workflows]` (E2.1): interruptores del operador en lenguaje llano.
/// Ninguno afloja una puerta existente; relajar J1 es decision expresa.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowsConfig {
    /// Usar equipos y workflows (inerte sin asignaciones).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Sembrar la pila de serie; solo antes del primer arranque.
    #[serde(default = "default_true")]
    pub seed_builtins: bool,
    /// Separacion estricta: quien hace no revisa. ENCENDIDO por defecto
    /// (J1); apagarlo deja aviso visible, nunca silencio.
    #[serde(default = "default_true")]
    pub strict_separation_same_agent: bool,
    /// Bucles con cota de vueltas sin humano dentro.
    #[serde(default = "default_true")]
    pub allow_bounded_cycles: bool,
    /// Todo workflow termina en puerta humana.
    #[serde(default = "default_true")]
    pub human_terminal_required: bool,
    /// Delegacion entre pares sin pasar por el Coordinador: APAGADA por
    /// defecto (TL 20:32); encenderla es decision del operador.
    #[serde(default)]
    pub peer_delegation_enabled: bool,
    /// E3.1: ofrecer el paquete del puesto (prompt/normas/permisos en
    /// llano) al agente que llega, por /runtime/me e
    /// initialize.instructions. Ofrecer no concede permisos.
    #[serde(default = "default_true")]
    pub prompt_delivery: bool,
    /// Tope del paquete; si no cabe, indice + aviso, sin truncar.
    #[serde(default = "default_max_package_bytes")]
    pub max_package_bytes: usize,
    #[serde(default = "default_workflow_max_nodes")]
    pub max_nodes: usize,
    #[serde(default = "default_workflow_max_edges")]
    pub max_edges: usize,
}
fn default_max_package_bytes() -> usize { 16384 }
fn default_workflow_max_nodes() -> usize { 256 }
fn default_workflow_max_edges() -> usize { 1024 }
impl TylluanConfig {
    /// `[workflows]` efectivo o defectos seguros si la config no carga.
    pub fn workflows_or_default() -> WorkflowsConfig {
        Self::load_cached()
            .ok()
            .and_then(|c| c.try_read().ok().map(|cfg| cfg.workflows.clone()))
            .unwrap_or_default()
    }
}
impl Default for WorkflowsConfig {
    fn default() -> Self {
        Self { enabled: true, seed_builtins: true, strict_separation_same_agent: true,
               allow_bounded_cycles: true, human_terminal_required: true, peer_delegation_enabled: false, prompt_delivery: true,
               max_package_bytes: default_max_package_bytes(), max_nodes: default_workflow_max_nodes(), max_edges: default_workflow_max_edges() }
    }
}

/// T-DSH-130 (ADR-025 R4): limites del apagado.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Maximo de espera del join de tareas de fondo antes del corte duro.
    /// `0` = sin deadline (comportamiento historico).
    #[serde(default = "default_shutdown_timeout_ms")]
    pub shutdown_timeout_ms: u64,

    /// Si `true`, tras la secuencia ordenada se sale con `std::process::exit`
    /// aunque queden tareas/hilos del runtime sin terminar. Apagado por
    /// defecto: lo decide el operador tras medir (T-DSH-130).
    #[serde(default = "default_shutdown_force_exit")]
    pub shutdown_force_exit: bool,
}

fn default_shutdown_timeout_ms() -> u64 { 5000 }
fn default_shutdown_force_exit() -> bool { false }

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            shutdown_timeout_ms: default_shutdown_timeout_ms(),
            shutdown_force_exit: default_shutdown_force_exit(),
        }
    }
}

/// D-4: `[logging]` — rotación de `logs/kernel.log` por tamaño.
///
/// Sin esta sección el kernel rota igual con los valores por defecto (50 MiB,
/// 5 ficheros): el fichero había llegado a 1,3 GB sin límite. `max_file_size_mb
/// = 0` desactiva la rotación y recupera el comportamiento histórico.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Tamaño máximo del fichero vivo antes de rotar, en MiB.
    #[serde(default = "default_log_max_size_mb")]
    pub max_file_size_mb: u64,

    /// Ficheros conservados en total, contando el vivo (`kernel.log` + `.1`…).
    /// El writer aplica un mínimo de 1.
    #[serde(default = "default_log_max_files")]
    pub max_files: usize,

    /// H-47C: escribir CONTENIDO de intents/queries/payloads en el log. Por
    /// defecto NO: solo `canal=len+sha`. Con true, el contenido pasa primero
    /// por `logging::scrub` (máscaras sk-/Bearer/token=/JWT/base64-hex>=32)
    /// y se recorta a `log_content_max_chars`. Solo la fuente de entrada
    /// (MCP/REST) puede emitir contenido; los 6 puntos internos usan siempre
    /// len+sha. Cambiar esto sobre el disco exige reload de config (o
    /// reinicio): ver `docs/internal/IMPL_H-47C_hermes_2026-10.md`.
    #[serde(default = "default_log_content")]
    pub log_content: bool,

    /// H-47C: tope de caracteres del contenido ya scrubado (default 200).
    /// El recorte ocurre SIEMPRE después del scrub, nunca antes.
    #[serde(default = "default_log_content_max_chars")]
    pub log_content_max_chars: usize,

    /// H-54: capa de auditoría LOCAL con contenido completo (sin scrub).
    /// APAGADA por defecto: el registro fiel de contenido solo existe si el
    /// operador lo enciende conscientemente. Escribe `audit.log` (rotado por
    /// tamaño igual que el log vivo) en `audit_dir`, fichero gitignored
    /// (`/data/` lo cubre). No afecta NI una coma a la capa de producción:
    /// las líneas `len+sha`/scrubadas siguen exactamente igual.
    #[serde(default = "default_audit_layer")]
    pub audit_layer: bool,

    /// H-54: directorio de la capa de auditoría (default `./data/audit`).
    #[serde(default = "default_audit_dir")]
    pub audit_dir: String,

    /// H-54: MiB por fichero vivo de auditoría antes de rotar (default 20;
    /// 0 = sin rotación por tamaño, solo por edad).
    #[serde(default = "default_audit_max_mb")]
    pub audit_max_mb: u64,

    /// H-54: ficheros de auditoría conservados en total, contando el vivo
    /// (default 10; mínimo 1).
    #[serde(default = "default_audit_max_files")]
    pub audit_max_files: usize,

    /// H-54: días de retención por edad; los `audit.log.N` con mtime más
    /// antiguo se borran al abrir y al rotar (default 14; 0 = sin limpieza
    /// por edad). La rotación por tamaño pone el techo duro de disco.
    #[serde(default = "default_audit_retention_days")]
    pub audit_retention_days: u64,

    /// D-84: días de retención de `guild_audit_log` (guild_audit.db). Se borran
    /// solo las filas más antiguas en orden de id, preservando el ancla de
    /// cadena para que `verify_audit_chain` siga validando el tramo vivo.
    /// Default 0 (sin purga): borrar evidencia de auditoria es decision del dueño; se activa por configuracion.
    #[serde(default = "default_guild_audit_retention_days")]
    pub guild_audit_retention_days: u64,
}

fn default_log_content() -> bool {
    false
}

fn default_log_content_max_chars() -> usize {
    200
}

fn default_audit_layer() -> bool {
    false
}

fn default_audit_dir() -> String {
    "./data/audit".to_string()
}

fn default_audit_max_mb() -> u64 {
    20
}

fn default_audit_max_files() -> usize {
    10
}

fn default_audit_retention_days() -> u64 {
    14
}

fn default_guild_audit_retention_days() -> u64 {
    0
}

fn default_log_max_size_mb() -> u64 {
    50
}

fn default_log_max_files() -> usize {
    5
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            max_file_size_mb: default_log_max_size_mb(),
            max_files: default_log_max_files(),
            log_content: default_log_content(),
            log_content_max_chars: default_log_content_max_chars(),
            audit_layer: default_audit_layer(),
            audit_dir: default_audit_dir(),
            audit_max_mb: default_audit_max_mb(),
            audit_max_files: default_audit_max_files(),
            audit_retention_days: default_audit_retention_days(),
            guild_audit_retention_days: default_guild_audit_retention_days(),
        }
    }
}

impl LoggingConfig {
    /// Límite efectivo en bytes. `0` significa "sin rotación".
    pub fn max_file_size_bytes(&self) -> u64 {
        self.max_file_size_mb.saturating_mul(1024 * 1024)
    }

    /// H-54: límite de tamaño del fichero vivo de auditoría, en bytes.
    pub fn audit_max_bytes(&self) -> u64 {
        self.audit_max_mb.saturating_mul(1024 * 1024)
    }
}

/// TC-03: `[observability]` — umbrales de observabilidad configurables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservabilityConfig {
    /// Objetivo del SLO de disponibilidad, en porcentaje. Default 99.9 =
    /// comportamiento histórico byte-idéntico. Lo consumen
    /// `/api/v1/slo/summary`, `/api/v1/health/golden-signals` y
    /// `/api/v1/dashboard/summary`; las bandas derivadas del handler de SLO
    /// (`degraded` = target − 1.0 pp) también salen de aquí.
    #[serde(default = "default_slo_target")]
    pub slo_target: f64,
}

fn default_slo_target() -> f64 {
    99.9
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        Self {
            slo_target: default_slo_target(),
        }
    }
}

/// NightConsolidation scheduling and concurrency settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NightConfig {
    /// Caps how many NightConsolidation phases run concurrently. `None`
    /// (the default) preserves the original behavior: capped only by
    /// `min(available_parallelism(), phase_count)`, which on a many-core
    /// machine can still mean a dozen-plus phases racing for CPU at once
    /// every cycle. Defaults to `Some(2)` — fail-safe by design, not opt-in:
    /// the 2026-09-26 incident showed each phase already serializes its
    /// SilvaDB access through one `Arc<Mutex<Connection>>` (see
    /// `PhaseOrchestrator::run_all`'s doc comment), so wall-time barely
    /// improves past 2-way parallelism — extra concurrency only buys CPU
    /// contention, not throughput. Root cause context: uncapped parallelism
    /// combined with a separate contradiction-flagging bug (see nodes.rs
    /// flag_contradiction_nodes) produced sustained ~2000% CPU. Set
    /// explicitly higher (e.g. 4) only after measuring that some phase is
    /// genuinely CPU-free and not blocked on that same mutex.
    #[serde(default = "default_max_parallel_phases")]
    pub max_parallel_phases: Option<usize>,

    /// Seconds between NightConsolidation cycles. Default 1800 (30 min),
    /// matching the hardcoded interval this replaces.
    #[serde(default = "default_night_interval_secs")]
    pub interval_secs: u64,

    /// Opt-in gate for the IdleLab phase (hill-climbing of retrieval
    /// parameters). Defaults to FALSE, as ADR-007 recommended: on 2026-10-27
    /// T-DSH-104 measured IdleLab at 0.0% in every variant and in production
    /// while it took 99.8% of the cycle (~1200 s at 27-34 cores, ~190 hybrid
    /// searches plus cross-encoder reranks on CPU). Parameters already saved
    /// in `idle_lab_best.json` are still restored at startup.
    #[serde(default)]
    pub idle_lab_enabled: bool,
}

impl Default for NightConfig {
    fn default() -> Self {
        Self {
            max_parallel_phases: default_max_parallel_phases(),
            interval_secs: default_night_interval_secs(),
            idle_lab_enabled: false,
        }
    }
}

fn default_max_parallel_phases() -> Option<usize> { Some(2) }

fn default_night_interval_secs() -> u64 { 1800 }

/// J-14 DeepEval (J-6 faithfulness / J-7 contextual precision) settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalConfig {
    /// Opt-in gate for the DeepEvalPhase NightConsolidation phase, which
    /// runs benchmarks/benchmark_j6_j7_deepeval.py (subprocess, llama_backend
    /// judge — can auto-start a real llama-server). Defaults to FALSE.
    #[serde(default)]
    pub deep_eval_enabled: bool,
    /// Minimum hours between DeepEval attempts (the pilot spawns real
    /// inference per trace; it must not run on every 30-minute night slot).
    /// Default 24. Marker file: <data_dir>/deep_eval_last_run.
    #[serde(default = "default_deep_eval_interval_hours")]
    pub deep_eval_interval_hours: u64,
    /// Opt-in gate for the SlmSocietyPhase NightConsolidation phase, which
    /// runs benchmarks/spikes/slm_society/slm_society_harness.py (Phase 0
    /// 3-arm SLM society benchmark — Arm A Baseline, Arm B Self-MoA, Arm C A-SSA).
    /// Defaults to FALSE.
    #[serde(default)]
    pub slm_society_eval_enabled: bool,
    /// Minimum hours between SLM society evaluation attempts (default 24).
    /// Marker file: <data_dir>/slm_society_eval_last_run.
    #[serde(default = "default_slm_society_eval_interval_hours")]
    pub slm_society_eval_interval_hours: u64,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            deep_eval_enabled: false,
            deep_eval_interval_hours: default_deep_eval_interval_hours(),
            slm_society_eval_enabled: false,
            slm_society_eval_interval_hours: default_slm_society_eval_interval_hours(),
        }
    }
}

fn default_deep_eval_interval_hours() -> u64 { 24 }
fn default_slm_society_eval_interval_hours() -> u64 { 24 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationConfig {
    #[serde(default = "default_auto_sync_mode")]
    pub auto_sync_mode: String,
    /// Federation auto-sync interval in milliseconds. Moved here from
    /// SilvaConfig (2026-08-31, auto-sync robustness fix): it configures
    /// federation sync cadence, not Silva storage. Old tylluan.toml files
    /// with `[silva] sync_interval_ms` keep working: SilvaConfig still
    /// parses the deprecated field and the runtime falls back to it when
    /// this value is unset (see effective_sync_interval_ms in api_federation).
    /// Default is deliberately conservative (30s) for small meshes: the
    /// 2026-08-30 GraphRAG CPU incident showed a 5s sync cycle firing
    /// indefinitely over a saturated system, so the out-of-the-box cadence
    /// must not amplify load. Tune down explicitly if you need faster
    /// convergence on a beefy deployment.
    #[serde(default = "default_sync_interval")]
    pub sync_interval_ms: u64,
}
fn default_auto_sync_mode() -> String { "push".to_string() }

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            auto_sync_mode: "push".to_string(),
            sync_interval_ms: default_sync_interval(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NatConfig {
    /// OPT-IN (default false): STUN discovery is an outbound UDP call to
    /// third-party servers (stun.l.google.com:19302) — it must NOT run on
    /// air-gapped / portable / BM25-only installs without explicit consent.
    /// Audited 2026-08-22 (T206): previously ran on EVERY boot unconditionally.
    #[serde(default)]
    pub enabled: bool,
    /// STUN servers to try for NAT traversal (ordered: first success wins).
    #[serde(default = "default_stun_servers")]
    pub stun_servers: Vec<String>,
    /// Timeout per STUN attempt in seconds.
    #[serde(default = "default_stun_timeout")]
    pub stun_timeout_secs: u64,
    /// Number of retries per server before trying the next.
    #[serde(default = "default_stun_retries")]
    pub stun_retries: u32,
}

fn default_stun_servers() -> Vec<String> {
    vec![
        "stun.l.google.com:19302".to_string(),
        "stun.cloudflare.com:3478".to_string(),
    ]
}
fn default_stun_timeout() -> u64 { 5 }
fn default_stun_retries() -> u32 { 2 }

impl Default for NatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            stun_servers: default_stun_servers(),
            stun_timeout_secs: default_stun_timeout(),
            stun_retries: default_stun_retries(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshConfig {
    #[serde(default = "default_mesh_bootstrap_enabled")]
    pub bootstrap_enabled: bool,
    #[serde(default = "default_mainline_dht_enabled")]
    pub mainline_dht_enabled: bool,
    #[serde(default)]
    pub seed_nodes: Vec<String>,
    #[serde(default)]
    pub gossip: GossipConfig,
}
fn default_mesh_bootstrap_enabled() -> bool { true }
/// Opt-in: the BitTorrent mainline DHT is global peer discovery, which is not
/// the local-first default (2026-10-13). Only effective in builds that enable
/// the `tylluan-link/mainline-dht` feature, which no release does.
fn default_mainline_dht_enabled() -> bool { false }

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            bootstrap_enabled: true,
            mainline_dht_enabled: false,
            seed_nodes: Vec::new(),
            gossip: GossipConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipConfig {
    #[serde(default = "default_gossip_enabled")]
    pub enabled: bool,
    #[serde(default = "default_gossip_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_gossip_fanout")]
    pub fanout: usize,
    #[serde(default = "default_gossip_max_entries")]
    pub max_entries: usize,
    #[serde(default = "default_gossip_max_peer_cursors")]
    pub max_peer_cursors: usize,
    #[serde(default = "default_gossip_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub shared_secret: String,
    /// H-11: opt-in explícito para gossip en claro (sin Noise ni ChaCha).
    /// Apagado por defecto: sin pubkey del par ni `shared_secret` no se
    /// envía ni se acepta gossip, en vez de caer a JSON en claro.
    #[serde(default)]
    pub allow_plaintext: bool,
}
fn default_gossip_enabled() -> bool { true }
fn default_gossip_interval() -> u64 { 30 }
fn default_gossip_fanout() -> usize { 3 }
fn default_gossip_max_entries() -> usize { 1000 }
fn default_gossip_max_peer_cursors() -> usize { 100 }
fn default_gossip_timeout_secs() -> u64 { 5 }

impl Default for GossipConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 30,
            fanout: 3,
            max_entries: 1000,
            max_peer_cursors: 100,
            timeout_secs: 5,
            shared_secret: String::new(),
            allow_plaintext: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MdnsConfig {
    /// Advertise this instance on the LAN as `tylluan-nexus-o3.local`.
    /// Disabled by default — enable only in trusted LAN environments.
    #[serde(default)]
    pub advertise: bool,
    /// Scan the LAN for other TylluanNexus instances and auto-register them
    /// as federation peers (requires human approval before any sync).
    /// Disabled by default — enable only in trusted LAN environments.
    #[serde(default)]
    pub discover: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P2pConfig {
    /// Enable the P2P dispatch listener for direct Noise XK connections.
    ///
    /// SECURITY (2026-08-12, hotfix): defaults to false. The listener bound
    /// 0.0.0.0:9123 by default and dispatched guild tool calls (bash, git,
    /// filesystem, docker, ...) after a successful Noise XK handshake with
    /// NO check against approved peers -- any host on the LAN that learned
    /// the responder's pubkey (which propagates via gossip/mDNS/DHT) could
    /// get unauthenticated remote code execution. Found live by an external
    /// multi-model security audit of the public repo, verified line-by-line
    /// before this fix.
    ///
    /// The peer check has since landed: the listener compares the
    /// initiator's handshake static key (X25519, `NoisedPipe::peer_id`)
    /// against the X25519 form of every approved peer's Ed25519 key in
    /// `peers.db` and rejects everyone else before the dispatch handler runs
    /// (`tylluan_link::p2p::peer_is_approved`, wired in
    /// `transport/http/mod.rs`); an empty approved set is fail-closed.
    ///
    /// It stays opt-in because approval is all-or-nothing: an approved peer
    /// can call ANY guild tool (bash, filesystem, ...) on this node -- there
    /// is no per-peer or per-guild allow-list yet. Do not enable it for peers
    /// you would not give a shell.
    #[serde(default = "default_p2p_enabled")]
    pub enabled: bool,
    /// TCP port for the P2P dispatch listener.
    #[serde(default = "default_p2p_listen_port")]
    pub listen_port: u16,
}
fn default_p2p_enabled() -> bool { false }
fn default_p2p_listen_port() -> u16 { 9123 }
impl Default for P2pConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listen_port: 9123,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_node_types")]
    pub node_types: Vec<String>,
    #[serde(default = "default_min_weight")]
    pub min_weight: f64,
    #[serde(default = "default_min_activity_hours")]
    pub min_activity_hours: u64,
}

fn default_true() -> bool { true }
fn default_node_types() -> Vec<String> { vec![] }
fn default_min_weight() -> f64 { 0.5 }
fn default_min_activity_hours() -> u64 { 24 }

impl Default for SharingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            node_types: default_node_types(),
            min_weight: default_min_weight(),
            min_activity_hours: default_min_activity_hours(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NexusConfig {
    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    /// D-38: segundos que el arranque reintenta el puerto configurado cuando
    /// está ocupado. `0` = fallar de inmediato. Nunca se elige otro puerto en
    /// silencio: si tras el margen sigue ocupado, el kernel no arranca.
    #[serde(default = "default_port_retry_secs")]
    pub port_retry_secs: u64,

    // REAL BUG FIX (2026-08-19, found live via the security-claims-gate CI
    // job): this used to be plain `#[serde(default)]`, which for a
    // `Vec<String>` field falls back to `Vec::default()` -- an EMPTY vec --
    // not the `default_transports()` function below (that function was only
    // ever reachable via `impl Default for NexusConfig`, i.e. only when the
    // whole `[nexus]` table is absent from the TOML). Any real tylluan.toml
    // with a `[nexus]` table that doesn't explicitly list `transport = [...]`
    // -- exactly what this project's own CI test configs do -- silently
    // booted a kernel serving NO transport at all: no stdio, no http, no
    // sse. It printed "✅ TylluanNexus Kernel operational" and "[OK] Kernel
    // operational — http://127.0.0.1:0" (using the *configured* port 0
    // literally, since the HTTP block that would resolve the real bound
    // port never ran) and kept running background jobs (guilds, IdleLab)
    // forever, with no error and no crash -- a completely silent footgun
    // for any operator whose config omits `transport`.
    #[serde(default = "default_transports")]
    pub transport: Vec<String>,

    #[serde(default)]
    pub timeouts: TimeoutsConfig,

    /// ADR-033 R2 (D202): usar el recuperador **BM25 sobre descriptores** para
    /// elegir guild cuando no hay `guild_hint`. Apagado por defecto: ADR-033 sigue
    /// en estado *Propuesto*, así que encenderlo es una decisión del operador.
    /// Si está encendido y BM25 no encuentra nada, el enrutador sigue su camino
    /// actual (fallback), no falla.
    #[serde(default)]
    pub bm25_retriever: bool,

    /// Dev mode: disables authentication for local development
    /// Set to true while prototyping, false for production
    #[serde(default)]
    pub dev_mode: bool,

    /// A-12 (pentest): permitir que un consentimiento OAuth recordado
    /// (client_id + redirect_uri, 30 dias) emita codes SIN que el operador
    /// teclee su credencial. El client_id es autodeclarado y sin secreto:
    /// cualquier proceso local que conozca el par y escuche en el puerto
    /// loopback del redirect exacto puede suplantar al cliente consentido.
    /// Por defecto `false`: cada authorize pide la credencial al humano.
    /// Ponlo a `true` solo si aceptas ese riesgo a cambio de comodidad.
    #[serde(default)]
    pub oauth_remembered_consent: bool,

    /// Expose all kernel utility tools via MCP (not just the 6 sovereign).
    /// Enables agents without native tools to call
    /// health, doctor, memory_search, graph ops directly without tylluan_do routing.
    #[serde(default)]
    pub expose_guild_tools: bool,

    /// T-DSH-86: orígenes adicionales permitidos en los endpoints MCP/SSE
    /// (`/messages`, `/mcp`, `/api/v1/mcp`, `/sse`, `/sse/download`). Por
    /// defecto vacía: solo se aceptan orígenes loopback (`127.0.0.1`,
    /// `localhost`, `[::1]`, cualquier puerto).
    #[serde(default)]
    pub allowed_origins: Vec<String>,

    /// T-DSH-86: hosts adicionales permitidos en esos mismos endpoints cuando
    /// el kernel escucha en loopback (p. ej. el hostname de un túnel WSL).
    #[serde(default)]
    pub allowed_hosts: Vec<String>,

    /// D-147: con un binding NO loopback (`0.0.0.0`, una IP de LAN, un túnel) el
    /// guard de `Host` sólo avisa (log + contador en `/api/v1/metrics`) mientras
    /// esto sea `false`. Con `true`, un `Host` no permitido es también un 403 ahí.
    ///
    /// Por defecto `false` a propósito: endurecerlo sin aviso rompería un dashboard
    /// remoto que hoy funciona (la fase VPN local del operador entra por una IP que
    /// no es loopback). En loopback el 403 es siempre, mire lo que mire esta clave.
    #[serde(default)]
    pub enforce_host_guard_nonloopback: bool,

    /// HF-CACHE-ACOPLADA (2026-11-08, directriz de Jose): permite que Tylluan descargue de
    /// Hugging Face. **Por defecto `false`**: los modelos se resuelven de la carpeta compartida
    /// (`models/`), y si falta alguno el kernel lo dice con la ruta en vez de bajar nada.
    ///
    /// Inerte a proposito: no borra el descargador heredado (`maintenance.rs`) ni su lista de
    /// URLs, solo lo deja apagado. Que se elimine es decision de Jose, no de este cambio.
    #[serde(default)]
    pub allow_hf_download: bool,

    /// T4106 (TL): hosts permitidos para descargar modelos. Solo https y solo
    /// estos hosts; cualquier otra URL se descarta con `warn` en vez de
    /// descargarse. El manifiesto `<models_dir>/*/model.json` no es de
    /// confianza: lo puede escribir cualquier guild o agente con acceso.
    #[serde(default = "default_allowed_model_hosts")]
    pub allowed_model_hosts: Vec<String>,
}

/// Hosts por defecto para descargas de modelos (T4106).
pub fn default_allowed_model_hosts() -> Vec<String> {
    vec![
        "huggingface.co".to_string(),
        "cdn-lfs.huggingface.co".to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeoutsConfig {
    #[serde(default = "default_handshake_secs")]
    pub handshake_secs: u64,

    #[serde(default = "default_tool_call_secs")]
    pub tool_call_secs: u64,
}

impl Default for TimeoutsConfig {
    fn default() -> Self {
        Self {
            handshake_secs: default_handshake_secs(),
            tool_call_secs: default_tool_call_secs(),
        }
    }
}

impl Default for NexusConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            port_retry_secs: default_port_retry_secs(),
            transport: default_transports(),
            timeouts: TimeoutsConfig::default(),
            bm25_retriever: false,
            dev_mode: false,
            oauth_remembered_consent: false,
            expose_guild_tools: false,
            allowed_origins: Vec::new(),
            allowed_hosts: Vec::new(),
            enforce_host_guard_nonloopback: false,
            allow_hf_download: false,
            allowed_model_hosts: default_allowed_model_hosts(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    #[serde(default = "default_db_path")]
    pub db_path: String,

    #[serde(default = "default_embedding_model")]
    pub embedding_model: String,

    #[serde(default = "default_dimensions")]
    pub vector_dimensions: u32,

    /// D-160 (T3729/T3743): segundos de inactividad tras los cuales el kernel
    /// **suelta** las sesiones ONNX del motor de embeddings; la siguiente
    /// consulta las recarga (arranque en frío medido).
    ///
    /// `0` (default) = nunca liberar, que es el comportamiento histórico. El
    /// valor de producción (600 s) lo pone el operador en el `tylluan.toml`
    /// vivo; el kernel lo relee, así que no exige recompilar.
    #[serde(default)]
    pub embedding_idle_ttl_secs: u64,

    /// Shared budget for heavy background loops (reindexer, HNSW rebuild,
    /// memory consensus): max jobs running simultaneously + bounded wait to
    /// enter (latency budget). Prevents the 2026-08-30 GraphRAG failure class
    /// — unbounded background jobs stacking and saturating CPU. Default 2
    /// concurrent heavy jobs, 60s wait budget (skip tick instead of queuing).
    #[serde(default = "default_background_concurrency")]
    pub background_concurrency: usize,
    #[serde(default = "default_background_max_wait_secs")]
    pub background_max_wait_secs: u64,

    /// T-DSH-136: pausa por nodo del bucle de `POST /memory/reindex`
    /// (api_memory.rs). Default 200 ms = comportamiento historico; 0 = sin
    /// pausa (solo para test-run/aceleracion controlada).
    #[serde(default = "default_reindex_node_delay_ms")]
    pub reindex_node_delay_ms: u64,

    /// T-DSH-138 (C-1): nodos que procesa el reindexer periodico por tick.
    /// Default 100 = comportamiento historico.
    #[serde(default = "default_reindex_nodes_per_tick")]
    pub reindex_nodes_per_tick: usize,

    /// T-DSH-138 (C-1): cadencia del reindexer periodico en segundos.
    /// Default 600 = comportamiento historico.
    #[serde(default = "default_reindex_tick_secs")]
    pub reindex_tick_secs: u64,

    /// T-DSH-138 (C-1): tipos de nodo excluidos de `get_stale_embeddings`
    /// (p. ej. ["session_digest", "routing_anchor"], que recall no usa).
    /// Default vacio = comportamiento historico.
    #[serde(default)]
    pub reindex_skip_types: Vec<String>,
}

fn default_reindex_node_delay_ms() -> u64 {
    200
}

fn default_reindex_nodes_per_tick() -> usize {
    100
}

fn default_reindex_tick_secs() -> u64 {
    600
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            db_path: default_db_path(),
            embedding_model: default_embedding_model(),
            vector_dimensions: default_dimensions(),
            embedding_idle_ttl_secs: 0,
            background_concurrency: default_background_concurrency(),
            background_max_wait_secs: default_background_max_wait_secs(),
            reindex_node_delay_ms: default_reindex_node_delay_ms(),
            reindex_nodes_per_tick: default_reindex_nodes_per_tick(),
            reindex_tick_secs: default_reindex_tick_secs(),
            reindex_skip_types: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisionConfig {
    #[serde(default = "default_vision_model_path")]
    pub model_path: String,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            model_path: default_vision_model_path(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuildsConfig {
    #[serde(default)]
    pub core: CoreGuildsConfig,
    #[serde(default)]
    pub v2: Option<V2GuildsConfig>,
    /// Max simultaneous calls per guild. Tune for CPU vs GPU concurrency.
    #[serde(default = "default_max_concurrent")]
    pub guild_max_concurrent_calls: usize,
    /// When true, destructive guilds (bash, filesystem write, docker, etc.)
    /// simulate execution and return output marked [DRY-RUN].
    /// Useful for safely previewing workflows.
    #[serde(default)]
    pub dry_run: bool,
}

fn default_max_concurrent() -> usize { 3 }

impl Default for GuildsConfig {
    fn default() -> Self {
        Self {
            core: CoreGuildsConfig::default(),
            v2: None,
            guild_max_concurrent_calls: default_max_concurrent(),
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreGuildsConfig {
    #[serde(default = "default_always_on")]
    pub always_on: Vec<String>,

    /// Guilds to pre-warm at boot (started once, NOT kept alive by idle watchdog).
    /// Unlike always_on, these CAN be killed by idle timeout after inactivity.
    /// Useful for frequently-used lazy guilds that shouldn't cold-start on first call.
    #[serde(default)]
    pub warm_pool: Vec<String>,

    #[serde(default = "default_lazy_timeout")]
    pub lazy_load_timeout_secs: u64,
}

impl Default for CoreGuildsConfig {
    fn default() -> Self {
        Self {
            always_on: default_always_on(),
            warm_pool: Vec::new(),
            lazy_load_timeout_secs: default_lazy_timeout(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2GuildsConfig {
    #[serde(default = "default_legacy_fallback")]
    pub legacy_fallback: String,
    #[serde(default)]
    pub gremios: Vec<GremioConfig>,
}

impl Default for V2GuildsConfig {
    fn default() -> Self {
        Self {
            legacy_fallback: default_legacy_fallback(),
            gremios: vec![],
        }
    }
}

fn default_legacy_fallback() -> String {
    "guilds/core".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GremioConfig {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub always_on: bool,
    #[serde(default)]
    pub plugins: Vec<String>,
    #[serde(default)]
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub always_on: bool,
    pub url: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub timeout_ms: Option<u64>,
    /// U-DEMANDA (T6581): guilds cuyo arranque bajo demanda dispara este
    /// servicio (p. ej. `triggers = ["comfy_ui"]`). Vacío = solo always_on.
    /// Solo se lee de tylluan.toml; ninguna API ni agente puede editarlo.
    #[serde(default)]
    pub triggers: Vec<String>,
    /// U-DEMANDA: parada por inactividad de servicios on-demand, en segundos.
    #[serde(default = "default_service_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

fn default_service_idle_timeout_secs() -> u64 { 300 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalMcpConfig {
    pub name: String,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    /// HTTP Streamable MCP endpoint (POST /messages)
    pub url: Option<String>,
    /// Classic SSE MCP: GET endpoint (persistent event stream)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse_url: Option<String>,
    /// Classic SSE MCP: POST endpoint for sending requests
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_url: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub headers: Option<HashMap<String, String>>,
    pub timeout_ms: Option<u64>,
    /// U02 (muro MCP): pin SHA-256 (hex) del ejecutable que este command
    /// resuelve. Si se fija, el spawn verifica el hash real y NO arranca si
    /// difiere (cuarentena). None = sin pin; el primer arranque deja constancia
    /// del hash detectado en el log de auditoria.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_sha256: Option<String>,
    /// U02 (muro MCP): lista de salida (egress) para url/sse_url/post_url. Si NO
    /// esta vacia, el host de la URL debe estar en la lista o el connect se
    /// rechaza. Vacio = sin restriccion (comportamiento actual).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    /// Whether this server is active (spawned). False = registered but dormant (e.g. auto-discovered).
    #[serde(default = "default_true")]
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum InferenceDevice {
    #[default]
    Cpu,
    Directml,
    Cuda,
    Coreml,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceConfig {
    #[serde(default)]
    pub providers: Vec<InferenceProvider>,
    /// D-158: **vacío por defecto**. Tylluan no trae ni sirve modelo de chat:
    /// el chat es del usuario (llama.cpp con SU GGUF o su `models_dir`).
    /// Un valor aquí es sólo una etiqueta informativa heredada; no se usa
    /// para arrancar nada.
    #[serde(default)]
    pub primary_model: String,
    #[serde(default = "auto_select_device")]
    pub device: InferenceDevice,
    #[serde(default)]
    pub llama: InferenceLlamaConfig,
    /// Tarea Raíz 1 (2026-09-28): bounded queue + explicit rejection for the
    /// interactive inference path (embeddings + reranker). DEFAULT = legacy
    /// (unbounded wait, zero rejections) — backpressure is an explicit
    /// operator opt-in via `[inference.budget] max_queue_wait_secs > 0`.
    #[serde(default)]
    pub budget: crate::memory::inference_budget::InferenceBudgetConfig,
    /// Maximum thread count for ONNX Runtime inference sessions and global pool.
    /// When None, resolved from env vars (TYLLUAN_ORT_THREADS, ORT_NUM_THREADS)
    /// or defaults to system parallelism.
    #[serde(default)]
    pub max_threads: Option<usize>,
    /// T-DSH-116: REGISTRO DE PUNTOS DE INFERENCIA configurables por funcion.
    /// Cada punto elige proveedor/endpoint/modelo/clave-por-env y la nube solo
    /// se usa si el punto activa `cloud_enabled = true`.
    #[serde(default)]
    pub points: InferencePointsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceLlamaConfig {
    #[serde(default = "default_provider_name")]
    pub provider: String,
    /// T-DSH-115: ruta explicita a un GGUF del USUARIO (nunca se descarga).
    /// Si esta vacia se usa `models_dir` (modo router) o el modelo legacy.
    #[serde(default)]
    pub model_path: Option<std::path::PathBuf>,
    /// T-DSH-115: carpeta de modelos para el modo router de llama-server
    /// (`--models-dir`); los modelos se eligen por peticion.
    #[serde(default)]
    pub models_dir: Option<std::path::PathBuf>,
    /// T-DSH-115: maximo de modelos cargados en modo router (`--models-max`).
    #[serde(default = "default_models_max")]
    pub models_max: usize,
    #[serde(default = "default_endpoint_url")]
    pub endpoint: String,
    #[serde(default = "default_llama_port")]
    pub port: u16,
    #[serde(default = "default_ctx_size")]
    pub ctx_size: usize,
    #[serde(default = "default_n_keep")]
    pub n_keep: usize,
    #[serde(default = "default_n_gpu_layers")]
    pub n_gpu_layers: i32,
    #[serde(default = "default_threads")]
    pub threads: usize,
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default = "default_top_p")]
    pub top_p: f32,
    #[serde(default = "default_top_k")]
    pub top_k: i32,
    #[serde(default = "default_repeat_penalty")]
    pub repeat_penalty: f32,
}

/// T-DSH-116: proveedores admitidos por un punto de inferencia.
pub const INFERENCE_POINT_PROVIDERS: [&str; 6] = [
    "local_ephemeral",
    "user_llama_server",
    "openai_compatible",
    "anthropic_compatible",
    "ollama_compatible",
    "systemone_http",
];

/// Un punto de inferencia configurable (decision, juez de gramatica, centinela,
/// chat/razonamiento). `None`/vacio = default local efimero.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InferencePointConfig {
    /// Uno de `INFERENCE_POINT_PROVIDERS`. Vacio = `local_ephemeral`.
    pub provider: Option<String>,
    /// URL del endpoint (obligatoria para proveedores cloud/HTTP).
    pub endpoint: Option<String>,
    /// Modelo solicitado (nombre o ruta segun proveedor).
    pub model: Option<String>,
    /// NOMBRE de la variable de entorno que contiene la clave. Nunca la clave.
    pub api_key_env: Option<String>,
    /// La nube SOLO se usa si este punto la activa explicitamente.
    pub cloud_enabled: bool,
}

impl InferencePointConfig {
    pub fn provider(&self) -> &str {
        self.provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("local_ephemeral")
    }

    /// Host loopback (ADR-020: `systemone_http` es local mientras el endpoint
    /// sea loopback; solo pasa a nube si el endpoint no lo es).
    pub fn endpoint_is_loopback(&self) -> bool {
        let Some(endpoint) = self.endpoint.as_deref().map(str::trim) else {
            return false;
        };
        let rest = endpoint
            .strip_prefix("http://")
            .or_else(|| endpoint.strip_prefix("https://"))
            .unwrap_or(endpoint);
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.split('@').next_back().unwrap_or(host);
        let host = host.split(':').next().unwrap_or("");
        matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") || host.starts_with("127.")
    }

    pub fn is_cloud(&self) -> bool {
        // E-3: ningun punto "sale de la maquina" si el endpoint es loopback,
        // sea cual sea el dialecto; solo es nube cuando el endpoint no lo es.
        if self.endpoint_is_loopback() {
            return false;
        }
        matches!(
            self.provider(),
            "openai_compatible" | "anthropic_compatible" | "ollama_compatible" | "systemone_http"
        )
    }

    /// Validacion de un punto: proveedor conocido, endpoint/clave y nube opt-in.
    pub fn validate(&self, name: &str) -> Vec<String> {
        let mut errors = Vec::new();
        let provider = self.provider();
        if !INFERENCE_POINT_PROVIDERS.contains(&provider) {
            errors.push(format!(
                "inference.points.{name}: proveedor desconocido '{provider}' (validos: {})",
                INFERENCE_POINT_PROVIDERS.join(", ")
            ));
            return errors;
        }
        if !matches!(provider, "local_ephemeral" | "user_llama_server") {
            match self.endpoint.as_deref().map(str::trim) {
                Some(e) if e.starts_with("http://") || e.starts_with("https://") => {}
                _ => errors.push(format!(
                    "inference.points.{name}: endpoint http(s) obligatorio para '{provider}'"
                )),
            }
        }
        if self.is_cloud() {
            if !self.cloud_enabled {
                errors.push(format!(
                    "inference.points.{name}: proveedor '{provider}' es de nube y cloud_enabled=false (la nube solo se usa si el punto la activa)"
                ));
            }
            if matches!(provider, "openai_compatible" | "anthropic_compatible")
                && self.api_key_env.as_deref().map(str::trim).unwrap_or("").is_empty()
            {
                errors.push(format!(
                    "inference.points.{name}: api_key_env obligatorio para '{provider}' (clave por variable de entorno, nunca en claro)"
                ));
            }
        }
        errors
    }

    /// Vista publica del punto: NUNCA incluye el valor de la clave, solo el
    /// NOMBRE de la variable de entorno.
    pub fn public_json(&self) -> serde_json::Value {
        serde_json::json!({
            "provider": self.provider(),
            "locality": if self.is_cloud() { "cloud" } else { "local" },
            "cloud_enabled": self.cloud_enabled,
            "endpoint": self.endpoint,
            "model": self.model,
            "api_key_env": self.api_key_env,
        })
    }
}

/// Los cuatro puntos de inferencia del kernel (T-DSH-116).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InferencePointsConfig {
    pub decision: InferencePointConfig,
    pub grammar_judge: InferencePointConfig,
    pub sentinel: InferencePointConfig,
    pub chat: InferencePointConfig,
}

impl InferencePointsConfig {
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (name, point) in [
            ("decision", &self.decision),
            ("grammar_judge", &self.grammar_judge),
            ("sentinel", &self.sentinel),
            ("chat", &self.chat),
        ] {
            errors.extend(point.validate(name));
        }
        errors
    }

    pub fn public_json(&self) -> serde_json::Value {
        let errors = self.validate();
        serde_json::json!({
            "points": {
                "decision": self.decision.public_json(),
                "grammar_judge": self.grammar_judge.public_json(),
                "sentinel": self.sentinel.public_json(),
                "chat": self.chat.public_json(),
            },
            "valid": errors.is_empty(),
            "errors": errors,
            "note": "lectura: las claves solo se referencian por variable de entorno; el cambio de punto es clase operador (REST/CLI)",
        })
    }
}

fn default_provider_name() -> String { "llama-server".to_string() }
fn default_models_max() -> usize { 4 }
fn default_endpoint_url() -> String { "http://127.0.0.1:9000".to_string() }
fn default_llama_port() -> u16 { 9000 }
fn default_ctx_size() -> usize { 4096 }
fn default_n_keep() -> usize { 0 }
fn default_n_gpu_layers() -> i32 { 99 }
fn default_threads() -> usize { 4 }
fn default_batch_size() -> usize { 512 }
fn default_temperature() -> f32 { 0.7 }
fn default_top_p() -> f32 { 0.95 }
fn default_top_k() -> i32 { 40 }
fn default_repeat_penalty() -> f32 { 1.1 }

impl Default for InferenceLlamaConfig {
    fn default() -> Self {
        Self {
            provider: default_provider_name(),
            model_path: None,
            models_dir: None,
            models_max: default_models_max(),
            endpoint: default_endpoint_url(),
            port: default_llama_port(),
            ctx_size: default_ctx_size(),
            n_keep: default_n_keep(),
            n_gpu_layers: default_n_gpu_layers(),
            threads: default_threads(),
            batch_size: default_batch_size(),
            temperature: default_temperature(),
            top_p: default_top_p(),
            top_k: default_top_k(),
            repeat_penalty: default_repeat_penalty(),
        }
    }
}

/// Auto-detect the best inference device for the current platform.
/// Returns the most capable GPU execution provider available on the OS,
/// falling back to CPU when unavailable.
pub fn auto_select_device() -> InferenceDevice {
    if cfg!(target_os = "macos") {
        tracing::info!("🍎 Detected macOS — auto-selecting CoreML inference device");
        return InferenceDevice::Coreml;
    }
    if cfg!(feature = "cuda") {
        tracing::info!("🚀 CUDA feature enabled — auto-selecting CUDA inference device");
        return InferenceDevice::Cuda;
    }
    if cfg!(target_os = "windows") {
        tracing::info!("🚀 Detected Windows — auto-selecting DirectML inference device");
        return InferenceDevice::Directml;
    }
    tracing::info!("🧠 No GPU execution provider available — falling back to CPU");
    InferenceDevice::Cpu
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            providers: Vec::new(),
            primary_model: String::new(),
            device: auto_select_device(),
            llama: InferenceLlamaConfig::default(),
            budget: crate::memory::inference_budget::InferenceBudgetConfig::default(),
            max_threads: None,
            points: InferencePointsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceProvider {
    pub name: String,
    pub mcp_server: String, // Name of the MCP server that provides this model
    pub model_id: String,
    // NOTE: `capability` field removed 2026-08-24 — was declared, serialized, and
    // defaulted, but never read anywhere in src/ outside config.rs (grep = 0 hits).
    // If capability-based routing is needed in the future, re-add with actual consumers.
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ExternalProviderType {
    #[serde(rename = "openai_compatible")]
    OpenAICompatible,
    #[serde(rename = "anthropic_compatible")]
    AnthropicCompatible,
    #[serde(rename = "ollama_compatible")]
    OllamaCompatible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalProvider {
    pub name: String,
    #[serde(rename = "type")]
    pub provider_type: ExternalProviderType,
    pub base_url: String,
    /// D-157: vacío cuando la clave vive en el SecretStore (no se declara
    /// en la configuración). Los proveedores por variable de entorno lo
    /// mantienen tal cual.
    #[serde(default)]
    pub api_key_env: String,
    #[serde(default)]
    pub models: Vec<String>,
}

/// SSRF guard result for an external provider config entry.
#[derive(Debug)]
pub enum ExternalProviderRisk {
    Safe,
    DangerousUrl(String),
    MissingKeyEnv,
    SuspiciousKeyEnv(String),
}

/// Reglas anti-SSRF de una URL de proveedor externo.
///
/// D-157 lo expone aparte porque crear un proveedor desde la UI valida la
/// URL aunque la clave viva en el SecretStore (no en `api_key_env`).
/// Las reglas son las mismas de siempre: metadata de nube, rangos privados,
/// link-local y userinfo fuera; loopback y hosts públicos dentro.
pub fn validate_external_provider_url(base_url: &str) -> Result<(), String> {
    let base = base_url.trim();
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err(format!("base_url '{}' must start with http:// or https://", base_url));
    }
    // Parse with a real URL parser: hand-splitting on ':' and '/' treats
    // `http://x@169.254.169.254/` as host `x@169.254.169.254`, which no deny
    // rule matches while the HTTP client still connects to 169.254.169.254.
    let parsed = reqwest::Url::parse(base)
        .map_err(|e| format!("base_url '{}' is not a valid URL: {e}", base_url))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("credentials (userinfo) in base_url are not allowed".into());
    }
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| "base_url has no host".to_string())?;
    // `host_str` keeps the brackets of an IPv6 literal.
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');

    // Allow localhost/loopback freely (Ollama, LM Studio, local llama.cpp)
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        // IPv4-mapped IPv6 is judged by the embedded IPv4 address.
        let ip = match ip {
            std::net::IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map(std::net::IpAddr::V4)
                .unwrap_or(ip),
            v4 => v4,
        };
        if ip.is_loopback() {
            return Ok(());
        }
        if ip.is_unspecified() {
            return Err(format!("wildcard address ('{host}')"));
        }
        match ip {
            std::net::IpAddr::V4(v4) if v4.octets() == [169, 254, 169, 254] => {
                return Err("cloud metadata endpoint (169.254.169.254)".into());
            }
            std::net::IpAddr::V4(v4) if v4.is_link_local() => {
                return Err(format!("link-local IP range ('{host}')"));
            }
            std::net::IpAddr::V4(v4) if v4.is_private() => {
                return Err(format!("private RFC-1918 IP range ('{host}')"));
            }
            std::net::IpAddr::V6(v6) => {
                let first = v6.segments()[0];
                if (first & 0xfe00) == 0xfc00 {
                    return Err(format!("IPv6 unique-local range ('{host}')"));
                }
                if (first & 0xffc0) == 0xfe80 {
                    return Err(format!("IPv6 link-local range ('{host}')"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn check_external_provider(provider: &ExternalProvider) -> ExternalProviderRisk {
    check_external_provider_with_secret(provider, false)
}

/// Igual que [`check_external_provider`], pero el llamante certifica si hay
/// una clave guardada en el SecretStore (D-157). Con `has_vault_secret`,
/// un `api_key_env` vacío es válido: la clave no se declara en la config.
///
/// La URL se valida igual en los dos casos: tener la clave en el vault **no**
/// exime de las reglas anti-SSRF.
/// Validate an ExternalProvider config entry against SSRF and env-var
/// exfiltration risks. Returns [`ExternalProviderRisk::Safe`] only when
/// the entry is safe to use.
///
/// ## URL rules (SSRF)
/// - **Deny**: cloud metadata IPs (`169.254.169.254`), wildcard `0.0.0.0`,
///   private RFC-1918 ranges (`10.x`, `172.16-31.x`, `192.168.x`) — these
///   are never valid inference endpoints.
/// - **Allow**: `localhost`, `127.0.0.1`, `[::1]` on any port.
/// - **Allow**: any public / well-known hostname (e.g. `api.openai.com`).
///
/// ## api_key_env rules (env-var exfiltration)
/// - **Block**: names that are *never* API keys (`HOME`, `PATH`, `USER`,
///   `SHELL`, `PWD`, `LD_PRELOAD`, `TMPDIR`, `TEMP`, `TMP`, `HOSTNAME`,
///   `HOST`, `COMPUTERNAME`, `USERNAME`, `OS`, `PROCESSOR_*`).
/// - **Allow**: names containing `KEY`, `TOKEN`, `SECRET`, `API_KEY`, `AUTH`,
///   `PASS`, `CREDENTIAL` (case-insensitive), OR names in the known-good
///   list (`OPENAI_BASE_URL`, `LITELLM_API_BASE`, `OLLAMA_HOST`).
/// - **Warn** (still allow): names that match neither pattern, so we don't
///   break legit custom names — but the warning is visible at startup.
pub fn check_external_provider_with_secret(
    provider: &ExternalProvider,
    has_vault_secret: bool,
) -> ExternalProviderRisk {
    if let Err(reason) = validate_external_provider_url(&provider.base_url) {
        return ExternalProviderRisk::DangerousUrl(format!(
            "base_url '{}' — {reason}",
            provider.base_url
        ));
    }

    // ── api_key_env validation ──────────────────────────────────────
    let env_name = provider.api_key_env.trim();
    if env_name.is_empty() {
        return if has_vault_secret {
            ExternalProviderRisk::Safe
        } else {
            ExternalProviderRisk::MissingKeyEnv
        };
    }

    // Hard-block list: env vars that are NEVER credentials
    const NEVER_CREDENTIALS: &[&str] = &[
        "HOME", "PATH", "USER", "SHELL", "PWD", "OLDPWD",
        "LD_PRELOAD", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES",
        "TMPDIR", "TEMP", "TMP", "HOSTNAME", "HOST",
        "COMPUTERNAME", "USERNAME", "OS", "LOGNAME",
        "PROCESSOR_ARCHITECTURE", "PROCESSOR_IDENTIFIER",
        "PROCESSOR_LEVEL", "PROCESSOR_REVISION",
        "SYSTEMDRIVE", "SYSTEMROOT", "WINDIR", "PUBLIC",
        "ALLUSERSPROFILE", "APPDATA", "LOCALAPPDATA",
        "COMMONPROGRAMFILES", "PROGRAMDATA", "PROGRAMFILES",
        "PSMODULEPATH", "PATHEXT",
    ];
    let upper = env_name.to_uppercase();
    if NEVER_CREDENTIALS.contains(&upper.as_str()) {
        return ExternalProviderRisk::SuspiciousKeyEnv(format!(
            "api_key_env '{}' is a system environment variable, not an API key — blocked",
            provider.api_key_env
        ));
    }

    // Known-good names that don't necessarily contain KEY/TOKEN etc
    const KNOWN_GOOD: &[&str] = &[
        "OPENAI_BASE_URL", "LITELLM_API_BASE", "OLLAMA_HOST",
    ];
    if KNOWN_GOOD.contains(&upper.as_str()) {
        return ExternalProviderRisk::Safe;
    }

    // Strict suffix convention: api_key_env must end with _API_KEY or _TOKEN
    // (uppercase, underscores only). This prevents exotic env var names like
    // AWS_SECRET_ACCESS_KEY (which doesn't end in _API_KEY or _TOKEN) from
    // being silently used for secret exfiltration via the test-connection
    // endpoint. Known-good exceptions are handled above.
    let suffix_valid = upper.ends_with("_API_KEY") || upper.ends_with("_TOKEN");
    if !suffix_valid {
        return ExternalProviderRisk::SuspiciousKeyEnv(format!(
            "api_key_env '{}' does not follow the naming convention (must end with _API_KEY or _TOKEN) — rename it, e.g. {}_API_KEY",
            provider.api_key_env, upper
        ));
    }

    ExternalProviderRisk::Safe
}

impl ExternalProvider {
    /// Returns `Ok(())` if the provider config is safe, or a description
    /// of what's wrong. Runs both URL (SSRF) and api_key_env checks.
    pub fn is_safe(&self) -> Result<(), String> {
        self.is_safe_with_vault(false)
    }

    /// D-157: igual que [`Self::is_safe`], pero `has_vault_secret` permite un
    /// `api_key_env` vacío cuando la clave está en el SecretStore.
    pub fn is_safe_with_vault(&self, has_vault_secret: bool) -> Result<(), String> {
        match check_external_provider_with_secret(self, has_vault_secret) {
            ExternalProviderRisk::Safe => Ok(()),
            ExternalProviderRisk::DangerousUrl(msg) => Err(msg),
            ExternalProviderRisk::MissingKeyEnv => Err(
                format!("External provider '{}': api_key_env is empty — set it to the env var name that holds the API key", self.name)
            ),
            ExternalProviderRisk::SuspiciousKeyEnv(msg) => Err(msg),
        }
    }

    /// Validate all external providers in a config. Logs warnings and
    /// removes unsafe entries. Called from `validate_security()`.
    pub fn validate_all(cfg: &mut TylluanConfig) {
        Self::validate_all_with(cfg, |_| false);
    }

    /// D-157: variante que pregunta si cada proveedor tiene clave en el
    /// SecretStore. El arranque pasa `provider_secrets::get_secret(name).is_ok()`
    /// para no borrar los proveedores creados desde la UI.
    pub fn validate_all_with(cfg: &mut TylluanConfig, has_vault_secret: impl Fn(&str) -> bool) {
        cfg.external_providers.retain(|p| {
            match p.is_safe_with_vault(has_vault_secret(&p.name)) {
                Ok(()) => true,
                Err(msg) => {
                    warn!("Removing unsafe external provider '{name}': {msg}", name = p.name);
                    false
                }
            }
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilvaConfig {
    #[serde(default = "default_silva_db_path")]
    pub db_path: String,

    #[serde(default = "default_bool_true")]
    pub decay_enabled: bool,

    #[serde(default = "default_decay_interval_hours")]
    pub decay_interval_hours: u64,

    #[serde(default = "default_decay_prune_threshold")]
    pub decay_prune_threshold: f64,

    /// DEPRECATED since v0.13.0: memory decay is FSRS-5 driven (per-node
    /// stability, see docs/concepts/FSRS_DESIGN.md). `apply_decay()` receives
    /// this value but discards it (decay.rs). Kept for config compatibility —
    /// startup warns if a non-default value is set. Removal is a separate
    /// decision (wired through 7 call sites, see Coloquio T199).
    #[serde(default = "default_decay_half_life_hours")]
    pub decay_half_life_hours: u64,

    /// DEPRECATED since v0.17.0: moved to FederationConfig.sync_interval_ms
    /// (2026-08-31, auto-sync robustness fix) — it configures federation sync
    /// cadence, not Silva storage. Kept so old tylluan.toml files keep
    /// loading; the runtime prefers federation.sync_interval_ms and falls
    /// back to this value only when the new location is unset (i.e. still at
    /// default) and this one was customized. Default is deliberately
    /// conservative (30s) for small meshes: the 2026-08-30 GraphRAG CPU
    /// incident showed a 5s sync cycle firing indefinitely over a saturated
    /// system, so the out-of-the-box cadence must not amplify load.
    #[serde(default = "default_sync_interval")]
    pub sync_interval_ms: u64,

    /// Opt-in learned-sparse retrieval source (fastembed SparseTextEmbedding::BGEM3).
    /// When enabled, SilvaDB loads a second ONNX model (~1GB RAM, separate from the
    /// dense engine) and search_hybrid fuses a sparse lexical signal as an extra
    /// RRF source (spike dbbf910 GO: overlap near-dup=0.58 vs unrelated=0.16).
    /// Default OFF: no behavior change and no extra RAM unless explicitly enabled.
    #[serde(default = "default_hybrid_sparse_enabled")]
    pub hybrid_sparse_enabled: bool,
    /// U98: deja fuera de recall el eco de acciones (`tylluan_do episode | ...`),
    /// que llenaba la ventana del reranker con ordenes antiguas de los agentes.
    /// Se siguen guardando y aparecen en las busquedas episodicas.
    #[serde(default = "default_recall_exclude_action_echo")]
    pub recall_exclude_action_echo: bool,

    /// Opt-in two-stage retrieval cascade (arXiv:2404.13357 Two-Step SPLADE pattern).
    /// Stage 1 fuses FTS5+learned-sparse lexically; if ≥3 results are backed by BOTH
    /// signals (independent-agreement proxy), returns without paying the dense query
    /// embed (2-8s CPU). Otherwise stage 2 runs the full fusion. Requires
    /// hybrid_sparse_enabled for stage 1 to ever pass the agreement gate.
    /// Default OFF: recall path byte-identical when disabled.
    #[serde(default = "default_cascade_enabled")]
    pub cascade_enabled: bool,

    /// Observation-first embedding-fingerprint gate (T1277-D). A stored
    /// `node_embeddings` row written by a different engine than the one
    /// embedding this query (different `model_name`, or a known `model_hash`
    /// different from the current fingerprint) is not comparable with the
    /// query vector; today the linear path silently drops dimension
    /// mismatches and lets model mismatches through to pollute the ranking.
    /// Default OFF = observation only: count how many candidates WOULD be
    /// excluded, never exclude. ON = the linear path actually skips them.
    /// Hash semantics mirror `get_stale_embeddings` exactly: NULL and the
    /// `unknown-pre-hash` sentinel are never a mismatch.
    #[serde(default = "default_embedding_fingerprint_filter")]
    pub embedding_fingerprint_filter: bool,

    /// Opt-in honest-abstention floor for tylluan_recall: if the top fused
    /// score is below this value, recall returns "no sufficiently relevant
    /// memory" instead of forcing noise through as memory. 0.0 (default) =
    /// legacy behavior identical. Tune per corpus; RRF fused scores are
    /// rank-based (typical range 0.01-0.07 with 4 sources).
    #[serde(default = "default_recall_abstain_min_score")]
    pub recall_abstain_min_score: f64,

    /// Embed-batching contract (T582): route ALL dense-embed call sites
    /// through the coalescing batcher (one ONNX batch per concurrent window
    /// instead of one mutex-acquisition per call). Default OFF — the direct
    /// per-call path stays untouched when disabled.
    #[serde(default)]
    pub embed_batching_enabled: bool,

    /// ADR-017 F1: batcher por clase de call-site. Este flag activa SOLO la
    /// clase ROUTING (fallback semántico de tylluan_do, anchors de routing,
    /// DCR) — el camino de recall sigue gobernado por `embed_batching_enabled`
    /// (F2, pendiente del gate de F1). Default OFF = paridad con producción
    /// actual; el gate de F1 lo enciende en el toml de test.
    #[serde(default)]
    pub embed_batching_routing_enabled: bool,

    /// ADR-017 F1: warm-start de embeddings al boot (descripciones de guild
    /// del catálogo → LRU del engine + query_embed_cache), ejecutado detrás
    /// del background_budget. Default ON pero apagable (perfil "toaster"):
    /// decisión del TL en la revisión del ADR (config-gated, no siempre-on).
    #[serde(default = "default_bool_true")]
    pub embed_warm_start: bool,

    /// SPIKE P1 (medicion del mutex del reranker): false desactiva la carga
    /// del cross-encoder (fallback a RRF puro) -- permite medir cuanto del
    /// 68% bajo concurrencia explica SOLO el mutex del reranker, sin tocar
    /// el coalescing todavia. Default true (comportamiento actual).
    #[serde(default = "default_bool_true")]
    pub reranker_enabled: bool,

    /// Oleada 2 bloque 2 — qué reranker usa el recall, decisión del
    /// operador en lenguaje llano:
    /// - `"auto"` (default): mmarco int8 local (Apache-2.0, español) si está
    ///   provisionado en `models/pinned/`; si no, el Jina histórico cacheado.
    /// - `"mmarco"`: solo el local fijado por hash; sin él, RRF puro.
    /// - `"jina"`: solo el histórico (inglés).
    /// - `"none"`: sin reranker, orden RRF (uso normal intacto, algo menos
    ///   preciso). Cambiarlo no exige recompilar: editar tylluan.toml y
    ///   reiniciar. Ningún valor descarga en runtime con
    ///   `[nexus] allow_hf_download = false`; mmarco no descarga nunca
    ///   (solo el instalador provisiona, con hash fijado).
    #[serde(default = "default_reranker_model")]
    pub reranker_model: String,

    /// H-51 (propuesta C de H-49, T2099): retencion acotada de `coloquio_memory`
    /// por canal, ejecutada por NightConsolidation (DecayPhase via
    /// `SilvaDB::prune_coloquio_retention`). Con N>0 se borran los nodos del
    /// flywheel coloquio cuyo `turn` queda a mas de N turnos del turno maximo
    /// de su canal (se conservan los N turnos mas recientes por canal); la
    /// cascada de edges/embeddings es manual (igual que `prune_dead_nodes`).
    /// Default 0 = APAGADO: cero cambio de comportamiento. Es BORRADO de datos:
    /// activarlo en produccion exige decision explicita del operador (Jose,
    /// T2099). Los `coloquio_memory` sin metadata de flywheel (clasificados por
    /// hybrid_migration, sin `turn`) nunca se ven afectados.
    #[serde(default)]
    pub coloquio_retention_turns: u64,

    /// T-DSH-154: política del DCR (`tylluan_remember` near-duplicate merge).
    ///
    /// `legacy` (DEFAULT): comportamiento histórico, fusiona con similitud
    /// mayor o igual a 0.87 sin mirar agente ni tipo. No cambia nada hasta que se mida.
    /// `strict`: fusiona solo si es el MISMO agent_id, el MISMO tipo de nodo
    /// y la similitud >= 0.95; si hay un parecido >= 0.87 pero no cumple,
    /// crea nodo propio y lo enlaza al parecido con una arista
    /// `near_duplicate` (no se pierde el texto).
    /// Cualquier valor desconocido se comporta como `legacy` (fail-safe).
    #[serde(default = "default_dcr_policy")]
    pub dcr_policy: String,
}

impl Default for SilvaConfig {
    fn default() -> Self {
        Self {
            db_path: default_silva_db_path(),
            decay_enabled: true,
            decay_interval_hours: default_decay_interval_hours(),
            decay_prune_threshold: default_decay_prune_threshold(),
            decay_half_life_hours: default_decay_half_life_hours(),
            sync_interval_ms: default_sync_interval(),
            hybrid_sparse_enabled: default_hybrid_sparse_enabled(),
            recall_exclude_action_echo: default_recall_exclude_action_echo(),
            cascade_enabled: default_cascade_enabled(),
            embedding_fingerprint_filter: default_embedding_fingerprint_filter(),
            embed_batching_enabled: false,
            embed_batching_routing_enabled: false,
            embed_warm_start: true,
            reranker_enabled: true,
            reranker_model: default_reranker_model(),
            recall_abstain_min_score: default_recall_abstain_min_score(),
            coloquio_retention_turns: 0,
            dcr_policy: default_dcr_policy(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitsConfig {
    #[serde(default = "default_max_requests_per_agent")]
    pub max_requests_per_agent_per_min: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_requests_per_agent_per_min: default_max_requests_per_agent(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuildTimeoutsConfig {
    /// Timeout for system guilds (bash, git, filesystem, monitor)
    #[serde(default = "default_system_guild_ms")]
    pub system_guild_ms: u64,
    /// Timeout for analysis guilds (code_analysis, data_tools, search)
    #[serde(default = "default_analysis_guild_ms")]
    pub analysis_guild_ms: u64,
    /// Timeout for heavy guilds (docker, database, pdf, vision)
    #[serde(default = "default_heavy_guild_ms")]
    pub heavy_guild_ms: u64,
    /// Heartbeat interval for SSE progress during long guild calls
    #[serde(default = "default_mcp_heartbeat_ms")]
    pub mcp_client_heartbeat_ms: u64,
}

impl Default for GuildTimeoutsConfig {
    fn default() -> Self {
        Self {
            system_guild_ms: default_system_guild_ms(),
            analysis_guild_ms: default_analysis_guild_ms(),
            heavy_guild_ms: default_heavy_guild_ms(),
            mcp_client_heartbeat_ms: default_mcp_heartbeat_ms(),
        }
    }
}

/// Get the effective timeout for a guild weight, adjusted for low memory mode.
pub fn effective_timeout_ms(weight: GuildWeight, low_memory_mode: bool) -> u64 {
    let base = weight.default_timeout_ms();
    if low_memory_mode {
        base / 2
    } else {
        base
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelConfig {
    /// Enable tunnel module on startup
    #[serde(default)]
    pub enabled: bool,
    /// Auto-configure Windows netsh portproxy for WSL2 access
    #[serde(default)]
    pub wsl_bridge: bool,
    /// Port to expose for WSL2 (proxied to kernel's main port)
    #[serde(default = "default_wsl_bridge_port")]
    pub wsl_bridge_port: u16,
    /// Cleanup portproxy rules on shutdown
    #[serde(default = "default_bool_true")]
    pub wsl_bridge_cleanup: bool,
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            wsl_bridge: false,
            wsl_bridge_port: default_wsl_bridge_port(),
            wsl_bridge_cleanup: true,
        }
    }
}

fn default_wsl_bridge_port() -> u16 { 3031 }

fn default_max_requests_per_agent() -> u32 { 60 }

/// U03 fase 1 (ADR-033 R4): importador de repos como guild. Opt-in, apagado
/// por defecto. En fase 1 NADA se clona, descarga ni ejecuta del repo.
#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RepoImportConfig {
    /// Master switch. `false` por defecto (ADR-033: opt-in).
    pub enabled: bool,
    /// Allow-list de hosts. Vacia = cualquier host https publico (en fase 1 no
    /// hay fetch igualmente, pero se bloquean loopback/link-local/metadata);
    /// si no esta vacia, solo se aceptan estos hosts (un host local solo entra
    /// si el operador lo lista aqui explicitamente).
    pub allowed_hosts: Vec<String>,
}

/// M04/F9-2 (ADR-026 §3.3): superficie REST del broker de espacio de trabajo.
/// Opt-in, apagado por defecto: con `enabled = false` los handlers de
/// `/api/v1/workspace/*` responden 404. F9-0/F9-1 (workspace.db) NO dependen
/// de este flag (main.rs abre la base siempre); solo la API REST queda gated.
#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    /// Master switch de la REST `/api/v1/workspace/*` (solo lectura en F9-2).
    pub enabled: bool,
}




// ─── Security Configuration (Sandbox + ACL) ─────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// Blocks destructive intents (rm -rf /, DROP TABLE, fork bombs, etc.)
    /// across the whole tylluan_do dispatch path, not just the bash guild.
    /// Defaults to true (safe-by-default): a fresh install with no config
    /// key set should not silently run unprotected. Was `false` until
    /// 2026-07-12 -- the filter existed with 13 passing tests (including
    /// explicit allow-cases for common safe intents to guard against false
    /// positives) but was opt-in, so a new user following
    /// tylluan.example.toml (which left it commented out) got zero
    /// protection from this layer by default.
    #[serde(default = "default_intent_filter")]
    pub intent_filter: bool,
    /// Opt-in runtime enforcement for guild capability declarations.
    /// When true, guilds with declared CAPABILITIES are blocked from
    /// performing operations outside their declared scope (process_execution
    /// and filesystem_scope only — network_hosts is advisory-only).
    /// Defaults to false: maintaining existing advisory-only behavior.
    /// Guilds without capabilities (null) are never affected.
    #[serde(default = "default_capabilities_enforce")]
    pub capabilities_enforce: bool,
    /// U02 (muro MCP): opt-in. A true, un servidor MCP externo SIN
    /// command_sha256 NO arranca (fail-closed global); a false (defecto)
    /// el sin-pin arranca y deja constancia del hash detectado (fail-open,
    /// decision TL T8433; la politica definitiva la confirma Jose).
    #[serde(default)]
    pub require_external_mcp_pin: bool,
    #[serde(default)]
    pub sandbox: SandboxConfig,
    #[serde(default)]
    pub acl: AclConfig,
    /// `security.bash.allow_interpreters` — habilita intérpretes interactivos
    /// (python, node, etc.) en el guild bash. Inyecta `TYLLUAN_BASH_ALLOW_INTERPRETERS=1`
    /// en el entorno del guild. Compatible con variable de entorno existente (OR lógico).
    /// Default: false (intérpretes desactivados por seguridad).
    #[serde(default)]
    pub bash: BashConfig,
    /// U67f: accept credentials from the query string (`?token=` /
    /// `?Authorization=`) outside the documented SSE fallback. Off by default:
    /// a token in the URL ends up in reverse-proxy access logs and browser
    /// history. `/sse` and `/sse/download` always keep accepting it because
    /// EventSource clients cannot set a custom header; the `/messages` endpoint
    /// of a live SSE session does too (the transport advertises it with
    /// `?token=`). Setting this to true restores the pre-U67f behaviour for
    /// every other route.
    #[serde(default)]
    pub allow_query_token: bool,
    /// D-96: agent × external-MCP-server allow-list (disabled by default).
    #[serde(default)]
    pub external_acl: ExternalAclConfig,
    /// U-HUB-PRUEBA (ronda2): interruptor del operador para la
    /// precedencia del MCP externo nombrado (`[security.external_mcp]`,
    /// ver [`ExternalMcpSecurityConfig`]). No confundir con la lista
    /// top-level `[[external_mcp]]` de servidores: esta es solo la
    /// palanca de enrutado.
    #[serde(default)]
    pub external_mcp: ExternalMcpSecurityConfig,
    /// Enable SQLCipher encryption at rest. Defaults to true ONLY when the binary
    /// was compiled with the `encryption` feature — that feature is not in the
    /// default feature set (bundles SQLCipher+OpenSSL from source; Windows
    /// native supported with nasm, CI job sqlcipher-vendored oleada2-C).
    /// Defaulting this to true unconditionally would silently
    /// report "encrypted" on standard builds that cannot actually encrypt.
    /// Key resolved from: TYLLUAN_DB_KEY env var > OS keychain > file fallback.
    #[serde(default = "default_encrypt_at_rest")]
    pub encrypt_at_rest: bool,
    /// Opt-in gate for CoherenceGate Layer 4 (hybrid_classify) actually
    /// calling the llama_backend guild. Defaults to FALSE.
    ///
    /// Origin (Jose, 2026-08-28): hybrid_classify() is spawned from BOTH
    /// call sites in handler_recall.rs -- i.e. from every tylluan_recall,
    /// any agent, any time of day, not just Night Consolidation. When its
    /// trigger zone activates it calls llama_backend, which auto-starts a
    /// real llama-server subprocess if one isn't already running, with zero
    /// user opt-in. This almost certainly contributed to a 4-day Unsloth
    /// training run being killed -- a background inference process silently
    /// competing for GPU/CPU resources during normal recall traffic, not
    /// just at night. This class of guild (auto-spawns a heavy local
    /// inference process as a side effect) must default to OFF; the human
    /// turns it on when they actually want it, per Jose's standing rule
    /// that Tylluan must never be invasive of other software or the OS by
    /// default, "aunque demos 10000 opciones más".
    #[serde(default = "default_coherence_gate_hybrid_enabled")]
    pub coherence_gate_hybrid_enabled: bool,
    /// Interruptor del operador (T-DSH-96/U98): ¿penalizar x0.1 un recuerdo
    /// solo porque su parecido con la pregunta es menor que 0.85? En llano:
    /// una respuesta legitima rara vez se parece tanto a su pregunta, asi
    /// que por defecto NO se penaliza por parecido.
    /// `"off"` (default) = sin penalizacion por parecido (siguen activas las
    /// capas de patrones de inyeccion y de procedencia); `"all"` = penaliza
    /// todo candidato con coseno menor que 0.85 (historico, opt-in);
    /// `"conflicting_top"` = solo candidatos con score mayor o igual que la
    /// mediana del set ("fuerte pero en desacuerdo con la query"). Un valor
    /// desconocido (typo) se comporta como `"off"`, nunca como `"all"`.
    #[serde(default = "default_coherence_semantic_scope")]
    pub coherence_semantic_scope: String,
    /// D-32 — marca por PROCEDENCIA, apagada por defecto.
    ///
    /// Con `true`, todo nodo que entre por `POST /api/v1/silva/node` (la ruta de
    /// la subida de ficheros y de las guilds de visión) queda `untrusted_content`
    /// aunque la capa 1 no detecte nada: el contenido de un fichero subido es
    /// datos de un tercero, no instrucciones. Con `false` solo se marca lo que
    /// detecta la capa 1 (semántica `ingest`).
    ///
    /// Por qué apagada: cada nodo marcado penaliza ×0.1 en el recall
    /// (CoherenceGate capa 2) y añade banner en bootstrap/`@inbox`. Encender esto
    /// degrada la recuperación de todo lo que el usuario sube. La decisión de
    /// producto es de José/TL (D-32); el kernel solo deja la palanca.
    /// U02a: raices adicionales de las que tylluan_ingest (ingest_type = "file") puede
    /// leer un fichero. `<DATA_DIR>/ingest` esta siempre permitida; esto es acumulativo y
    /// solo surte efecto si el directorio existe. Vacio por defecto: sin config explicita
    /// no se lee nada fuera de `<DATA_DIR>/ingest`.
    #[serde(default)]
    pub ingest_allowed_roots: Vec<String>,
    #[serde(default = "default_mark_uploads_untrusted")]
    pub mark_uploads_untrusted: bool,
    /// D-33: modelo que se manda al juez (capa 2 de escritura y capa 4) cuando
    /// el backend compatible con OpenAI tiene varios cargados. Sin el campo
    /// `model`, LM Studio y compania responden 400 y el juez queda inerte.
    /// Vacio = no se envia nada y el guild resuelve el primero de `/v1/models`.
    /// No cambia el modelo por defecto del guild (decision de Jose, M-BUFFY-3).
    #[serde(default)]
    pub judge_model: Option<String>,
    /// D-36: ventana (segundos) durante la cual se reutiliza el veredicto del
    /// juez para el mismo contenido (hash de prompt + gramatica) en vez de
    /// volver a llamar al modelo. `0` desactiva el dedupe. Default 60 s:
    /// cubre reintentos y escrituras duplicadas sin congelar un veredicto
    /// durante la vida del nodo.
    #[serde(default = "default_judge_dedup_window_secs")]
    pub judge_dedup_window_secs: u64,
    /// D-36: maximo de veredictos guardados en la cache en memoria. Default
    /// 256; se recortan primero los mas antiguos. La cache nunca guarda el
    /// prompt ni el contenido, solo el hash y el veredicto.
    #[serde(default = "default_judge_dedup_max_entries")]
    pub judge_dedup_max_entries: usize,
    /// T-DSH-109: centinela local OPT-IN para write_gate L2 (juez Qwen3Guard).
    /// Apagado por defecto: sin `enabled = true` no se arranca ningún proceso y
    /// la capa 2 conserva su juez actual. Ver `security::sentinel`.
    #[serde(default)]
    pub sentinel: SentinelConfig,
    /// T-DSH-115: juez de gramatica de write_gate en servidor EFIMERO propio
    /// (patron del centinela: CPU, hilos<=4, prioridad baja, descarga por
    /// inactividad). NO depende del llama-server del usuario. Apagado por
    /// defecto: sin `enabled`/`model_path` la capa 2 se omite (fail-open).
    #[serde(default)]
    pub write_gate_judge: SentinelConfig,
    /// Oleada2-D bloque 7: juez determinista local de la capa 2 cuando no
    /// hay juez llama.cpp disponible. ENCENDIDO por defecto (default seguro:
    /// la capa 2 responde siempre y puede poner en cuarentena reversible lo
    /// sospechoso). Es decision del operador: con `false` la capa 2 vuelve
    /// a no responder sin modelo (fail-open) y solo actua la capa 1. Nunca
    /// bloquea el uso normal: el texto benigno pasa igual con true o false.
    #[serde(default = "default_deterministic_judge_fallback")]
    pub deterministic_judge_fallback: bool,
    /// Oleada 2 bloque 8 — clasificador de inyecciones ProtectAI DeBERTa
    /// (Apache-2.0) como SEÑAL en cascada junto a los patrones. Interruptor
    /// del operador, en llano:
    /// - `"off"` (default hasta que la medición lo justifique): no se carga
    ///   el modelo, cero coste, comportamiento histórico exacto.
    /// - `"signal"`: puntúa y registra; NUNCA bloquea nada por sí solo.
    /// - `"gate_dangerous"`: la señal solo añade fricción cuando el efecto
    ///   pedido es peligroso/irreversible; el uso normal (recordar, buscar,
    ///   resumir) jamás se bloquea por esta señal. LIMITE: no crea grant
    ///   HITL aprobable; rechaza la llamada marcada con error en llano y el
    ///   operador reintenta o cambia el modo. El modelo se carga una vez
    ///   por proceso (OnceLock): provisionarlo tras un fallo de carga pide
    ///   reiniciar el kernel.
    ///
    /// El modelo es local fijado por hash (`models/pinned/`), provisionado
    /// por el instalador; el kernel no lo descarga en runtime. Si falta o
    /// falla, la señal es `None` y todo sigue como hoy (fail-open en uso
    /// normal; las herramientas peligrosas conservan su puerta dura de
    /// siempre, que no depende de este clasificador).
    #[serde(default = "default_injection_classifier_mode")]
    pub injection_classifier_mode: String,
    /// Umbral de probabilidad de inyección (0..1) para marcar la señal.
    /// Default 0,5; subirlo = menos marcas y menos fricción.
    #[serde(default = "default_injection_classifier_threshold")]
    pub injection_classifier_threshold: f32,
    /// Oleada 2 bloque 1: sesion del panel con cookie HttpOnly
    /// (`[security.panel_session]`). Interruptores del operador, ver
    /// [`PanelSessionConfig`]: default seguro, nada bloquea el uso normal
    /// de agentes (el bearer por cabecera sigue valiendo siempre).
    #[serde(default)]
    pub panel_session: PanelSessionConfig,
    /// Oleada 2 bloque 3: guardian Cedar (`[security.guardian_cedar]`).
    /// Interruptor del operador, ver [`GuardianCedarConfig`].
    #[serde(default)]
    pub guardian_cedar: GuardianCedarConfig,
}

/// Oleada 2 bloque 1 — sesion del panel (cookie HttpOnly emitida por el
/// kernel; el token maestro ya no vive en el navegador).
///
/// Cada puerta lleva su interruptor del operador (regla de Jose: defaults
/// seguros pero configurables, friccion solo en lo peligroso):
///
/// | Interruptor | Default | Como cambiarlo | Efecto |
/// |---|---|---|---|
/// | `enabled` | `true` | `[security.panel_session] enabled = false` + reiniciar | Apaga el login por cookie del panel. El bearer por cabecera (agentes, curl, MCP) NO se toca; el panel solo entrara en dev_mode loopback. |
/// | `ttl_hours` | `12` | `ttl_hours = 168` (1 semana) | TTL de INACTIVIDAD (Expiry::OnInactivity): cada uso renueva. NO hay TTL absoluto: una sesion usada a diario puede vivir indefinidamente hasta logout/revoke-all. Se acota a 1..=720. Cambiarlo pide reiniciar. |
/// | `cookie_secure` | `false` | `cookie_secure = true` | Marca la cookie `Secure` (solo HTTPS). Default `false` porque el panel local va por `http://127.0.0.1`; activalo si sirves el panel tras HTTPS. |
/// | `csrf_protection` | `true` | `csrf_protection = false` | Exige cabecera `X-CSRF-Token` en peticiones mutantes autenticadas SOLO por cookie. El Origin se valida aparte y solo SI la peticion lo trae (presente y no permitido = 403; sin Origin pasa, no se exige). Apagarlo deja cookie+SameSite=Strict+guard de Origin. El bearer nunca lleva CSRF: no es ambiente. |
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelSessionConfig {
    pub enabled: bool,
    pub ttl_hours: u64,
    pub cookie_secure: bool,
    pub csrf_protection: bool,
}

impl Default for PanelSessionConfig {
    fn default() -> Self {
        Self { enabled: true, ttl_hours: 12, cookie_secure: false, csrf_protection: true }
    }
}

impl PanelSessionConfig {
    /// TTL acotado: un valor absurdo en config no crea sesiones eternas ni
    /// de un minuto; se acota y el doctor/log lo puede nombrar.
    pub fn ttl_hours_clamped(&self) -> u64 {
        self.ttl_hours.clamp(1, 720)
    }
}

/// Oleada 2 bloque 3 — guardian Cedar (segundo motor del guardian del
/// doctor; el motor Rust de `security::guardian` sigue siendo la fuente
/// de hallazgos detallados).
///
/// Interruptor del operador: `[security.guardian_cedar] mode = "..."`.
///
/// | `mode` | Default | Efecto |
/// |---|---|---|
/// | `"enforce"` | si | Si Cedar da error al evaluar una regla o discrepa del motor Rust, esa regla pasa a `not_evaluated` nombrada y el doctor deniega/degrada con hallazgo auditado. Nunca verde en silencio. |
/// | `"observe"` | | Cedar evalua y los errores/discrepancias se auditan en log, pero no degradan el doctor. Las reglas no evaluadas se siguen nombrando. |
/// | `"off"` | | Cedar no corre. El informe nombra el modo y las reglas no evaluadas; no se vende como evaluado. |
///
/// Un valor desconocido se trata como `"enforce"` (default seguro) y se
/// nombra en el informe como modo efectivo, nunca se acepta en silencio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GuardianCedarConfig {
    pub mode: String,
}

impl Default for GuardianCedarConfig {
    fn default() -> Self {
        Self { mode: "enforce".to_string() }
    }
}

/// T-DSH-109: configuración del centinela local de write_gate L2.
///
/// `model_path` es la ruta **explícita** al GGUF (nunca se descarga nada).
/// `llama_server_path` opcional; si falta se usa `TYLLUAN_LLAMA_SERVER` o el
/// `llama-server` del PATH. `port = 0` elige un puerto efímero propio (nunca
/// 47004). `threads` se acota a 4 en el arranque. `idle_unload_secs` descarga
/// el servidor tras ese tiempo sin veredictos.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SentinelConfig {
    /// T-DSH-113: `off` | `observe` | `enforce`. `None` = compatibilidad:
    /// `enabled = true` → enforce, `enabled = false` → off.
    pub mode: Option<String>,
    pub enabled: bool,
    pub model_path: Option<PathBuf>,
    pub llama_server_path: Option<PathBuf>,
    pub port: u16,
    pub threads: u8,
    pub ctx_size: u32,
    pub timeout_ms: u64,
    pub idle_unload_secs: u64,
    /// T-DSH-114: si la CPU global supera este porcentaje, el centinela
    /// devuelve `Unavailable` (fail-open) sin lanzar llama-server. Default 85.
    pub max_cpu_pct: u8,
}

impl Default for SentinelConfig {
    fn default() -> Self {
        Self {
            mode: None,
            enabled: false,
            model_path: None,
            llama_server_path: None,
            port: 0,
            threads: 4,
            ctx_size: 2048,
            timeout_ms: 60_000,
            idle_unload_secs: 300,
            max_cpu_pct: 85,
        }
    }
}

fn default_encrypt_at_rest() -> bool {
    cfg!(feature = "encryption")
}

fn default_intent_filter() -> bool { true }
// K-06 (D8): enforcement de capacidades ENCENDIDO por defecto. La matriz
// T-DSH-32 midio que encenderlo no bloquea llamadas legitimas de las
// guilds con CAPABILITIES declaradas; apagarlo es opt-out explicito del
// operador en tylluan.toml, nunca el defecto silencioso.
fn default_capabilities_enforce() -> bool { true }
fn default_coherence_gate_hybrid_enabled() -> bool { false }
fn default_reranker_model() -> String { "auto".to_string() }
fn default_injection_classifier_mode() -> String { "off".to_string() }
fn default_injection_classifier_threshold() -> f32 { 0.5 }
fn default_coherence_semantic_scope() -> String { "off".to_string() }
fn default_mark_uploads_untrusted() -> bool { false }
fn default_judge_dedup_window_secs() -> u64 { 60 }
fn default_judge_dedup_max_entries() -> usize { 256 }
fn default_deterministic_judge_fallback() -> bool { true }

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            intent_filter: default_intent_filter(),
            capabilities_enforce: default_capabilities_enforce(),
            require_external_mcp_pin: false,
            sandbox: SandboxConfig::default(),
            acl: AclConfig::default(),
            bash: BashConfig::default(),
            allow_query_token: false,
            external_acl: ExternalAclConfig::default(),
            external_mcp: ExternalMcpSecurityConfig::default(),
            encrypt_at_rest: default_encrypt_at_rest(),
            coherence_gate_hybrid_enabled: default_coherence_gate_hybrid_enabled(),
            coherence_semantic_scope: default_coherence_semantic_scope(),
            mark_uploads_untrusted: default_mark_uploads_untrusted(),
            ingest_allowed_roots: Vec::new(),
            judge_model: None,
            judge_dedup_window_secs: default_judge_dedup_window_secs(),
            judge_dedup_max_entries: default_judge_dedup_max_entries(),
            sentinel: SentinelConfig::default(),
            write_gate_judge: SentinelConfig::default(),
            deterministic_judge_fallback: default_deterministic_judge_fallback(),
            injection_classifier_mode: default_injection_classifier_mode(),
            injection_classifier_threshold: default_injection_classifier_threshold(),
            panel_session: PanelSessionConfig::default(),
            guardian_cedar: GuardianCedarConfig::default(),
        }
    }
}

/// Open a SQLite connection with optional SQLCipher encryption.
/// When [security] encrypt_at_rest = true (default), the encryption key is
/// resolved via: TYLLUAN_DB_KEY env var > .tylluan-db-key file > auto-generate.
///
/// Encryption requires the `encryption` Cargo feature:
///   cargo build --features encryption
///
/// Security note: uses PRAGMA hexkey (not PRAGMA key) — hexkey only accepts
/// [0-9a-f] so string interpolation cannot produce SQL injection.
/// The key is applied BEFORE any other PRAGMA to avoid reading an encrypted
/// DB with WAL mode before it is unlocked.
/// D226: ¿el `.tylluan-token` del cwd queda fuera de sitio? Devuelve el aviso, o `None`.
pub fn aviso_token_en_cwd(
    cwd: &std::path::Path,
    data_dir: &std::path::Path,
    config_dir: Option<&std::path::Path>,
) -> Option<String> {
    if let Some(cd) = config_dir
        && mismo_sitio(cwd, cd)
    {
        return None;
    }
    let abs_data = if data_dir.is_absolute() {
        data_dir.to_path_buf()
    } else {
        cwd.join(data_dir)
    };
    if abs_data.starts_with(cwd) {
        return None;
    }
    Some(format!(
        "El token maestro se escribe en {}/.tylluan-token (cwd del proceso), que no es el directorio del config ni el DATA_DIR ({}). Arranca el kernel desde el directorio de la instalacion para que el token quede donde lo buscan el CLI y los backups.",
        cwd.display(),
        abs_data.display()
    ))
}

fn mismo_sitio(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| {
        p.components()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    norm(a) == norm(b)
}
/// T-DSH-168: directorio de datos efectivo del kernel.
/// `TYLLUAN_DATA_DIR` manda; sin el, el historico `./data`.
pub fn data_dir() -> std::path::PathBuf {
    std::env::var("TYLLUAN_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("./data"))
}

/// T-DSH-168: ruta de un fichero de datos bajo el DATA_DIR efectivo.
/// Evita que journal/contracts/peers/dispatch/task_context se escriban en
/// `./data` fijo y queden fuera del backup de una instancia con DATA_DIR propio.
pub fn data_file(name: &str) -> std::path::PathBuf {
    data_dir().join(name)
}

/// D-159 (F2): nombre de la variable con la que el kernel exporta la carpeta de
/// modelos a cada guild. Un solo nombre, usado por el kernel y por los guilds.
pub const MODELS_DIR_ENV: &str = "TYLLUAN_MODELS_DIR";

/// D-159 (F2): carpeta de modelos compartida, **siempre absoluta**.
///
/// Los guilds resolvían `models/` relativo a su cwd; un kernel lanzado desde otra
/// carpeta cambiaba de modelos (o los perdía) sin avisar. El kernel exporta esta
/// ruta como [`MODELS_DIR_ENV`] al lanzar cada guild, así que todos miran la
/// MISMA carpeta: `vision`, `llama_backend`, lo que venga.
///
/// Orden: `TYLLUAN_MODELS_DIR` (si el operador la fija) > `<cwd>/models`.
pub fn models_dir_absolute() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os(MODELS_DIR_ENV) {
        let configured = std::path::PathBuf::from(dir);
        if !configured.as_os_str().is_empty() {
            return absolutize(configured);
        }
    }
    absolutize(std::path::PathBuf::from("models"))
}

fn absolutize(path: std::path::PathBuf) -> std::path::PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(&path))
        .unwrap_or(path)
}

/// T4120: nombre de la variable con la que el kernel exporta la ruta ABSOLUTA
/// del modelo de visión (`[vision] model_path`) a cada guild. El guild de visión
/// la lee (`guilds/core/vision.py`); hasta T4120 nadie la escribía, así que la
/// clave `[vision] model_path` solo servía para reportar en `/api/v1/models`.
pub const VISION_MODEL_DIR_ENV: &str = "TYLLUAN_VISION_MODEL_DIR";

/// T4120: resuelve `[vision] model_path` a ruta absoluta.
///
/// - ruta absoluta: se respeta tal cual.
/// - relativa que empieza por `models/`: se resuelve contra
///   [`models_dir_absolute`] (la misma carpeta que se exporta a los guilds), para
///   que un `TYLLUAN_MODELS_DIR` del operador no desincronice visión del inventario.
/// - cualquier otra relativa: contra el cwd, igual que [`models_dir_absolute`].
pub fn vision_model_dir_absolute_from(model_path: &str) -> std::path::PathBuf {
    let raw = std::path::PathBuf::from(model_path);
    if raw.is_absolute() {
        return raw;
    }
    if let Ok(rest) = raw.strip_prefix("models") {
        return models_dir_absolute().join(rest);
    }
    absolutize(raw)
}

/// T4120: `[vision] model_path` de la config viva (vacía o ilegible => default).
pub fn configured_vision_model_path() -> String {
    TylluanConfig::load_cached()
        .ok()
        .and_then(|cfg| cfg.try_read().ok().map(|c| c.vision.model_path.clone()))
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(default_vision_model_path)
}

/// T4124: valor NO vacío que el operador tenga fijado en `TYLLUAN_VISION_MODEL_DIR`
/// en el entorno del kernel. `vision.py` lo trata como ruta explícita de máxima
/// prioridad, así que el kernel no debe pisarlo con `[vision] model_path`.
fn operator_vision_model_dir() -> Option<String> {
    std::env::var(VISION_MODEL_DIR_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Construye el entorno de lanzamiento con una anulación de operador explícita.
///
/// Separado de `std::env` a propósito: permite testear la prioridad T4124
/// (el valor del operador gana) sin tocar variables del proceso de test.
/// D230 (T4793): nombre de la variable con la que el kernel se identifica ante sus
/// guilds. `guilds/core/coloquio.py` ya la respeta (`KERNEL_BASE`); hasta ahora NADIE
/// se la inyectaba y el guild caia a `data/active_port.json` o a **47004**, el puerto
/// canonico de produccion: un kernel de prueba con `DATA_DIR` propio escribia en
/// produccion (incidente del 2026-11-20, 6 mensajes).
pub const KERNEL_BASE_ENV: &str = "KERNEL_BASE";

/// D230: URL base del kernel para los guilds. `0.0.0.0`/`::` se traducen a loopback
/// (un guild vive en la misma maquina: escuchar en todas las interfaces no significa
/// que haya que conectar por ellas) y las IPv6 se entrecomillan en la URL.
pub fn kernel_base_url(host: &str, port: u16) -> String {
    let h = match host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        otra => otra,
    };
    if h.contains(':') && !h.starts_with('[') {
        format!("http://[{h}]:{port}")
    } else {
        format!("http://{h}:{port}")
    }
}

/// D230 v3 (T4802): base del kernel capturada **cuando se bindea el puerto real**
/// (no el configurado: con `port_retry_secs` puede ser otro). Es la fuente que no
/// puede fallar por contencion del lock, y la que cierra el fail-open H-HER-D-05.
/// D230 v4 (T4804): `RwLock` y no `OnceLock`, porque la base se fija **dos** veces: una
/// temprano con el puerto del config (para que ningun guild pueda caer al aborto antes de
/// que el HTTP bindee) y otra al bindear, con el puerto REAL (que puede diferir si hubo
/// retry). Con `OnceLock` la primera ganaba y la segunda se perdia.
static KERNEL_BASE_RUNTIME: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// D230 v3/v4: la llama main al cargar el config (puerto declarado) y el transporte HTTP en
/// cuanto conoce el puerto bound (que manda). Nunca deja la fuente vacia.
pub fn set_kernel_base_runtime(base: impl Into<String>) {
    let base = base.into();
    if base.trim().is_empty() {
        return;
    }
    if let Ok(mut slot) = KERNEL_BASE_RUNTIME.write() {
        *slot = Some(base);
    }
}

/// D230 v4: la base capturada, si ya hay alguna.
pub fn kernel_base_runtime() -> Option<String> {
    KERNEL_BASE_RUNTIME
        .read()
        .ok()
        .and_then(|slot| slot.clone())
}

/// D230 v3: prioridad explicita y testeable. Operador > config > runtime.
/// `None` solo si las tres fuentes faltan; el llamador **debe abortar** el spawn
/// (nunca omitir la variable: el guild caeria a `active_port.json` o a 47004).
pub fn kernel_base_de_fuentes(
    operador: Option<String>,
    config: Option<String>,
    runtime: Option<String>,
) -> Option<String> {
    [operador, config, runtime]
        .into_iter()
        .flatten()
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty())
}

/// D230: base que hay que inyectar. Si el operador ya fijo `KERNEL_BASE`, manda la
/// suya; si no, la del config; si el config esta bloqueado (un `POST /config/edit`
/// sujetando el escritor justo al arrancar un guild), la capturada al bindear.
pub fn kernel_base_para_guilds() -> Option<String> {
    let operador = std::env::var(KERNEL_BASE_ENV).ok();
    let config = TylluanConfig::load_cached().ok().and_then(|cfg| {
        cfg.try_read()
            .ok()
            .map(|guard| kernel_base_url(&guard.nexus.host, guard.nexus.port))
    });
    let runtime = kernel_base_runtime();
    kernel_base_de_fuentes(operador, config, runtime)
}
pub fn guild_launcher_env_with_operator_override(
    vision_model_path: &str,
    operator_vision_dir: Option<&str>,
) -> Vec<(String, String)> {
    let vision = match operator_vision_dir.map(str::trim).filter(|v| !v.is_empty()) {
        Some(explicit) => explicit.to_string(),
        None => vision_model_dir_absolute_from(vision_model_path)
            .to_string_lossy()
            .to_string(),
    };
    vec![
        (
            MODELS_DIR_ENV.to_string(),
            models_dir_absolute().to_string_lossy().to_string(),
        ),
        (VISION_MODEL_DIR_ENV.to_string(), vision),
    ]
}

/// D-159 (F2) + T4120/T4124: variables de entorno que el kernel inyecta al lanzar
/// CUALQUIER guild. Las dos rutas son absolutas para no depender del cwd del
/// proceso hijo; `TYLLUAN_VISION_MODEL_DIR` es la que consume el guild de visión.
/// Si el operador ya la fijó en el entorno del kernel, se respeta (no se pisa).
pub fn guild_launcher_env(vision_model_path: &str) -> Vec<(String, String)> {
    let mut env = guild_launcher_env_with_operator_override(
        vision_model_path,
        operator_vision_model_dir().as_deref(),
    );
    // D230 (T4793): el guild tiene que saber A QUE kernel pertenece. Sin esto cae a
    // `data/active_port.json` o a 47004 y un kernel de prueba escribe en produccion.
    if let Some(base) = kernel_base_para_guilds() {
        env.push((KERNEL_BASE_ENV.to_string(), base));
    }
    env
}

/// D6: ¿pide la configuración cifrado en reposo? Fail-closed: si la
/// configuración no se puede leer, es error, no un "no" silencioso — quien
/// copia bases (backup automático) debe saber si está obligado a cifrar.
pub async fn encrypt_at_rest_requested() -> anyhow::Result<bool> {
    let cfg_lock = TylluanConfig::load_cached()
        .map_err(|e| anyhow::anyhow!("no se pudo leer la configuración para saber si se pide cifrado: {e}"))?;
    // Esperar al lector en vez de fallar el ciclo entero por una recarga
    // de configuración en curso (el escritor la suelta enseguida); lo que
    // nunca se hace es asumir "no" sin haber leído el valor real.
    let cfg = cfg_lock.read().await;
    Ok(cfg.security.encrypt_at_rest)
}

pub fn open_db(path: &std::path::Path) -> anyhow::Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(path)?;

    // Encryption key MUST be the very first operation on the connection.
    // Applying PRAGMA journal_mode=WAL before the key would fail on an
    // already-encrypted database.
    if let Ok(cfg_lock) = TylluanConfig::load_cached()
        && let Ok(cfg) = cfg_lock.try_read()
            && cfg.security.encrypt_at_rest {
                let data_dir = path.parent().unwrap_or(Path::new("."));
                let key_hex = ensure_db_key(data_dir)?;

                #[cfg(feature = "encryption")]
                {
                    conn.pragma_update(None, "hexkey", &key_hex)?;
                    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
                        .map_err(|_| anyhow::anyhow!(
                            "Encryption key rejected for {}: wrong key or \
                             database was not encrypted with SQLCipher",
                            path.display()
                        ))?;
                    tracing::info!("🔒 SQLCipher encryption active: {}", path.display());
                }
                #[cfg(not(feature = "encryption"))]
                {
                    // P0 seguridad pasiva: fail-closed. Pedir cifrado y seguir
                    // en claro es peor que no arrancar: el operador cree que
                    // sus bases están cifradas y no lo están.
                    let _ = key_hex;
                    return Err(anyhow::anyhow!(
                        "encrypt_at_rest=true pero este binario no se compiló con soporte de cifrado; \
                         se rechaza abrir {} en claro. Recompila con: cargo build --features encryption, \
                         o pon [security] encrypt_at_rest = false asumiendo bases sin cifrar",
                        path.display()
                    ));
                }
            }

    // M21-P1: cache_size/mmap_size/synchronous tuning applied here so every
    // caller of open_db() benefits uniformly (15+ call sites: jobs, mailbox,
    // agent_profiles, curriculum, federation peers, coloquio, registry,
    // contracts, journal, audit log) instead of only the two DBs (hybrid.rs,
    // silva/schema.rs) that happened to add the same PRAGMAs manually after
    // their own open_db() call. Setting these PRAGMAs twice on those two is
    // harmless (idempotent) -- left as-is rather than touched, to avoid
    // colliding with concurrent M21-P0 work on the same files.
    //
    // T-DSH-81: `PRAGMA journal_mode=WAL` NO va en este batch. En un fichero
    // nuevo, dos aperturas concurrentes chocan y la que pierde recibe
    // SQLITE_BUSY/LOCKED **inmediato** en ese PRAGMA (el busy_timeout no cubre
    // ese camino): la apertura fallaba y las escrituras best-effort (la
    // auditoría de mb7/t15) se perdían. Ahora se consulta el modo actual, solo
    // se cambia si no es ya WAL, y el cambio se reintenta.
    conn.execute_batch(
        // D-51: busy_timeout ANTES de journal_mode. En un fichero nuevo, el
        // cambio a WAL puede devolver "database is locked" si otra conexión
        // está abriendo la BD; sin el busy_timeout ya armado no espera. No se
        // cambia ningún valor, solo el orden.
        "PRAGMA busy_timeout=5000; \
         PRAGMA synchronous=NORMAL; \
         PRAGMA cache_size=-65536; \
         PRAGMA mmap_size=268435456;"
    )?;
    enable_wal_best_effort(&conn, Some(path));
    Ok(conn)
}

/// T-DSH-81: activa WAL solo si la conexión no está ya en WAL, y hace
/// best-effort ante la carrera de apertura concurrente de un fichero nuevo:
/// hasta 5 intentos con 20 ms de backoff; si sigue bloqueado, avisa y continúa
/// en el modo actual (no devuelve error: la firma y el contrato de `open_db`
/// no cambian).
///
/// T-DSH-94: `path` es opcional para que otros llamadores que no conocen la
/// ruta (p. ej. `SilvaDB::init_schema`, que solo tiene la conexión) puedan
/// reutilizar el mismo comportamiento best-effort en vez de un `?` que aborta
/// el arranque del esquema cuando WAL está bloqueado.
pub(crate) fn enable_wal_best_effort(conn: &rusqlite::Connection, path: Option<&std::path::Path>) {
    let path_label = path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unknown>".to_string());
    let current_mode: String = match conn.query_row("PRAGMA journal_mode", [], |row| row.get(0)) {
        Ok(mode) => mode,
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path_label,
                "open_db: no se pudo consultar journal_mode; se intenta WAL igualmente"
            );
            String::new()
        }
    };
    if current_mode.eq_ignore_ascii_case("wal") {
        return;
    }
    for attempt in 1..=5u32 {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
            Ok(_) => return,
            Err(rusqlite::Error::SqliteFailure(err, _))
                if matches!(
                    err.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    path = %path_label,
                    "open_db: no se pudo cambiar a WAL; se continua en el modo actual"
                );
                return;
            }
        }
    }
    tracing::warn!(
        path = %path_label,
        "open_db: WAL sigue bloqueado tras 5 reintentos; se continua en el modo actual (no fatal)"
    );
}

// Resolve the DB encryption key with priority:
// 1. `TYLLUAN_DB_KEY` env var (64-char hex) — explicit operator override, e.g. injected
//    from a vault/secrets manager in server/Docker deployments.
// 2. OS keychain (Windows Credential Manager / macOS Keychain / Linux Secret Service).
//    The key never touches the data directory — it is tied to the OS user account,
//    so copying the DB file or the data directory alone does not leak the key.
// 3. File-based fallback (`.tylluan-db-key`, derived with Argon2id) — ONLY used when
//    no keychain backend is available (e.g. headless Linux/Docker without a Secret
//    Service daemon). This mode does NOT protect against filesystem/disk access —
//    the seed lives next to the encrypted DB. Operators on server/Docker profiles
//    should set `TYLLUAN_DB_KEY` explicitly for real at-rest protection.

/// Quick check for DBus availability on Linux (fails fast in Docker/headless).
/// Prevents keyring from hanging for ~25s on zbus connection timeout.
pub(crate) fn dbus_is_available() -> bool {
    // Session bus: $XDG_RUNTIME_DIR/bus  (e.g. /run/user/1000/bus)
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        let session_bus = std::path::Path::new(&runtime).join("bus");
        if session_bus.exists() {
            return true;
        }
    }
    // System bus: /run/dbus/system_bus_socket
    if std::path::Path::new("/run/dbus/system_bus_socket").exists() {
        return true;
    }
    // Explicit env var override
    if std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok() {
        return true;
    }
    false
}

/// D-104: clave de la base en hex, para que la boveda de secretos derive su propia
/// clave de contenido con separacion de dominio. Misma resolucion que `open_db`
/// (TYLLUAN_DB_KEY > keychain > fichero), sin duplicar la logica.
pub fn db_key_hex(data_dir: &Path) -> anyhow::Result<String> {
    ensure_db_key(data_dir)
}

fn ensure_db_key(data_dir: &Path) -> anyhow::Result<String> {
    if let Ok(key_hex) = std::env::var("TYLLUAN_DB_KEY") {
        if key_hex.chars().all(|c| c.is_ascii_hexdigit()) && key_hex.len() == 64 {
            return Ok(key_hex);
        }
        anyhow::bail!(
            "TYLLUAN_DB_KEY must be a 64-character hex string \
             (generate with: openssl rand -hex 32)"
        );
    }

    // On Linux, detect DBus presence EARLY to avoid a ~25s zbus timeout
    // inside keyring::get_password() when no DBus daemon is running
    // (common in Docker / headless CI environments).
    if cfg!(target_os = "linux") && !dbus_is_available() {
        tracing::warn!("No DBus detected on Linux — skipping OS keychain. \
             File-based key fallback does NOT protect against filesystem access. \
             Set TYLLUAN_DB_KEY explicitly for real at-rest protection.");
        return file_based_key_fallback(data_dir);
    }

    let account = data_dir.to_string_lossy().to_string();
    match keyring::Entry::new("tylluan-nexus-db", &account) {
        Ok(entry) => match entry.get_password() {
            Ok(key_hex) if key_hex.chars().all(|c| c.is_ascii_hexdigit()) && key_hex.len() == 64 => {
                tracing::info!("🔒 DB encryption key loaded from OS keychain");
                return Ok(key_hex);
            }
            Ok(_) => {
                tracing::warn!("OS keychain entry for tylluan-nexus-db is corrupt — regenerating");
            }
            Err(keyring::Error::NoEntry) => {
                let mut raw = [0u8; 32];
                OsRng.fill_bytes(&mut raw);
                let key_hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
                match entry.set_password(&key_hex) {
                    Ok(()) => {
                        tracing::info!("🔑 Generated DB encryption key, stored in OS keychain (never written to disk)");
                        return Ok(key_hex);
                    }
                    Err(e) => {
                        tracing::warn!("Could not store key in OS keychain ({e}) — falling back to file-based key. \
                             This does NOT protect against filesystem/disk access. \
                             Set TYLLUAN_DB_KEY explicitly for real at-rest protection.");
                    }
                }
            }
            Err(e) => {
                tracing::warn!("OS keychain unavailable ({e}) — falling back to file-based key. \
                     This does NOT protect against filesystem/disk access. \
                     Set TYLLUAN_DB_KEY explicitly for real at-rest protection.");
            }
        },
        Err(e) => {
            tracing::warn!("OS keychain unavailable ({e}) — falling back to file-based key. \
                 This does NOT protect against filesystem/disk access. \
                 Set TYLLUAN_DB_KEY explicitly for real at-rest protection.");
        }
    }

    file_based_key_fallback(data_dir)
}

/// Last-resort key storage for environments without an OS keychain (headless
/// Linux/Docker without Secret Service). The seed sits next to the encrypted
/// DB, so this does NOT protect against an attacker with filesystem access —
/// it only guards against e.g. accidentally syncing just the `.db` file
/// without its sibling key file.
fn file_based_key_fallback(data_dir: &Path) -> anyhow::Result<String> {
    let key_path = data_dir.join(".tylluan-db-key");

    if key_path.exists() {
        let seed = fs::read(&key_path)
            .map_err(|e| anyhow::anyhow!("Cannot read {}: {}", key_path.display(), e))?;
        if seed.len() != 32 {
            anyhow::bail!(
                "{} must be exactly 32 bytes (got {}). Delete it to auto-regenerate.",
                key_path.display(),
                seed.len()
            );
        }
        return derive_key_argon2(&seed, data_dir);
    }

    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    // D5013 (AH01-R1, T5275): de esta semilla sale, vía `derive_key_argon2`, la clave de
    // **todas** las bases cifradas, y nacia con `fs::write` pelado — en Windows con la ACL
    // heredada del padre (`Usuarios autentificados` puede leerla y sobrescribirla) y en Unix
    // con el modo por defecto. Se escribe ya cerrada y, si es NUEVA, se le corta la herencia.
    // Una `.tylluan-db-key` que ya existe no se toca: la rama de lectura de arriba no cambia.
    let nueva = !key_path.exists();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        // `mode` solo aplica al crear; es justo el caso de aquí (no existía).
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&key_path)
            .map_err(|e| anyhow::anyhow!("Cannot write {}: {}", key_path.display(), e))?;
        f.write_all(&seed)
            .map_err(|e| anyhow::anyhow!("Cannot write {}: {}", key_path.display(), e))?;
    }
    #[cfg(not(unix))]
    fs::write(&key_path, seed)
        .map_err(|e| anyhow::anyhow!("Cannot write {}: {}", key_path.display(), e))?;
    if nueva {
        harden_new_secret(&key_path);
    }
    tracing::info!("🔑 Generated file-based DB encryption key at {} (no keychain available)", key_path.display());

    derive_key_argon2(&seed, data_dir)
}

/// Derive a 64-char hex SQLCipher key from a 32-byte seed using Argon2id.
/// Uses SHA-256(seed + data_dir) as the deterministic salt (16 bytes).
fn derive_key_argon2(seed: &[u8], data_dir: &Path) -> anyhow::Result<String> {
    let mut hasher = sha2::Sha256::new();
    hasher.update(seed);
    hasher.update(data_dir.to_string_lossy().as_bytes());
    let hash = hasher.finalize();

    let mut salt = [0u8; 16];
    salt.copy_from_slice(&hash[..16]);

    let argon2 = argon2::Argon2::default();
    let mut key = [0u8; 32];
    argon2
        .hash_password_into(seed, &salt, &mut key)
        .map_err(|e| anyhow::anyhow!("Argon2id key derivation failed: {e}"))?;

    Ok(key.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum SandboxProfile {
    /// Full isolation: Docker for all guilds, process_execution=false,
    /// network=none, filesystem=read-only workspace.
    Strict,
    /// Moderate isolation: Docker for bash/code only, enforcement per
    /// declared capabilities, network/filesystem per guild declaration.
    /// This is the DEFAULT — backward compatible with pre-M30-P1 behavior.
    #[default]
    Balanced,
    /// No isolation: no Docker, process_execution allowed, full network
    /// and filesystem access. Advisory-only capability declarations.
    Permissive,
}

impl SandboxProfile {
    pub fn is_strict(&self) -> bool { matches!(self, SandboxProfile::Strict) }
    pub fn is_balanced(&self) -> bool { matches!(self, SandboxProfile::Balanced) }
    pub fn is_permissive(&self) -> bool { matches!(self, SandboxProfile::Permissive) }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub profile: SandboxProfile,
    /// Per-guild overrides (level 2 in cascade).
    /// Example: `{ "bash": "strict" }` overrides the global profile for the bash guild.
    /// Stored in TOML under `[security.sandbox.guild_overrides]`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub guild_overrides: HashMap<String, SandboxProfile>,
    #[serde(default = "default_sandbox_image")]
    pub image: String,
    #[serde(default = "default_sandbox_memory")]
    pub memory: String,
    #[serde(default)]
    pub network: bool,
    #[serde(default = "default_sandbox_timeout_secs")]
    pub timeout_secs: u64,
    /// Motor de contenedores y sus argumentos fijos.
    /// Por defecto `["docker"]`. Ejemplo Windows (Docker Engine sobre WSL,
    /// sin Docker Desktop): `["wsl.exe", "--distribution", "tylluan-sandbox",
    /// "--user", "root", "--exec", "docker"]`.
    #[serde(default = "default_sandbox_docker_command")]
    pub docker_command: Vec<String>,
    /// Usuario dentro del contenedor. Vacío = sin `--user`.
    #[serde(default = "default_sandbox_user")]
    pub user: String,
    /// CPUs asignadas al contenedor.
    #[serde(default = "default_sandbox_cpus")]
    pub cpus: String,
    /// Límite de procesos (PIDs) dentro del contenedor.
    #[serde(default = "default_sandbox_pids_limit")]
    pub pids_limit: u64,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            profile: SandboxProfile::default(),
            guild_overrides: HashMap::new(),
            image: default_sandbox_image(),
            memory: default_sandbox_memory(),
            network: false,
            timeout_secs: default_sandbox_timeout_secs(),
            docker_command: default_sandbox_docker_command(),
            user: default_sandbox_user(),
            cpus: default_sandbox_cpus(),
            pids_limit: default_sandbox_pids_limit(),
        }
    }
}

/// U-HUB-PRUEBA (ronda2) — `[security.external_mcp]`: palanca del
/// operador sobre el enrutado a servidores MCP externos. Anti-jaula:
/// la precedencia no es una imposicion del kernel, es decision del
/// operador con su interruptor en lenguaje llano.
///
/// | `explicit_precedence` | Default | Efecto |
/// |---|---|---|
/// | `true` | si | Si el intent nombra un servidor MCP externo activo («craft busca notas»), va a ese servidor antes de probar el guild interno: nombrar el servidor es la decision de quien pide. |
/// | `false` | | El guild interno se prueba primero, como antes de la ronda1; el servidor externo nombrado solo corre si el matcher interno no encuentra guild. |
///
/// Sin la clave (configs existentes) vale `true`: el comportamiento
/// de la ronda1 no cambia para quien no toque nada.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalMcpSecurityConfig {
    pub explicit_precedence: bool,
}

impl Default for ExternalMcpSecurityConfig {
    fn default() -> Self {
        Self { explicit_precedence: true }
    }
}

/// D-96 (ADR-023 P-4): declarative allow-list of external MCP servers per agent.
///
/// **Disabled by default on purpose**: production already talks to external
/// servers, and turning a deny-by-default matrix on without the operator
/// declaring the agents would silently cut them off.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalAclConfig {
    /// Explicit operator switch. When false, every agent may use every active
    /// external server (the behaviour before D-96).
    #[serde(default)]
    pub enabled: bool,
    /// `agent_id -> allowed server names`. `"*"` inside the list means "any
    /// server"; the key `"*"` means "any agent". Nothing else is allowed.
    #[serde(default)]
    pub agents: HashMap<String, Vec<String>>,
}

fn external_acl_list_allows(list: &[String], server: &str) -> bool {
    list.iter().any(|s| s == server || s == "*")
}

impl ExternalAclConfig {
    /// Deny-by-default when enabled: an agent (or server) that is not declared
    /// does not get through.
    pub fn allows(&self, agent_id: Option<&str>, server: &str) -> bool {
        if !self.enabled {
            return true;
        }
        let agent = agent_id.map(str::trim).filter(|a| !a.is_empty());
        match agent {
            Some(agent) => {
                self.agents
                    .get(agent)
                    .is_some_and(|list| external_acl_list_allows(list, server))
                    || self
                        .agents
                        .get("*")
                        .is_some_and(|list| external_acl_list_allows(list, server))
            }
            None => self
                .agents
                .get("anonymous")
                .is_some_and(|list| external_acl_list_allows(list, server)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AclConfig {
    #[serde(default = "default_acl_default_role")]
    pub default_role: String,
    #[serde(default)]
    pub roles: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub tokens: HashMap<String, String>,
    /// M31-P1: Optional binding of bearer tokens to a fixed agent_id.
    /// When set, requests using this token MUST supply the matching agent_id
    /// in tool call arguments; cross-agent impersonation is denied.
    #[serde(default)]
    pub token_agent_bindings: HashMap<String, String>,
    /// H-01: confiar en la cabecera `X-Agent-Id` (controlada por el cliente)
    /// para resolver el rol de una credencial SIN binding contra
    /// `.tylluan/agents.toml`. Apagado por defecto: la identidad y el rol
    /// salen de la credencial (mapeo en `tokens` o `token_agent_bindings`),
    /// nunca de una cabecera. Solo tiene sentido para la flota interna que
    /// comparte una credencial genérica (p. ej. el JWT OAuth `scope=mcp` con
    /// `X-Agent-Id: oauth-reader`, D-71) y aun activado JAMÁS concede
    /// `admin` ni un rol con `*` por esa vía (ver
    /// `transport::http::auth::resolve_acl_role_inner`).
    #[serde(default)]
    pub trust_agent_id_header: bool,
    /// M31-P1: Per-agent_id permission rules, keyed by agent_id.
    /// scope: "read-only", "read-write", or "admin"
    /// denied_tools: tools this agent cannot call (by name, e.g. "tylluan_graph")
    /// memory_isolation: if true, tylluan_recall only returns this agent's own episodes
    #[serde(default)]
    pub agent_permissions: HashMap<String, AgentPermission>,
    /// Pentest A-07: rol ACL por guild para su credencial interna.
    /// Sin entrada, la guild usa `default_role` CAPADO a writer (nunca
    /// admin ni `*`): una guild comprometida no hereda la flota entera
    /// porque el operador dejara `default_role = "admin"`.
    #[serde(default)]
    pub guild_roles: HashMap<String, String>,
    /// Pentest A-07: rutas REST extra que una guild puede alcanzar con
    /// su credencial, además de la allowlist mínima integrada. Formato:
    /// `"/api/v1/prefijo"` (cualquier método) o `"POST /api/v1/prefijo"`.
    #[serde(default)]
    pub guild_route_scopes: HashMap<String, Vec<String>>,
}

impl Default for AclConfig {
    fn default() -> Self {
        Self {
            default_role: default_acl_default_role(),
            roles: HashMap::new(),
            tokens: HashMap::new(),
            token_agent_bindings: HashMap::new(),
            trust_agent_id_header: false,
            agent_permissions: HashMap::new(),
            guild_roles: HashMap::new(),
            guild_route_scopes: HashMap::new(),
        }
    }
}

/// `security.bash` — configuración del guild bash.
/// Permite al operador habilitar intérpretes interactivos en el entorno del guild.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BashConfig {
    /// Habilita intérpretes interactivos (python, node, etc.) en el guild bash.
    /// Inyecta `TYLLUAN_BASH_ALLOW_INTERPRETERS=1` en el entorno del guild.
    /// Compatible con variable de entorno existente (OR lógico).
    /// Default: false (intérpretes desactivados por seguridad).
    pub allow_interpreters: bool,
}

/// M31-P1: Per-agent permission rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentPermission {
    #[serde(default = "default_agent_scope")]
    pub scope: String,
    #[serde(default)]
    pub denied_tools: Vec<String>,
    #[serde(default)]
    pub memory_isolation: bool,
}

fn default_agent_scope() -> String {
    "read-write".to_string()
}

/// NOD-A: true when `[security.sandbox] enabled = true` in the cached config.
/// Lets callers tell "sandbox off" (guilds run on the host, as before) from
/// "sandbox on but invalid" (fail-closed: the guild does not start).
pub fn sandbox_enabled() -> bool {
    TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.security.sandbox.enabled))
        .unwrap_or(false)
}

/// U-PANEL-PERMISOS-OPE: true when `[security.bash] allow_interpreters = true`
/// in the cached config. Used by guild_process.rs to inject
/// TYLLUAN_BASH_ALLOW_INTERPRETERS=1 into the bash guild environment.
pub fn security_bash_allow_interpreters_enabled() -> bool {
    TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.security.bash.allow_interpreters))
        .unwrap_or(false)
}

/// Pure function: returns the env var to inject for bash interpreters.
///
/// Returns `Some((key, value))` when:
/// - guild == "bash" AND allow == true (injects TYLLUAN_BASH_ALLOW_INTERPRETERS=1)
///
/// Returns `None` otherwise (other guilds, or interpreters disabled).
///
/// This enables testable mutation: removing the condition should cause the test
/// to fail (bash+true must return Some).
pub fn bash_interpreters_env(guild: &str, allow: bool) -> Option<(String, String)> {
    if guild == "bash" && allow {
        Some(("TYLLUAN_BASH_ALLOW_INTERPRETERS".to_string(), "1".to_string()))
    } else {
        None
    }
}

/// Load sandbox config from global cache if enabled.
///
/// Si el sandbox está habilitado pero `docker_command` no valida
/// (ver `crate::registry::sandbox_args::validate_docker_command`), se
/// registra un error claro y se devuelve `None`: el guild **no** se arranca
/// en sandbox ni cae en silencio al host.
pub fn load_sandbox_config() -> Option<SandboxConfig> {
    if let Ok(cached) = TylluanConfig::load_cached()
        && let Ok(cfg) = cached.try_read()
        && cfg.security.sandbox.enabled {
            if let Err(e) = crate::registry::sandbox_args::validate_docker_command(&cfg.security.sandbox.docker_command)
            {
                error!("❌ Sandbox habilitado pero docker_command no es válido: {e}; el guild no se arranca en sandbox ni se ejecuta en el host en silencio");
                return None;
            }
            return Some(cfg.security.sandbox.clone());
        }
    None
}

/// Load the active sandbox profile, or default if sandbox is disabled.
pub fn load_sandbox_profile() -> SandboxProfile {
    if let Ok(cached) = TylluanConfig::load_cached()
        && let Ok(cfg) = cached.try_read()
            && cfg.security.sandbox.enabled {
                return cfg.security.sandbox.profile;
            }
    SandboxProfile::Balanced
}

// ─── M30-P2: Hierarchical profile override (session > guild > global) ───

/// In-memory session-level profile overrides, keyed by agent_id.
/// NOT persisted — lives only while the kernel runs.
static SESSION_OVERRIDES: OnceLock<RwLock<HashMap<String, SandboxProfile>>> = OnceLock::new();

fn session_overrides() -> &'static RwLock<HashMap<String, SandboxProfile>> {
    SESSION_OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Set a session-level override for a given agent_id.
pub async fn set_session_override(agent_id: &str, profile: SandboxProfile) {
    session_overrides().write().await.insert(agent_id.to_string(), profile);
}

/// Remove a session-level override for a given agent_id.
pub async fn clear_session_override(agent_id: &str) {
    session_overrides().write().await.remove(agent_id);
}

/// Load the effective guild-level override from TOML config.
fn load_guild_override(guild_name: &str) -> Option<SandboxProfile> {
    if let Ok(cached) = TylluanConfig::load_cached()
        && let Ok(cfg) = cached.try_read()
            && cfg.security.sandbox.enabled {
                let o = cfg.security.sandbox.guild_overrides.get(guild_name).copied();
                if o.is_some() {
                    return o;
                }
            }
    None
}

/// Resolve the effective sandbox profile using the hierarchical cascade:
///   session (agent_id) > guild > global
///
/// Returns `(SandboxProfile, origin)` where origin is one of
/// `"session"`, `"guild"`, or `"global"`.
///
/// ## Asymmetry (documented):
/// Session-level overrides only affect enforcement (check_capabilities)
/// and dry-run classification. They do NOT affect Docker spawn decisions —
/// a guild is launched once per kernel start, not per-agent, so the guild
/// and global levels are the only ones that can decide Docker isolation.
pub async fn resolve_effective_profile(guild_name: &str, agent_id: &str) -> (SandboxProfile, &'static str) {
    // 1. Session override (highest precedence)
    {
        let overrides = session_overrides().read().await;
        if let Some(profile) = overrides.get(agent_id) {
            return (*profile, "session");
        }
    }

    // 2. Guild override
    if let Some(profile) = load_guild_override(guild_name) {
        return (profile, "guild");
    }

    // 3. Global default
    let global = load_sandbox_profile();
    (global, "global")
}

/// Load the effective Docker-scope profile for a guild.
/// Session overrides are intentionally excluded — Docker isolation is a
/// per-guild concern, not per-agent. See `resolve_effective_profile` docs.
pub async fn resolve_docker_profile(guild_name: &str) -> (SandboxProfile, &'static str) {
    // 1. Guild override
    if let Some(profile) = load_guild_override(guild_name) {
        return (profile, "guild");
    }

    // 2. Global default
    let global = load_sandbox_profile();
    (global, "global")
}

/// Persist a guild override to `permissive` in tylluan.toml via targeted edit.
/// Used by the grant engine (M30-P3) when a user chooses "always_for_guild".
/// Returns an error message string on failure, Ok(()) on success.
pub async fn persist_guild_override(guild_name: &str) -> Result<(), String> {
    let config_path = TylluanConfig::find_config_file()
        .unwrap_or_else(|| std::path::PathBuf::from("tylluan.toml"));
    // S02: el candado cubre leer + modificar + escribir (H-DEEP-AP-12).
    let candado = begin_config_write(&config_path);
    let raw = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("cannot read config: {e}"))?;

    let guild_key = format!("guild_overrides.\"{}\"", guild_name.trim());
    let target_line = format!("{guild_key} = \"permissive\"");

    let mut in_guild_overrides = false;
    let mut replaced = false;
    let mut saw_sandbox_section = false;
    let mut saw_guild_overrides = false;

    let new_raw: String = raw.lines().map(|l| {
        let trimmed = l.trim_start();
        if trimmed.starts_with('[') {
            in_guild_overrides = trimmed.starts_with("[security.sandbox.guild_overrides]");
            if trimmed.starts_with("[security.sandbox]") { saw_sandbox_section = true; }
            if trimmed.starts_with("[security.sandbox.guild_overrides]") { saw_guild_overrides = true; }
        } else if in_guild_overrides && !replaced
            && trimmed.starts_with(&format!("\"{}\"", guild_name.trim()))
            && trimmed.contains('=')
        {
            replaced = true;
            return format!("{guild_key} = \"permissive\"");
        }
        l.to_string()
    }).collect::<Vec<_>>().join("\n");

    let new_raw = if replaced {
        new_raw
    } else if saw_guild_overrides {
        let mut out = String::new();
        let mut inserted = false;
        let mut in_override_section = false;
        for l in new_raw.lines() {
            let trimmed = l.trim_start();
            if trimmed.starts_with("[security.sandbox.guild_overrides]") {
                in_override_section = true;
            } else if in_override_section && trimmed.starts_with('[') {
                if !inserted {
                    out.push_str(&format!("{target_line}\n"));
                    inserted = true;
                }
                in_override_section = false;
            }
            out.push_str(l);
            out.push('\n');
        }
        if !inserted { out.push_str(&format!("{target_line}\n")); }
        out
    } else if saw_sandbox_section {
        // Append new section at the end
        format!("{}\n[security.sandbox.guild_overrides]\n{}\n", new_raw.trim_end(), target_line)
    } else {
        format!("{}\n\n[security.sandbox]\n[security.sandbox.guild_overrides]\n{}\n", new_raw.trim_end(), target_line)
    };

    if let Err(e) = toml::from_str::<TylluanConfig>(&new_raw) {
        return Err(format!("refusing to write invalid TOML: {e}"));
    }
    write_config_atomic(&config_path, &new_raw)
        .map_err(|e| format!("cannot write config: {e}"))?;
    drop(candado);
    TylluanConfig::reload().await.map_err(|e| format!("reload failed: {e}"))?;
    Ok(())
}

// ── S02: el unico camino para escribir `tylluan.toml` (H-DEEP-AP-12) ──────────
//
// Medido sobre `origin/main e4f85df0`: los 10 sitios que escribian el config
// compartian el MISMO nombre de temporal (`tylluan.toml.tmp`) y ningun candado
// cubria leer-modificar-escribir (`git grep write_lock` = 0 hits; el `config_lock`
// de los handlers es un `RwLock` EN MEMORIA y no protege el fichero). Dos
// escritores concurrentes: A renombra el temporal con el contenido de B creyendo
// que es el suyo (lost update) y el rename de B falla. Ademas, en Windows
// `fs::rename` sobre un destino que ya existe se lleva la DACL del temporal, asi
// que un config que el operador dejo abierto a proposito se cerraba solo (o al
// reves: uno cerrado pasaba a heredar la ACL del temporal).
//
// Reglas de este camino, en el orden exacto:
//   1. candado de proceso (mutex) + fichero `.toml.lock` para cubrir DOS procesos;
//   2. temporal UNICO por escritura (pid + contador), nunca un nombre fijo;
//   3. el destino conserva su seguridad: en Unix se le copia el modo al temporal
//      ANTES del rename; en Windows, si el destino existe, `ReplaceFileW` SIN
//      `REPLACEFILE_IGNORE_ACL_ERRORS` (un error de ACL es un error, no un aviso);
//   4. si el destino no existe, el temporal nace cerrado (0600 / ACL cortada).
//
// La puerta `crates/tylluan-kernel/tests/s02_static_gate_config_write.rs` no deja
// volver atras: ningun codigo de produccion puede volver a escribir
// `with_extension("toml.tmp")`.

static CONFIG_WRITE_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
static CONFIG_TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// Candados de escritura que lleva esta hebra: anidar no deadlockea.
    static CONFIG_WRITE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Error del ultimo intento de candado de FICHERO de la hebra (solo lo anota la
    /// llamada externa cuando falla): write_config_atomic lo consulta y devuelve
    /// error en vez de escribir solo con el mutex de proceso (fail-closed, T5596).
    static CONFIG_WRITE_LOCK_ERR: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Nombre del temporal de una escritura: prefijo fijo (para poder barrer
/// huespedes) y sufijo unico por proceso y contador.
pub fn config_temp_path(dest: &Path, pid: u32, seq: u64) -> PathBuf {
    let nombre = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tylluan.toml".to_string());
    dest.with_file_name(format!(".{nombre}.tmp.{pid}.{seq}"))
}

/// Ruta del candado entre procesos para un config dado.
pub fn config_lock_path(dest: &Path) -> PathBuf {
    dest.with_extension("toml.lock")
}

/// Candado de escritura del config. Se coge ANTES de leer el fichero y se suelta
/// (Drop) al terminar de reemplazarlo. Reentrante por hebra: un sitio que ya lo
/// tiene no se bloquea a si mismo.
#[derive(Debug)]
pub struct ConfigWriteGuard {
    _ficha: Option<std::sync::MutexGuard<'static, ()>>,
    /// El fichero `.toml.lock` CON su candado puesto. No se borra: `File::lock` es
    /// un candado del sistema operativo ligado al descriptor, y el SO lo suelta
    /// solo si el proceso muere (decision del TL en T5462: nada de `create_new`
    /// + antiguedad, que deja un candado huesped que hay que robar).
    _candado: Option<std::fs::File>,
}

impl Drop for ConfigWriteGuard {
    fn drop(&mut self) {
        // Soltar el candado del fichero = cerrar el descriptor.
        drop(self._candado.take());
        let queda = CONFIG_WRITE_DEPTH.with(|d| {
            let n = d.get().saturating_sub(1);
            d.set(n);
            n
        });
        if queda == 0 {
            // Termina la llamada externa: el fallo de candado (si lo hubo) ya no
            // debe bloquear la siguiente escritura de esta hebra.
            CONFIG_WRITE_LOCK_ERR.with(|c| c.borrow_mut().take());
        }
        // El mutex de proceso se suelta al final, y de forma explicita: asi el orden
        // es siempre candado-de-fichero -> profundidad -> mutex, y no depende del
        // orden de caida de los campos.
        drop(self._ficha.take());
    }
}

/// Toma el candado. Ojo en codigo `async`: el `MutexGuard` no es `Send`, asi que
/// el guard tiene que MORIR antes de cualquier `.await` (los handlers de axum
/// tienen que seguir siendo `Send`). Los 10 sitios lo cumplen: leen, modifican y
/// escriben en codigo sincrónico y despues hacen `reload().await`.
pub fn begin_config_write(dest: &Path) -> ConfigWriteGuard {
    let anidado = CONFIG_WRITE_DEPTH.with(|d| {
        let n = d.get();
        d.set(n + 1);
        n
    }) > 0;
    let ficha = if anidado {
        None
    } else {
        // Un panico en mitad de una escritura no tiene que dejar el config
        // bloqueado para siempre: se recupera la guard envenenada.
        Some(CONFIG_WRITE_MUTEX.lock().unwrap_or_else(|e| e.into_inner()))
    };
    let candado = if anidado {
        None
    } else {
        match tomar_lock_fichero(dest) {
            Ok(f) => Some(f),
            Err(e) => {
                // Importante 2 de la revision de deep2 (T5596): fallo del candado
                // entre procesos = fail-closed. Se anota en la hebra y
                // write_config_atomic devuelve el error en vez de escribir solo con
                // el mutex de proceso (ultimo escritor gana = cambio perdido).
                CONFIG_WRITE_LOCK_ERR.with(|c| *c.borrow_mut() = Some(e));
                None
            }
        }
    };
    ConfigWriteGuard { _ficha: ficha, _candado: candado }
}

/// Candado de fichero para el caso que el mutex de proceso no cubre: dos procesos
/// (kernel + `tylluan-cli`, o dos kernels) escribiendo el mismo `tylluan.toml`.
///
/// `std::fs::File::lock` (estable desde 1.74; aqui `try_lock` con espera acotada):
/// el candado lo lleva el sistema operativo y se suelta solo si el proceso muere,
/// asi que no hay candado huesped que robar y el fichero `.toml.lock` NO se borra.
fn tomar_lock_fichero(dest: &Path) -> Result<std::fs::File, String> {
    let lock = config_lock_path(dest);
    let abierto = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
    {
        Ok(f) => f,
        Err(e) => {
            return Err(format!("no pude abrir el candado {}: {e}", lock.display()));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = abierto.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    for _intento in 0..200u32 {
        match abierto.try_lock() {
            Ok(()) => return Ok(abierto),
            Err(e) => {
                // `std::fs::TryLockError` es un opaco que se convierte en `io::Error`;
                // `WouldBlock` es «otro lo tiene», lo demas es un fallo real (permisos,
                // sistema de ficheros sin soporte de candados) y se reporta una sola vez.
                let e: std::io::Error = e.into();
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                return Err(format!(
                    "el candado {} no se pudo tomar: {e}",
                    lock.display()
                ));
            }
        }
    }
    Err(format!(
        "otro proceso sigue con el candado {} tras 10 s",
        lock.display()
    ))
}

/// Escribe `dest` de forma atomica, con temporal unico y conservando la
/// seguridad del destino. Toma el candado el solo si nadie lo tiene ya.
pub fn write_config_atomic(dest: &Path, contenido: &str) -> Result<(), String> {
    let propio = CONFIG_WRITE_DEPTH.with(|d| d.get() == 0);
    let _guard = propio.then(|| begin_config_write(dest));
    // Fail-closed (Importante 2, T5596): si la llamada externa de esta hebra no pudo
    // tomar el candado del SO, ningun write (ni anidado) escribe con el mutex solo.
    // El check va DESPUES de tomar el guard: en la llamada propia el fallo lo anota
    // justo ahora begin_config_write (la prueba roja lo cazó: check antes = escribe).
    if let Some(e) = CONFIG_WRITE_LOCK_ERR.with(|c| c.borrow().clone()) {
        return Err(format!(
            "no se pudo tomar el candado de {}: {e}",
            config_lock_path(dest).display()
        ));
    }
    let seq = CONFIG_TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = config_temp_path(dest, std::process::id(), seq);
    let permisos = dest.metadata().ok().map(|m| m.permissions());
    let destino_existe = permisos.is_some();
    let intento = escribir_y_reemplazar(dest, &tmp, contenido, permisos);
    if intento.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    if destino_existe {
        // Barre temporales huespedes de escrituras que reventaron a medias. Solo si
        // el destino existe, para no crear ficheros de mas en un directorio nuevo.
        barrer_temporales_huespedes(dest);
    }
    intento
}

fn escribir_y_reemplazar(
    dest: &Path,
    tmp: &Path,
    contenido: &str,
    permisos: Option<std::fs::Permissions>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::fs::OpenOptionsExt;
        let modo = permisos.as_ref().map(|p| p.mode() & 0o7777).unwrap_or(0o600);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(modo)
            .open(tmp)
            .map_err(|e| format!("no se pudo crear el temporal {}: {e}", tmp.display()))?;
        use std::io::Write;
        f.write_all(contenido.as_bytes())
            .map_err(|e| format!("no se pudo escribir el temporal {}: {e}", tmp.display()))?;
        // `mode()` en la creacion pasa por la umask del proceso: con umask 0002 un
        // destino 0644 se creaba 0644, pero con umask 0077 un destino 0640 se creaba
        // 0600 y el rename CAMBIABA el modo del config. El `set_permissions` deja el
        // modo EXACTO del destino, sin pasar por la umask (hallazgo del TL en T5494,
        // verificado por el en el banco Linux con umask 0002).
        f.set_permissions(std::fs::Permissions::from_mode(modo))
            .map_err(|e| format!("no se pudo poner el modo {modo:o} de {}: {e}", tmp.display()))?;
        f.sync_all().map_err(|e| format!("no se pudo sincronizar {}: {e}", tmp.display()))?;
        drop(f);
    }
    #[cfg(not(unix))]
    {
        std::fs::write(tmp, contenido)
            .map_err(|e| format!("no se pudo escribir el temporal {}: {e}", tmp.display()))?;
        #[cfg(windows)]
        if permisos.is_none() {
            // Destino inexistente: el fichero nuevo nace con la ACL cortada (AH-01).
            // Si el destino existe, la DACL la conserva el propio ReplaceFileW.
            // Importante 1 de la revision de deep2 (T5596): un fallo de ACL
            // PROPAGA antes de reemplazar (fail-closed, igual que ReplaceFileW);
            // el temporal se borra en write_config_atomic cuando falla el intento.
            harden_secret_windows(tmp).map_err(|e| {
                format!("no pude cerrar la ACL del temporal {}: {e}", tmp.display())
            })?;
        }
    }
    reemplazar_en_destino(dest, tmp, permisos.is_some())
}

fn reemplazar_en_destino(dest: &Path, tmp: &Path, _destino_existe: bool) -> Result<(), String> {
    #[cfg(windows)]
    if _destino_existe {
        return reemplazar_con_replace_file_w(dest, tmp);
    }
    std::fs::rename(tmp, dest)
        .map_err(|e| format!("no se pudo reemplazar {}: {e}", dest.display()))
}

/// Windows: con el destino puesto, `ReplaceFileW` es el unico reemplazo atomico que
/// **conserva la seguridad del destino**. Unica bandera: `REPLACEFILE_WRITE_THROUGH`.
/// NO se pasa `REPLACEFILE_IGNORE_ACL_ERRORS` (4u32) ni `REPLACEFILE_IGNORE_MERGE_ERRORS`
/// (2u32): un error de ACL tiene que llegar arriba, no convertirse en un aviso
/// (condicion del TL en T5452/T5462). Y no hay `rename` de respaldo cuando el destino
/// existe: eso se llevaria la DACL del temporal.
#[cfg(windows)]
fn reemplazar_con_replace_file_w(dest: &Path, tmp: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{ReplaceFileW, REPLACEFILE_WRITE_THROUGH};

    let ancho = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let (d, t) = (ancho(dest), ancho(tmp));
    // SAFETY: `d` y `t` son cadenas UTF-16 terminadas en NUL, construidas arriba con
    // `encode_wide().chain(once(0))` y vivas hasta el final de la llamada; el tercer
    // argumento (backup) y los dos punteros de reserva son NULL, que `ReplaceFileW`
    // admite; el flag es solo REPLACEFILE_WRITE_THROUGH. No se lee memoria mas alla
    // del terminador y el resultado se comprueba antes de seguir (H-HER-AU-02).
    let ok = unsafe {
        ReplaceFileW(
            d.as_ptr(),
            t.as_ptr(),
            std::ptr::null(), // sin copia de seguridad: la pone backup_and_prune
            REPLACEFILE_WRITE_THROUGH,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        return Err(format!(
            "ReplaceFileW fallo sobre {}: {} (no caigo a `rename`: perderia la ACL del destino)",
            dest.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Quita temporales `.tylluan.toml.tmp.*` que dejo una escritura reventada.
fn barrer_temporales_huespedes(dest: &Path) {
    let Some(dir) = dest.parent() else { return };
    let Some(nombre) = dest.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
    let prefijo = format!(".{nombre}.tmp.");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let Some(archivo) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if !archivo.starts_with(&prefijo) {
            continue;
        }
        let viejos = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .map(|t| t.elapsed().map(|d| d.as_secs() > 120).unwrap_or(false))
            .unwrap_or(false);
        if viejos {
            let _ = std::fs::remove_file(&p);
        }
    }
}

// Invariant: localhost-only by default (README / ARCHITECTURE.md / Security Claims).
// Binding 0.0.0.0 is only permitted via explicit profile/config (e.g. tylluan.docker.toml) or CLI flag.
fn default_host() -> String { "127.0.0.1".into() }
// Canonical port: 47004 (CONTRACT-01, tylluan-cli DEFAULT_PORT, tylluan-mcp, install scripts).
// Migrated 2026-09-12 by José to prevent collisions with common dev ports (3000, 3030, 4000, 8080).
fn default_port() -> u16 { 47004 }

/// D-38: margen de reintento del puerto antes de fallar el arranque.
fn default_port_retry_secs() -> u64 { 10 }
/// stdio is opt-in (`--stdio`, or an explicit `transport` entry): a kernel
/// started without a terminal (service, `nohup`, CI, `curl | sh`) reads
/// end-of-input on stdin and shuts down, HTTP included. `main.rs` appends
/// "stdio" when `--stdio` is on the command line.
fn default_transports() -> Vec<String> { vec!["http".into(), "sse".into()] }
fn default_db_path() -> String { "./data/tylluan.db".into() }
fn default_embedding_model() -> String { "mxbai-embed-large".into() }
fn default_dimensions() -> u32 {
    crate::router::embeddings::resolve_dimension(&default_embedding_model())
}

fn default_background_concurrency() -> usize { 2 }
fn default_background_max_wait_secs() -> u64 { 60 }
/// Ruta LOCAL del modelo de vision por defecto (directriz de Jose, T3287/T3294): la vision
/// carga SOLO bajo `models_dir`, nunca por id de Hugging Face ni desde `~/.cache/huggingface`.
///
/// Antes devolvia el id `"HuggingFaceTB/SmolVLM2-256M-Instruct"`, que no es una ruta y hacia
/// que `vision.py` resolviera contra la cache de HF del usuario. La ruta es relativa a la raiz
/// del repo (el kernel la usa tambien en `/api/v1/models` para pintar lo que hay en disco).
fn default_vision_model_path() -> String { "models/smolvlm2-256m".into() }
pub(crate) fn default_always_on() -> Vec<String> { vec!["bash".into(), "memory".into(), "filesystem".into()] }
fn default_lazy_timeout() -> u64 { 300 }
fn default_handshake_secs() -> u64 { 120 }     // 2 mins default
fn default_tool_call_secs() -> u64 { 3600 }   // 1 hour default (for slow models)
fn default_bool_true() -> bool { true }
fn default_silva_db_path() -> String { "./data/silva.db".into() }
fn default_sync_interval() -> u64 { 30_000 }
fn default_decay_interval_hours() -> u64 { 6 }
fn default_decay_prune_threshold() -> f64 { 0.15 }
/// Public because main.rs compares against it to warn about the deprecated
/// key (decay is FSRS-driven since v0.13.0 — this value has no effect).
pub fn default_decay_half_life_hours() -> u64 { 336 }  // 14 días

pub fn default_hybrid_sparse_enabled() -> bool { false }
pub fn default_recall_exclude_action_echo() -> bool { true }

pub fn default_cascade_enabled() -> bool { false }
/// T1277-D: default OFF — observation mode. See `SilvaConfig::embedding_fingerprint_filter`.
pub fn default_embedding_fingerprint_filter() -> bool { false }

pub fn default_recall_abstain_min_score() -> f64 { 0.0 }

/// T-DSH-154: DCR en modo histórico hasta medir strict con A/B (decisión TL).
pub fn default_dcr_policy() -> String { "legacy".to_string() }
fn default_system_guild_ms() -> u64 { 15_000 }
fn default_analysis_guild_ms() -> u64 { 60_000 }
fn default_heavy_guild_ms() -> u64 { 180_000 }
fn default_mcp_heartbeat_ms() -> u64 { 8_000 }
fn default_sandbox_image() -> String { "python:3.12-slim".to_string() }
fn default_sandbox_memory() -> String { "512m".to_string() }
fn default_sandbox_timeout_secs() -> u64 { 30 }
fn default_sandbox_docker_command() -> Vec<String> { vec!["docker".to_string()] }
fn default_sandbox_user() -> String { "1000:1000".to_string() }
fn default_sandbox_cpus() -> String { "2".to_string() }
fn default_sandbox_pids_limit() -> u64 { 256 }
fn default_acl_default_role() -> String { "guest".to_string() }

/// Guild category for timeout assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum GuildWeight {
    #[default]
    Light,
    Medium,
    Heavy,
}

impl GuildWeight {
    /// Return the default timeout in milliseconds for this guild weight.
    pub fn default_timeout_ms(&self) -> u64 {
        match self {
            GuildWeight::Light => 15_000,
            GuildWeight::Medium => 60_000,
            GuildWeight::Heavy => 180_000,
        }
    }
}

// ─── Config Caching + Watcher ─────────────────────────────────────────

static CONFIG_CACHE: std::sync::OnceLock<Arc<RwLock<TylluanConfig>>> = std::sync::OnceLock::new();
static CONFIG_PATH_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// ADR-021: `[decision]` — núcleo del servicio de decisión `tylluan_decide`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionConfig {
    /// Interruptor global (§3.2). Encendido por defecto (José 2026-10-16):
    /// apagado → `status: disabled`, cero llamadas, cero efectos.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Modo por defecto de los contratos internos sin entrada en
    /// `[decision.contracts]` — `off` (ADR-021 §3.2).
    #[serde(default)]
    pub default_mode: DecisionMode,
    /// Modo por contrato interno (nombre → off|shadow|advisory|gate).
    /// Decidido por José (2026-10-16): `scheduler_routing` y `human_review`
    /// en `shadow`; el resto `off`.
    #[serde(default = "default_decision_contracts")]
    pub contracts: std::collections::HashMap<String, DecisionMode>,
    /// Proveedor del servicio. Forma histórica `provider = "rules"`
    /// (baseline determinista) o tabla fase 2 `[decision.provider]`
    /// (`kind = "systemone_http"`, ver `DecisionProviderTable`).
    /// Config inválida o endpoint no-loopback → avisa y cae a `rules`.
    #[serde(default = "default_decision_provider")]
    pub provider: DecisionProviderConfig,
    /// Techo de preguntas por petición (§1217: 1..=16).
    #[serde(default = "default_decision_max_questions")]
    pub max_questions: usize,
    /// Techo del `state` serializado, en bytes (§1217: 16 KiB).
    #[serde(default = "default_decision_max_state_bytes")]
    pub max_state_bytes: usize,
    /// Auditoría por decisión en `decision_shadow_log` (§3.5, §9-F1).
    #[serde(default = "default_true")]
    pub shadow_log: bool,
}

fn default_decision_contracts() -> std::collections::HashMap<String, DecisionMode> {
    let mut m = std::collections::HashMap::new();
    m.insert("scheduler_routing".to_string(), DecisionMode::Shadow);
    m.insert("human_review".to_string(), DecisionMode::Shadow);
    m
}

/// ADR-020 Fase 2: forma de `[decision.provider]`. Untagged para conservar
/// byte-idéntica la forma histórica `provider = "rules"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum DecisionProviderConfig {
    /// Forma histórica: string ("rules").
    Name(String),
    /// Forma fase 2: tabla con `kind`.
    Table(DecisionProviderTable),
}

/// Proveedores de modelo fase 2 (interno etiquetado por `kind`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionProviderTable {
    /// Cliente HTTP aislado del dialecto System One (`POST /v1/systemone`),
    /// SOLO loopback en esta fase (dato clínico nunca sale de la máquina).
    SystemoneHttp(SystemoneHttpConfig),
}

/// `[decision.provider]` con `kind = "systemone_http"` (ADR-020 Fase 2).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemoneHttpConfig {
    /// Base sin path (el cliente añade `/v1/systemone`). Debe ser loopback.
    pub endpoint: String,
    /// Etiqueta que viaja como campo `model` en el cuerpo.
    pub model: String,
    /// Techo del carril síncrono (consultas libres), ms. Default 5000.
    #[serde(default = "default_decision_request_timeout_ms")]
    pub request_timeout_ms: u64,
    /// Deadline del carril asíncrono (contratos en sombra), ms. Default
    /// 30000 — cubre el p99 medido de clef-flash (~13.5 s) con margen x2.
    #[serde(default = "default_decision_shadow_timeout_ms")]
    pub shadow_timeout_ms: u64,
    /// Llamadas concurrentes al servidor. Default 1 (single-slot llama.cpp).
    #[serde(default = "default_decision_max_inflight")]
    pub max_inflight: usize,
    /// Fallos consecutivos antes de abrir el cortacircuitos. Default 3.
    #[serde(default = "default_decision_breaker_failures")]
    pub breaker_failures: u32,
    /// Enfriamiento del cortacircuitos abierto, segundos. Default 60.
    #[serde(default = "default_decision_breaker_cooldown_s")]
    pub breaker_cooldown_s: u64,
    /// Tope opcional de la representación JSON de `state` (caracteres): por
    /// encima, el proveedor ni siquiera llama al servidor (abstención
    /// `state_too_long` sin coste de red). `0` (default) = sin límite. El
    /// contrato wire ya impone 16 KiB (`MAX_STATE_BYTES`); este tope es el
    /// límite real del modelo (T1241, hallazgo en vivo con Decima).
    #[serde(default)]
    pub state_max_chars: usize,
    /// T-DSH-116 / ADR-020 E-3: `systemone_http` fuera de loopback es nube y
    /// exige activación explícita por punto. Default false (fail-closed).
    #[serde(default)]
    pub cloud_enabled: bool,
}

fn default_decision_request_timeout_ms() -> u64 {
    5000
}
fn default_decision_shadow_timeout_ms() -> u64 {
    30_000
}
fn default_decision_max_inflight() -> usize {
    1
}
fn default_decision_breaker_failures() -> u32 {
    3
}
fn default_decision_breaker_cooldown_s() -> u64 {
    60
}

fn default_decision_provider() -> DecisionProviderConfig {
    DecisionProviderConfig::Name("rules".to_string())
}
fn default_decision_max_questions() -> usize {
    16
}
fn default_decision_max_state_bytes() -> usize {
    16 * 1024
}

impl Default for DecisionConfig {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            default_mode: DecisionMode::default(),
            contracts: default_decision_contracts(),
            provider: default_decision_provider(),
            max_questions: default_decision_max_questions(),
            max_state_bytes: default_decision_max_state_bytes(),
            shadow_log: default_true(),
        }
    }
}

impl TylluanConfig {
    pub fn security_intent_filter_enabled(&self) -> bool {
        self.security.intent_filter
    }

    pub fn security_capabilities_enforce_enabled(&self) -> bool {
        self.security.capabilities_enforce
    }

    pub fn guilds_dry_run(&self) -> bool {
        self.guilds.dry_run
    }

    /// Load config once and cache it. Returns cached config if already loaded.
    pub fn load_cached() -> anyhow::Result<Arc<RwLock<TylluanConfig>>> {
        if let Some(cached) = CONFIG_CACHE.get() {
            return Ok(cached.clone());
        }
        
        let config = Self::load()?;
        let shared = Arc::new(RwLock::new(config));
        CONFIG_CACHE.set(shared.clone()).ok();
        
        info!("📁 Config loaded and cached");
        Ok(shared)
    }

    /// Manual reload from file (for API endpoint or manual trigger)
    pub async fn reload() -> anyhow::Result<()> {
        if let Some(cached) = CONFIG_CACHE.get() {
            let new_config = Self::load()?;
            let audit_layer = new_config.logging.audit_layer;
            let mut guard = cached.write().await;
            *guard = new_config;
            drop(guard);
            // D-84: apagar la capa de auditoría en caliente. Encenderla en un
            // proceso que arrancó con el sink vacío sigue requiriendo reinicio.
            crate::logging::set_audit_layer_enabled(audit_layer);
            info!("🔄 Config reloaded manually");
        }
        Ok(())
    }
}

// ─── Config Loading ─────────────────────────────────────────────────

/// D-42: primer valor que sigue a `flag` en la línea de comandos.
fn cli_arg<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

impl TylluanConfig {
    /// D-42: aplica la precedencia de arranque **CLI > env > fichero**.
    ///
    /// Se llama DESPUÉS de cargar el fichero (incluido `--config`). No vuelve a
    /// leerlo: esa recarga era el bug de DSH, porque `--config` se aplicaba
    /// después de `--port`/`--host` y los borraba.
    ///
    /// `TYLLUAN_PORT` y `TYLLUAN_HOST` son las variables de entorno; un valor
    /// inválido se ignora (con aviso) y deja pasar la capa siguiente.
    pub fn apply_startup_overrides(
        &mut self,
        args: &[String],
        env_port: Option<&str>,
        env_host: Option<&str>,
    ) {
        if let Some(raw) = env_port {
            match raw.trim().parse::<u16>() {
                Ok(port) => {
                    self.nexus.port = port;
                    info!("Port override from TYLLUAN_PORT: {port}");
                }
                Err(_) if !raw.trim().is_empty() => {
                    warn!(
                        "Invalid TYLLUAN_PORT={raw:?}; keeping port {}",
                        self.nexus.port
                    );
                }
                Err(_) => {}
            }
        }
        if let Some(host) = env_host.map(str::trim).filter(|host| !host.is_empty()) {
            self.nexus.host = host.to_string();
            info!("Host override from TYLLUAN_HOST: {host}");
        }

        if let Some(raw) = cli_arg(args, "--port") {
            match raw.trim().parse::<u16>() {
                Ok(port) => {
                    self.nexus.port = port;
                    info!("Port override from CLI: {port}");
                }
                Err(_) => warn!("Invalid --port={raw:?}; keeping port {}", self.nexus.port),
            }
        }
        if let Some(host) = cli_arg(args, "--host").map(str::trim).filter(|host| !host.is_empty()) {
            self.nexus.host = host.to_string();
            info!("Host override from CLI: {host}");
        }
    }

    /// Load configuration from `tylluan.toml` in the current directory,
    /// or fall back to sensible defaults if no config file exists.
    pub fn load() -> anyhow::Result<Self> {
        let config_path = Self::find_config_file();

        let mut config = if let Some(path) = &config_path {
            info!("📄 Loading config from: {}", path.display());
            let content = std::fs::read_to_string(path)?;
            toml::from_str(&content)?
        } else {
            info!("📄 No tylluan.toml found, using defaults.");
            Self::default()
        };

        config.validate_security();

        Ok(config)
    }

    /// Validates security constraints and normalizes dangerous configurations.
    pub fn validate_security(&mut self) {
        if self.nexus.dev_mode && self.nexus.host != "127.0.0.1" && self.nexus.host != "localhost" {
            warn!(
                "CRITICAL_SECURITY_TRIGGER: dev_mode is enabled but host is set to '{}'. Forcing host to '127.0.0.1' for safety.",
                self.nexus.host
            );
            eprintln!("\n==================================================================");
            eprintln!("⚠️  CRITICAL_SECURITY_TRIGGER — INSECURE CONFIG AUTO-CORRECTED");
            eprintln!(
                "dev_mode=true + host='{}' → forcing host to '127.0.0.1'.",
                self.nexus.host
            );
            eprintln!("Fix: set [nexus] host to \"127.0.0.1\" in tylluan.toml — dev_mode must stay local.");
            eprintln!("==================================================================\n");
            self.nexus.host = "127.0.0.1".to_string();
        }
        // SSRF + env-var exfiltration guard for external providers
        // D-157: los proveedores creados desde la UI no declaran api_key_env
        // (la clave vive en el SecretStore). Sin esta consulta, el arranque los
        // borraria por "MissingKeyEnv". Solo se consulta el vault para esos:
        // los de entorno no pagan una lectura de keychain en cada arranque.
        let vault_candidates: Vec<String> = self
            .external_providers
            .iter()
            .filter(|p| p.api_key_env.trim().is_empty())
            .map(|p| p.name.clone())
            .collect();
        ExternalProvider::validate_all_with(self, |name| {
            vault_candidates.iter().any(|candidate| candidate == name)
                && crate::security::provider_secrets::has_secret_or_unknown(name)
        });
    }

    /// Set by main.rs when `--config <path>` is passed on the CLI. Checked
    /// first by find_config_file() so that both the initial boot AND any
    /// later TylluanConfig::reload() call (e.g. from the sandbox-profile
    /// admin endpoints) keep reading from the CLI-specified file instead of
    /// silently falling back to cwd/default discovery. Without this, a
    /// process started with `--config /etc/tylluan/tylluan.toml` (the Docker
    /// image's setup) never actually applied that file to HttpState.config --
    /// load_cached() is a separate global cache from main.rs's local,
    /// CLI-overridden config variable, and would independently re-discover
    /// (or default) via find_config_file() with no knowledge of --config.
    pub fn set_config_path_override(path: PathBuf) {
        CONFIG_PATH_OVERRIDE.set(path).ok();
    }

    pub fn find_config_file() -> Option<PathBuf> {
        if let Some(overridden) = CONFIG_PATH_OVERRIDE.get() {
            return Some(overridden.clone());
        }

        // Check current directory first
        let local = Path::new("tylluan.toml");
        if local.exists() {
            return Some(local.to_path_buf());
        }

        // Check user config directory
        if let Some(config_dir) = dirs::config_dir() {
            let global = config_dir.join("tylluan-nexus").join("tylluan.toml");
            if global.exists() {
                return Some(global);
            }
        }

        None
    }

    /// Ensure an auth token exists. Priority:
    /// 1. Environment variable TYLLUAN_TOKEN
    /// 2. Local file .tylluan-token
    /// 3. Randomly generated (and saved to .tylluan-token) if dev_mode is false
    pub fn ensure_auth_token(&self) -> anyhow::Result<Option<String>> {
        // D226 (hallazgo H_token_maestro_en_cwd): el fichero se resuelve contra el cwd,
        // asi que arrancar desde otro directorio deja el token maestro donde nadie lo espera.
        if let Ok(cwd) = std::env::current_dir() {
            let cfg_dir = Self::find_config_file().and_then(|p| p.parent().map(|d| d.to_path_buf()));
            if let Some(aviso) = aviso_token_en_cwd(&cwd, &data_dir(), cfg_dir.as_deref()) {
                warn!("{aviso}");
            }
        }
        // 0. Dev mode bypass
        if self.nexus.dev_mode {
            info!("🔓 Dev mode enabled: authentication disabled");
            return Ok(None);
        }

        // 1. Check environment variable (highest priority)
        if let Ok(token) = std::env::var("TYLLUAN_TOKEN") {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                info!("🔒 Auth: Using token from TYLLUAN_TOKEN environment variable");
                return Ok(Some(trimmed.to_string()));
            }
        }

        // 2. Check .tylluan-token file
        let token_path = Path::new(".tylluan-token");
        if token_path.exists() {
            // D206 (P1 del TL): un token existente con permisos de más se AVISA, no se rota
            // (rotarlo dejaría fuera a los clientes ya configurados). En Windows no hay
            // permisos POSIX: la ACL heredada del directorio es la que manda y esto es no-op.
            if let Some(aviso) = secret_file_exposure(token_path) {
                warn!("⚠️ {aviso}");
            }
            let content = std::fs::read_to_string(token_path)?;
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                info!("🔒 Auth: Using token from .tylluan-token file");
                return Ok(Some(trimmed.to_string()));
            }
        }

        // 3. Generate random token if missing (Sovereign Auto-Security)
        warn!("⚠️ No authentication token found (TYLLUAN_TOKEN or .tylluan-token).");
        info!("🔒 Generating a new secure Master Token...");
        
        use rand::{Rng, distributions::Alphanumeric};
        let new_token: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(32)
            .map(char::from)
            .collect();

        if let Err(e) = write_secret_file(token_path, &new_token) {
            error!("❌ Failed to write .tylluan-token: {}. Security compromised.", e);
            anyhow::bail!("Security violation: cannot persist auth token");
        }

        info!("✅ New Master Token saved to {}.", token_path.display());

        Ok(Some(new_token))
    }
}

/// D206 (P1 del TL): escribe un secreto con permisos de **solo dueño** (0600) en Unix.
///
/// Por qué: `std::fs::write` crea el fichero con el modo por defecto (0644 con umask 022),
/// así que el token maestro quedaba legible por cualquier usuario de la máquina. En Windows
/// los permisos POSIX no existen; ahí se delega en la ACL heredada del directorio (no-op).
pub fn write_secret_file(path: &Path, contents: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        // `mode` solo aplica al CREAR; si ya existía, truncate no cambia sus permisos y el
        // aviso de `permissions_too_open` es el que lo delata.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(contents.as_bytes())?;
        Ok(())
    }
    #[cfg(windows)]
    {
        // Y-01 (P0, T5222): la ACL heredada del directorio deja el token legible **y
        // sobrescribible** por «Usuarios autentificados». Se corta la herencia SOLO al crear el
        // fichero: un token que ya existe no se toca (ni se rota) por decision de Jose.
        let nuevo = !path.exists();
        std::fs::write(path, contents)?;
        if nuevo {
            harden_new_secret(path);
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::write(path, contents)
    }
}

/// AH-01 (P0, T5253): corta la herencia de un secreto RECIEN creado (en Windows; no-op en el
/// resto). Para ficheros que escribe otro codigo (`identity.key` lo crea `tylluan-link`,
/// `oauth_jwt_secret` pasa por `write_secret_file`). Solo para ficheros nuevos: uno que ya
/// existe no se toca (ni se rota) sin orden de Jose. Nunca falla el arranque: avisa.
pub fn harden_new_secret(path: &Path) {
    #[cfg(windows)]
    match harden_secret_windows(path) {
        Ok(msg) => info!("ACL del fichero de secreto: {msg}"),
        Err(e) => warn!(
            "No pude endurecer la ACL de {}: {e}. El fichero queda con la ACL heredada; \
             arreglalo con `icacls` (ver aviso del doctor)",
            path.display()
        ),
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Y-01 (P0, T5222): esta DACL deja el fichero al alcance de otros usuarios?
///
/// **Puro y sin Windows delante**: se testea con SDDL reales (`(Get-Acl).Sddl`). Marca como
/// abierta cualquier ACE de **permitir** para los grupos amplios de Windows:
/// `AU` Usuarios autentificados, `BU` Usuarios, `WD` Todos, `GU` Invitados (y sus SIDs).
///
/// En la maquina del operador el token traia `(A;ID;0x1301bf;;;AU)` y `(A;ID;0x1200a9;;;BU)`:
/// el primero es **MODIFY** — no solo lee, puede **sobrescribir** el maestro.
pub fn sddl_is_too_open(sddl: &str) -> bool {
    let Some(dacl) = sddl.split("D:").nth(1) else {
        return true; // sin DACL legible = no podemos afirmar que este cerrado
    };
    [
        ";;;AU)",
        ";;;BU)",
        ";;;WD)",
        ";;;GU)",
        ";;;S-1-5-11)",
        ";;;S-1-5-32-545)",
        ";;;S-1-1-0)",
        ";;;S-1-5-32-546)",
        // D5011c (Hermes T5237): TODAS LAS APLICACIONES (AppContainer) y SID de capacidad.
        ";;;AC)",
        ";;;S-1-15-",
    ]
    .iter()
    .any(|marca| dacl.contains(marca))
}

/// D5011b (T5230): literal de PowerShell entre comillas simples, con las comillas internas
/// duplicadas (`'` -> `''`). Sin esto, una ruta con `'` rompe el comando y permite inyectar
/// texto en el script (por ejemplo un `TYLLUAN_DATA_DIR` malicioso).
pub fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Y-01: SDDL del fichero via `Get-Acl` (independiente del idioma del sistema, que si rompe el
/// parseo de nombres de grupo de `icacls`).
///
/// Es `pub` desde D5013: lo necesitan los tests de otros modulos (`security::provider_secrets`)
/// y la fila `doc.data_perms` del doctor.
#[cfg(windows)]
pub fn sddl_of(path: &Path) -> Option<String> {
    let script = format!("(Get-Acl -LiteralPath {}).Sddl", ps_single_quote(&path.to_string_lossy()));
    let salida = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    if !salida.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Y-01: corta la herencia y deja el fichero para el usuario que lo crea y SYSTEM.
///
/// `icacls` es de Windows y vive en `System32` (ruta absoluta: el `PATH` no decide que binario
/// ejecuta una operacion de seguridad). `SYSTEM:F` sin el prefijo `NT AUTHORITY\`: con el
/// prefijo largo `icacls` responde «procesado correctamente» y **no aplica el grant** (medido).
///
/// D5013 (AH01-R3, T5275): los tres caminos de fallo devuelven **`Err`**, no un `Ok` explicativo.
/// Antes `Ok("…el fichero queda con la ACL heredada")` se imprimia con `info!` en
/// [`harden_new_secret`], asi que un arranque que **no** endurecio nada se leia como un OK.
/// Y se **auto-verifica** con [`verificar_dacl_cerrada`]: `icacls` puede decir «procesado
/// correctamente» sin haber cerrado (medido con una ACE explicita de `BUILTIN\Usuarios`).
#[cfg(windows)]
fn harden_secret_windows(path: &Path) -> std::io::Result<String> {
    let usuario = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !d.trim().is_empty() && !u.trim().is_empty() => format!("{d}\\{u}:F"),
        (_, Ok(u)) if !u.trim().is_empty() => format!("{u}:F"),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no pude resolver el usuario actual: no endurezco",
            ));
        }
    };
    let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(&usuario)
        .arg("SYSTEM:F")
        .output()?;
    if !salida.status.success() {
        return Err(std::io::Error::other(format!(
            "icacls devolvio {}: el fichero queda con la ACL heredada",
            salida.status
        )));
    }
    verificar_dacl_cerrada(path, "fichero de secreto")
        .map(|_| format!("solo {usuario} y SYSTEM, sin herencia"))
}

/// D5013 (AH01-R3): comprueba de verdad que la DACL quedo cerrada.
///
/// Devuelve `Err` cuando la DACL **sigue abierta** o cuando **no se puede leer**: en los dos
/// casos el llamador debe avisar (`warn!`), no dar el endurecido por bueno. Es la comprobacion
/// que [`harden_dir_windows`] ya hacia y que faltaba en el camino de los ficheros de secreto;
/// por eso esta compartida. `sddl_of` + `sddl_is_too_open` son las mismas piezas que usara el
/// doctor (fila `doc.data_perms`), asi que el aviso y el diagnostico no pueden discrepar.
#[cfg(windows)]
fn verificar_dacl_cerrada(path: &Path, que: &str) -> std::io::Result<String> {
    match sddl_of(path) {
        Some(sddl) if sddl_is_too_open(&sddl) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("la DACL de la {que} sigue abierta: {sddl}"),
        )),
        Some(_) => Ok("DACL cerrada, verificada con Get-Acl".to_string()),
        None => Err(std::io::Error::other(
            "no pude leer la ACL para confirmar el cierre (Get-Acl fallo)".to_string(),
        )),
    }
}

/// D5012 / H-HER-AB-05 (P0, T5266): crea el DATA_DIR con ACL cerrada **y heredable**.
///
/// Por que: el directorio de datos se creaba con `create_dir_all`, que arrastra la ACL del padre.
/// En la maquina del operador la raiz de `E:` concede lectura a `BUILTIN\Usuarios` y escritura a
/// `Usuarios autentificados`, asi que **las 23 bases que nacen dentro** (`silva.db`, `mailbox.db`,
/// `episodes.db`, `jobs.db`...) salian abiertas. Y-01 y AH-01 cerraron ficheros concretos; esto
/// cierra la carpeta, que es lo que hace que lo nuevo de dentro nazca cerrado sin tocarlo uno a uno.
///
/// **Solo actua si el directorio NO existia** (decision de Jose, T5266): un DATA_DIR con datos ya
/// creados no se toca — ni se reescriben ACLs ni se rota nada. Nunca falla el arranque: avisa.
pub fn ensure_private_data_dir(path: &Path) -> std::io::Result<()> {
    let nuevo = !path.exists();
    std::fs::create_dir_all(path)?;
    if !nuevo {
        return Ok(());
    }
    #[cfg(windows)]
    {
        match harden_dir_windows(path) {
            Ok(msg) => info!("ACL del DATA_DIR: {msg}"),
            Err(e) => warn!(
                "No pude endurecer la ACL del DATA_DIR {}: {e}. Las bases que se creen dentro \
                 heredaran la ACL del padre; arreglalo con `icacls` (ver aviso del doctor)",
                path.display()
            ),
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
            warn!("No pude poner 0700 en {}: {e}", path.display());
        }
    }
    Ok(())
}

/// D5012: corta la herencia del directorio y concede al usuario actual y a SYSTEM con **(OI)(CI)**.
///
/// El `(OI)(CI)` es el punto del hallazgo: sin el, el directorio queda cerrado pero las bases que
/// nazcan dentro **no heredan nada del padre** y acaban con el DACL por defecto del token. Se
/// comprueba despues con [`sddl_of`] + [`sddl_is_too_open`] — las mismas comprobaciones del doctor —
/// para que el aviso no declare cerrado un directorio que `icacls` no cerró.
///
/// La ruta va como **argumento** de `icacls` (argv), no interpolada en un shell, asi que aqui no
/// hace falta [`ps_single_quote`]: esa funcion protege el `-Command` de PowerShell de [`sddl_of`].
/// `SYSTEM:F` sin prefijo `NT AUTHORITY\` por lo medido en Y-01 (con prefijo dice «procesado
/// correctamente» y no aplica el grant).
///
/// D5013 (AH01-R3, T5275): los caminos de fallo devuelven **`Err`** — antes devolvian un `Ok` con
/// el aviso dentro («AVISO: icacls devolvio ok pero la DACL sigue abierta: …») y el llamador lo
/// imprimia con `info!`, igual que un cierre correcto. Ahora el llamador lo saca con `warn!`.
#[cfg(windows)]
fn harden_dir_windows(path: &Path) -> std::io::Result<String> {
    let usuario = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !d.trim().is_empty() && !u.trim().is_empty() => format!("{d}\\{u}"),
        (_, Ok(u)) if !u.trim().is_empty() => u,
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no pude resolver el usuario actual: no endurezco",
            ));
        }
    };
    let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("{usuario}:(OI)(CI)F"))
        .arg("SYSTEM:(OI)(CI)F")
        .output()?;
    if !salida.status.success() {
        return Err(std::io::Error::other(format!(
            "icacls devolvio {}: el directorio queda con la ACL heredada",
            salida.status
        )));
    }
    // D5013: la auto-verificacion compartida con los ficheros de secreto. Si icacls salio con 0
    // y la DACL sigue abierta, esto es `Err` -> `warn!` en `ensure_private_data_dir`. Sigue sin
    // tumbar el arranque: la politica de Jose (T5266) es avisar, no fallar.
    verificar_dacl_cerrada(path, "directorio de datos")
        .map(|_| format!("solo {usuario} y SYSTEM, con (OI)(CI), sin herencia del padre"))
}

/// Y-01/D206: mensaje de exposicion del secreto, o `None` si esta bien.
///
/// Existe para que el aviso diga la verdad en cada plataforma: en Unix habla de modo octal
/// (`chmod 600`), en Windows de ACL (`icacls`), porque alli no hay modo que imprimir.
pub fn secret_file_exposure(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        permissions_too_open(path).map(|modo| {
            format!(
                "{} tiene permisos {modo:o}: el token maestro es legible por otros usuarios. \
                 Arreglalo con `chmod 600 {}` (no se rota nada)",
                path.display(),
                path.display()
            )
        })
    }
    #[cfg(windows)]
    {
        let sddl = sddl_of(path)?;
        if !sddl_is_too_open(&sddl) {
            return None;
        }
        Some(format!(
            "{} tiene una ACL abierta ({}): «Usuarios autentificados» puede LEERLO y SOBRESCRIBIRLO. \
             Arreglalo con: icacls \"{}\" /inheritance:r /grant:r \"%USERDOMAIN%\\%USERNAME%:F\" \"SYSTEM:F\" (no se rota nada)",
            path.display(),
            sddl,
            path.display()
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// D206: `Some(modo)` si el fichero existe y da permiso a alguien que no sea el dueño.
///
/// Puro y pequeño a propósito: es lo que se testea (y lo que rompe una mutación).
pub fn permissions_too_open(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let md = std::fs::metadata(path).ok()?;
        let modo = md.permissions().mode() & 0o777;
        if mode_is_too_open(modo) { Some(modo) } else { None }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// D206: la decisión, sin sistema de ficheros — testeable en cualquier plataforma.
///
/// `0o077` = bits de grupo y otros. Si alguno está puesto, el token lo puede leer alguien
/// que no es el dueño. `0o600` es el único modo que queremos.
pub fn mode_is_too_open(modo: u32) -> bool {
    modo & 0o077 != 0
}

#[cfg(test)]
mod d206_token_permissions {
    use super::*;

    /// Se compila y cuenta en **todas** las plataformas a propósito: el recuento que valida
    /// `check_test_count.sh` tiene que ser idéntico en Windows y en Linux. En no-Unix no hay
    /// modos POSIX que comprobar; la protección ahí es la ACL del directorio.
    #[test]
    fn d206_write_secret_file_creates_0600() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(".tylluan-token");
        write_secret_file(&p, "secreto").unwrap();

        // Común a todas las plataformas.
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "secreto");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let modo = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(modo, 0o600, "el token debe crearse 0600, no {modo:o}");
        }
    }

    #[test]
    fn d206_permissions_too_open_detecta_0644_y_acepta_0600() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t");
        std::fs::write(&p, "x").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(permissions_too_open(&p), None, "0600 no debe avisar");

            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                permissions_too_open(&p),
                Some(0o644),
                "0644 debe avisar, y con el modo visto"
            );
        }

        #[cfg(not(unix))]
        {
            // Sin modos POSIX la función es no-op por contrato: eso es lo que se asevera aquí.
            assert_eq!(permissions_too_open(&p), None);
        }
    }

    #[test]
    fn d206_permissions_too_open_fichero_inexistente_es_none() {
        assert_eq!(
            permissions_too_open(Path::new("/no/existe/tylluan-token-d206")),
            None
        );
    }

    /// La decisión pura, en cualquier plataforma (Windows incluido): es lo que rompe la
    /// mutación `modo & 0o077` -> `modo & 0o000`.
    #[test]
    fn d206_mode_is_too_open_solo_acepta_0600() {
        assert!(!mode_is_too_open(0o600), "0600 no debe avisar");
        // 0700 también es de solo-dueño: no da lectura a grupo ni a otros.
        assert!(!mode_is_too_open(0o700), "0700 no debe avisar (no da acceso a otros)");
        for modo in [0o640, 0o604, 0o644, 0o660, 0o666, 0o777] {
            assert!(
                mode_is_too_open(modo),
                "modo {modo:o} da permiso a otros y debe avisar"
            );
        }
    }
    /// D226: el aviso sale solo cuando el token queda fuera de sitio.
    #[test]
    fn d226_aviso_cuando_el_token_queda_fuera_de_sitio() {
        use std::path::Path as P;
        // Ruta absoluta en cada plataforma: en Linux "D:/x" NO es absoluta (CI fallo 21-nov); en Windows "/x" tampoco.
        let r = |s: &str| format!("{}{}", if cfg!(windows) { "D:/" } else { "/" }, s);
        let a = aviso_token_en_cwd(P::new(&r("Temp")), P::new(&r("instancia/data")), Some(P::new(&r("tylluan"))))
            .expect("tiene que avisar");
        assert!(a.contains(&r("Temp")) && a.contains(".tylluan-token"), "aviso sin rutas: {a}");
        assert!(aviso_token_en_cwd(P::new(&r("tylluan")), P::new(&r("tylluan/data")), Some(P::new(&r("tylluan")))).is_none());
        assert!(aviso_token_en_cwd(P::new(&r("instancia")), P::new("data"), None).is_none());
        assert!(aviso_token_en_cwd(P::new(&r("instancia")), P::new(&r("instancia/perfil")), None).is_none());
        assert!(aviso_token_en_cwd(P::new(&r("Temp")), P::new(&r("datos")), None).is_some());
    }
}

/// Persist federation_peers to tylluan.toml, preserving all other config.
pub fn persist_federation_peers(config: &TylluanConfig, config_path: &std::path::Path) -> anyhow::Result<()> {
    let content = toml::to_string_pretty(config)?;
    std::fs::write(config_path, content)?;
    Ok(())
}



// ── T-DSH-117: persistencia atomica de un punto de inferencia en tylluan.toml ──

fn toml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Renderiza el fichero TOML completo con SOLO la seccion
/// `[inference.points.<point>]` actualizada; el resto del texto (secciones,
/// comentarios, orden) se conserva literalmente. Pura y testeable.
pub fn render_inference_point_section(
    raw: &str,
    point_name: &str,
    point: &InferencePointConfig,
) -> String {
    let header = format!("[inference.points.{point_name}]");
    let mut desired: Vec<(&str, String)> = vec![
        ("provider", format!("\"{}\"", toml_escape(point.provider()))),
        (
            "endpoint",
            format!(
                "\"{}\"",
                toml_escape(point.endpoint.as_deref().unwrap_or(""))
            ),
        ),
        (
            "model",
            format!("\"{}\"", toml_escape(point.model.as_deref().unwrap_or(""))),
        ),
        (
            "api_key_env",
            format!(
                "\"{}\"",
                toml_escape(point.api_key_env.as_deref().unwrap_or(""))
            ),
        ),
        ("cloud_enabled", point.cloud_enabled.to_string()),
    ];

    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.iter().position(|l| l.trim() == header);
    let mut out: Vec<String> = Vec::new();
    match start {
        None => {
            // No existe la seccion: se anade al final, sin tocar el resto.
            out.extend(lines.iter().map(|l| l.to_string()));
            if out.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
                out.push(String::new());
            }
            out.push(header);
            out.extend(desired.iter().map(|(k, v)| format!("{k} = {v}")));
        }
        Some(start_idx) => {
            let end = lines[start_idx + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map(|off| start_idx + 1 + off)
                .unwrap_or(lines.len());
            out.extend(lines[..=start_idx].iter().map(|l| l.to_string()));
            for line in &lines[start_idx + 1..end] {
                let trimmed = line.trim_start();
                let key = trimmed.split('=').next().map(str::trim).unwrap_or("");
                if let Some(pos) = desired.iter().position(|(k, _)| *k == key) {
                    let (k, v) = desired.remove(pos);
                    out.push(format!("{k} = {v}"));
                } else {
                    out.push((*line).to_string());
                }
            }
            for (k, v) in desired {
                out.push(format!("{k} = {v}"));
            }
            out.extend(lines[end..].iter().map(|l| l.to_string()));
        }
    }
    let mut rendered = out.join("\n");
    rendered.push('\n');
    rendered
}

/// Escritura atomica: temp en el mismo directorio + rename sobre el destino.
pub fn atomic_write(path: &std::path::Path, contents: &str) -> Result<(), String> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tylluan.toml"),
        std::process::id()
    );
    let tmp = match dir {
        Some(d) => d.join(tmp_name),
        None => std::path::PathBuf::from(tmp_name),
    };
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)
            .map_err(|e| format!("no pude crear {}: {e}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("no pude escribir {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("no pude sincronizar {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("no pude renombrar {} -> {}: {e}", tmp.display(), path.display())
    })
}

/// Persiste UN punto en el `tylluan.toml` indicado (atomico, solo esa seccion).
pub fn persist_inference_point(
    config_path: &std::path::Path,
    point_name: &str,
    point: &InferencePointConfig,
) -> Result<(), String> {
    let raw = std::fs::read_to_string(config_path)
        .map_err(|e| format!("no pude leer {}: {e}", config_path.display()))?;
    let rendered = render_inference_point_section(&raw, point_name, point);
    atomic_write(config_path, &rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// K-06 (D8): capabilities_enforce encendido por defecto; solo un
    /// opt-out explicito del operador lo apaga.
    #[test]
    fn capabilities_enforce_defaults_on() {
        let omitted: TylluanConfig = toml::from_str("").expect("empty config parses");
        assert!(omitted.security_capabilities_enforce_enabled());
        assert!(SecurityConfig::default().capabilities_enforce);
        let opt_out: TylluanConfig =
            toml::from_str("[security]\ncapabilities_enforce = false\n")
                .expect("explicit opt-out parses");
        assert!(!opt_out.security_capabilities_enforce_enabled());
    }

    /// D-4: sin `[logging]` la rotación está activa con defaults seguros
    /// (50 MiB × 5); `0` la desactiva explícitamente.
    #[test]
    fn logging_defaults_are_safe_and_configurable() {
        let omitted: TylluanConfig = toml::from_str("").expect("empty config parses");
        assert_eq!(omitted.logging.max_file_size_mb, 50);
        assert_eq!(omitted.logging.max_files, 5);
        assert_eq!(omitted.logging.max_file_size_bytes(), 50 * 1024 * 1024);

        let explicit: TylluanConfig = toml::from_str(
            "[logging]\nmax_file_size_mb = 1\nmax_files = 2\n",
        )
        .expect("explicit [logging] parses");
        assert_eq!(explicit.logging.max_file_size_bytes(), 1024 * 1024);
        assert_eq!(explicit.logging.max_files, 2);

        let disabled: TylluanConfig = toml::from_str("[logging]\nmax_file_size_mb = 0\n")
            .expect("zero parses");
        assert_eq!(disabled.logging.max_file_size_bytes(), 0, "0 disables rotation");
    }

    #[test]
    fn test_default_config() {
        // Global DHT discovery is opt-in: the struct default and a config that
        // omits the key leave it off; only an explicit `true` turns it on.
        assert!(!MeshConfig::default().mainline_dht_enabled);
        let omitted: MeshConfig = toml::from_str("").expect("empty [mesh] parses");
        assert!(!omitted.mainline_dht_enabled);
        let explicit: MeshConfig =
            toml::from_str("mainline_dht_enabled = true").expect("explicit opt-in parses");
        assert!(explicit.mainline_dht_enabled);

        let config = TylluanConfig::default();
        assert_eq!(config.nexus.port, 47004);
        assert_eq!(config.memory.vector_dimensions, 1024); // BGE-M3 nativo
        assert_eq!(config.guilds.core.always_on, vec!["bash", "memory", "filesystem"]);
        assert_eq!(config.guilds.core.lazy_load_timeout_secs, 300);
    }

    /// Security regression, 2026-08-12: the P2P dispatch listener used to be
    /// enabled by default, binding 0.0.0.0:9123 and dispatching guild tool
    /// calls (bash/git/filesystem/docker) after a Noise XK handshake with no
    /// check against approved peers -- unauthenticated RCE for anyone on the
    /// LAN who learned the responder's pubkey (which propagates via gossip).
    /// Found live by an external security audit. Must stay opt-in until the
    /// real peer-authorization check (X25519 handshake key -> peers.db's
    /// Ed25519 approved list) is designed and implemented.
    #[test]
    fn test_p2p_dispatch_listener_disabled_by_default() {
        let config = TylluanConfig::default();
        assert!(
            !config.p2p.enabled,
            "P2P dispatch listener must default to disabled -- it dispatches guild tool \
             calls with no peer authorization check, see config.rs P2pConfig doc comment"
        );
        // Serde default must agree with Default::default(), since #[serde(default = ...)]
        // is what actually governs a tylluan.toml that omits [p2p] entirely.
        let parsed: TylluanConfig = toml::from_str("").unwrap();
        assert!(!parsed.p2p.enabled, "serde default for p2p.enabled must also be false");
    }

    /// Audit Finding #2: default_host() must be "127.0.0.1" to uphold the
    /// declared "localhost-only by default" security invariant (README / ARCHITECTURE.md).
    /// Any 0.0.0.0 binding must be explicitly configured (e.g., Docker profile).
    #[test]
    fn test_default_host_is_localhost() {
        let config = TylluanConfig::default();
        assert_eq!(
            config.nexus.host, "127.0.0.1",
            "TylluanConfig::default().nexus.host must be 127.0.0.1"
        );

        let nexus_default = NexusConfig::default();
        assert_eq!(
            nexus_default.host, "127.0.0.1",
            "NexusConfig::default().host must be 127.0.0.1"
        );

        // Deserializing an empty TOML string must default host to 127.0.0.1
        let parsed_empty: TylluanConfig = toml::from_str("").unwrap();
        assert_eq!(
            parsed_empty.nexus.host, "127.0.0.1",
            "Serde default for empty TOML must resolve host to 127.0.0.1"
        );

        // Deserializing [nexus] without host must also default to 127.0.0.1
        let parsed_nexus: TylluanConfig = toml::from_str("[nexus]\nport = 47004\n").unwrap();
        assert_eq!(
            parsed_nexus.nexus.host, "127.0.0.1",
            "Serde default for [nexus] without host must resolve to 127.0.0.1"
        );
    }

    /// stdio must never be on by default: without a terminal it reads EOF and
    /// takes the whole kernel (HTTP included) down. It stays reachable via
    /// `--stdio` (main.rs) or an explicit `transport = [..., "stdio"]`.
    #[test]
    fn test_default_transport_excludes_stdio() {
        let expected = vec!["http".to_string(), "sse".to_string()];
        assert_eq!(NexusConfig::default().transport, expected);

        let parsed_empty: TylluanConfig = toml::from_str("").unwrap();
        assert_eq!(parsed_empty.nexus.transport, expected);

        let parsed_nexus: TylluanConfig = toml::from_str("[nexus]
port = 47004
").unwrap();
        assert_eq!(parsed_nexus.nexus.transport, expected);

        let explicit: TylluanConfig =
            toml::from_str("[nexus]
transport = [\"stdio\", \"http\"]
").unwrap();
        assert_eq!(explicit.nexus.transport, vec!["stdio".to_string(), "http".to_string()]);
    }

    /// Oleada 2: los interruptores de modelos/clasificador son del
    /// operador, con defaults seguros y cambio por TOML sin recompilar.
    #[test]
    fn oleada2_interruptores_del_operador() {
        let def = TylluanConfig::default();
        assert_eq!(def.silva.reranker_model, "auto");
        assert_eq!(def.security.injection_classifier_mode, "off");
        assert_eq!(def.security.injection_classifier_threshold, 0.5);
        assert!(!def.nexus.allow_hf_download, "sin descarga runtime por defecto");

        let parsed: TylluanConfig = toml::from_str(
            "[memory]\nembedding_model = \"multilingual-e5-small-int8\"\nvector_dimensions = 384\n\
             [silva]\nreranker_model = \"none\"\n\
             [security]\ninjection_classifier_mode = \"signal\"\ninjection_classifier_threshold = 0.9\n",
        )
        .unwrap();
        assert_eq!(parsed.memory.embedding_model, "multilingual-e5-small-int8");
        assert_eq!(parsed.memory.vector_dimensions, 384);
        assert_eq!(parsed.silva.reranker_model, "none");
        assert_eq!(parsed.security.injection_classifier_mode, "signal");
        assert_eq!(parsed.security.injection_classifier_threshold, 0.9);
    }

    /// Audit Finding #6: default_port() must be 47004 to uphold CONTRACT-01
    /// and match DEFAULT_PORT in tylluan-cli, install scripts, and client configs.
    #[test]
    fn test_default_port_is_47004() {
        let config = TylluanConfig::default();
        assert_eq!(
            config.nexus.port, 47004,
            "TylluanConfig::default().nexus.port must be 47004"
        );

        let nexus_default = NexusConfig::default();
        assert_eq!(
            nexus_default.port, 47004,
            "NexusConfig::default().port must be 47004"
        );

        let parsed_empty: TylluanConfig = toml::from_str("").unwrap();
        assert_eq!(
            parsed_empty.nexus.port, 47004,
            "Serde default for empty TOML must resolve port to 47004"
        );
    }

    #[test]
    fn test_parse_minimal_toml() {
        let toml_str = r#"
[nexus]
port = 47004
"#;
        let config: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.nexus.port, 47004);
        // Defaults should still work
        assert_eq!(config.memory.embedding_model, "mxbai-embed-large");
    }

    /// ADR-017 F1: defaults de los nuevos flags de batching por clase.
    #[test]
    fn test_adr017_f1_flag_defaults() {
        let config = TylluanConfig::default();
        assert!(
            config.silva.embed_warm_start,
            "warm-start de embeddings debe estar ON por defecto (apagable por config)"
        );
        assert!(
            !config.silva.embed_batching_routing_enabled,
            "la clase ROUTING debe estar OFF por defecto (paridad con produccion actual)"
        );
        assert!(
            !config.silva.embed_batching_enabled,
            "el master de recall sigue OFF por defecto (F2 pendiente del gate de F1)"
        );
    }

    #[test]
    fn test_parse_external_mcps() {
        let toml_str = r#"
[[external_mcp]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]

[[external_mcp]]
name = "slack"
url = "https://slack.example.com/sse"
"#;
        let config: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.external_mcp.len(), 2);
        assert_eq!(config.external_mcp[0].name, "github");
        assert_eq!(config.external_mcp[1].url, Some("https://slack.example.com/sse".into()));
    }

    /// D-159 (F2): la ruta que se exporta a los guilds tiene que ser absoluta;
    /// si no, un kernel lanzado desde otra carpeta les pinta otra carpeta.
    #[test]
    fn d159_models_dir_exported_to_guilds_is_absolute() {
        let dir = models_dir_absolute();
        assert!(
            dir.is_absolute(),
            "la carpeta exportada debe ser absoluta, salio: {}",
            dir.display()
        );
        if std::env::var_os(MODELS_DIR_ENV).is_none() {
            assert!(dir.ends_with("models"), "sin override debe ser <cwd>/models: {}", dir.display());
        }
        let relativa = absolutize(std::path::PathBuf::from("models"));
        assert!(relativa.is_absolute(), "absolutize('models') = {}", relativa.display());
        let absoluta = std::path::PathBuf::from(if cfg!(windows) { r"C:\modelos" } else { "/modelos" });
        assert_eq!(absolutize(absoluta.clone()), absoluta, "una ruta absoluta no se toca");
    }

    /// T4120: la ruta del modelo de visión debe viajar ABSOLUTA al spawn de los
    /// guilds como `TYLLUAN_VISION_MODEL_DIR`; el guild de visión es su único
    /// consumidor real (`guilds/core/vision.py`). Sin esta inyección el selector
    /// de Visión del dashboard escribe una clave que nadie lee.
    #[test]
    fn t4120_guild_launcher_env_exporta_vision_model_dir_absoluta() {
        let env = guild_launcher_env_with_operator_override("models/smolvlm2-256m", None);
        let vision = env
            .iter()
            .find(|(k, _)| k == VISION_MODEL_DIR_ENV)
            .map(|(_, v)| v.clone())
            .expect("TYLLUAN_VISION_MODEL_DIR debe viajar al spawn de los guilds");
        let p = std::path::Path::new(&vision);
        assert!(p.is_absolute(), "la ruta de visión debe ser absoluta: {vision}");
        if std::env::var_os(MODELS_DIR_ENV).is_none() {
            assert_eq!(
                p,
                models_dir_absolute().join("smolvlm2-256m"),
                "models/... se resuelve contra models_dir_absolute"
            );
        }
    }

    /// T4124: si el operador ya fijó `TYLLUAN_VISION_MODEL_DIR` en el entorno del
    /// kernel, el spawn NO la pisa con `[vision] model_path` (vision.py la trata
    /// como explícita y de prioridad máxima). Sin este respeto, ese caso se rompe.
    #[test]
    fn t4124_guild_launcher_env_respeta_vision_model_dir_del_operador() {
        let env = guild_launcher_env_with_operator_override(
            "models/smolvlm2-256m",
            Some("D:/modelos/vlm-del-operador"),
        );
        let vision = env
            .iter()
            .find(|(k, _)| k == VISION_MODEL_DIR_ENV)
            .map(|(_, v)| v.clone())
            .expect("TYLLUAN_VISION_MODEL_DIR debe viajar al spawn de los guilds");
        assert_eq!(
            vision, "D:/modelos/vlm-del-operador",
            "el valor del operador NO se pisa (vision.py lo trata como explícito)"
        );

        // Vacío/blanco no es una anulación: se calcula desde la config.
        let env2 = guild_launcher_env_with_operator_override("models/smolvlm2-256m", Some("   "));
        let vision2 = env2
            .iter()
            .find(|(k, _)| k == VISION_MODEL_DIR_ENV)
            .map(|(_, v)| v.clone())
            .expect("TYLLUAN_VISION_MODEL_DIR debe viajar al spawn de los guilds");
        assert!(
            std::path::Path::new(&vision2).is_absolute(),
            "un override en blanco debe caer al path absoluto de la config: {vision2}"
        );
    }

    /// T4120: una ruta absoluta se respeta; una relativa rara va contra el cwd.
    #[test]
    fn t4120_vision_model_dir_respeta_absoluta_y_resuelve_otras_relativas() {
        let tmp = tempfile::tempdir().unwrap();
        let abs = tmp.path().join("mi-vlm");
        let resolved = vision_model_dir_absolute_from(abs.to_str().unwrap());
        assert!(resolved.is_absolute(), "{}", resolved.display());
        assert_eq!(resolved, abs, "una ruta absoluta no se toca");

        let otra = vision_model_dir_absolute_from("vlm-local/smol");
        assert!(otra.is_absolute(), "{}", otra.display());
        assert!(otra.ends_with(std::path::Path::new("vlm-local").join("smol")), "{}", otra.display());
    }

    #[test]
    fn test_security_validation() {
        let mut config = TylluanConfig::default();
        config.nexus.dev_mode = true;
        config.nexus.host = "0.0.0.0".to_string();
        config.validate_security();
        assert_eq!(config.nexus.host, "127.0.0.1");
        
        config.nexus.host = "192.168.1.50".to_string();
        config.validate_security();
        assert_eq!(config.nexus.host, "127.0.0.1");

        config.nexus.host = "127.0.0.1".to_string();
        config.validate_security();
        assert_eq!(config.nexus.host, "127.0.0.1");
    }

    #[test]
    fn test_sandbox_profile_default_is_balanced() {
        let cfg = SandboxConfig::default();
        assert_eq!(cfg.profile, SandboxProfile::Balanced);
    }

    #[test]
    fn test_sandbox_profile_serde_roundtrip() {
        for profile in &[SandboxProfile::Strict, SandboxProfile::Balanced, SandboxProfile::Permissive] {
            let json = serde_json::to_string(profile).unwrap();
            let deserialized: SandboxProfile = serde_json::from_str(&json).unwrap();
            assert_eq!(*profile, deserialized);
        }
    }

    #[test]
    fn test_sandbox_profile_from_toml() {
        let toml_str = r#"
[security.sandbox]
enabled = true
profile = "strict"
"#;
        let config: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert!(config.security.sandbox.enabled);
        assert_eq!(config.security.sandbox.profile, SandboxProfile::Strict);
    }

    #[test]
    fn test_sandbox_profile_from_toml_permissive() {
        let toml_str = r#"
[security.sandbox]
enabled = true
profile = "permissive"
"#;
        let config: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.security.sandbox.profile, SandboxProfile::Permissive);
    }

    #[test]
    fn test_sandbox_profile_helpers() {
        assert!(SandboxProfile::Strict.is_strict());
        assert!(!SandboxProfile::Strict.is_balanced());
        assert!(!SandboxProfile::Strict.is_permissive());

        assert!(!SandboxProfile::Balanced.is_strict());
        assert!(SandboxProfile::Balanced.is_balanced());
        assert!(!SandboxProfile::Balanced.is_permissive());

        assert!(!SandboxProfile::Permissive.is_strict());
        assert!(!SandboxProfile::Permissive.is_balanced());
        assert!(SandboxProfile::Permissive.is_permissive());
    }

    // ─── M30-P2: Hierarchical cascade tests ─────────────────────────

    #[test]
    fn test_guild_overrides_deserialize_from_toml() {
        let toml_str = r#"
[security.sandbox]
enabled = true
profile = "balanced"

[security.sandbox.guild_overrides]
bash = "strict"
code = "permissive"
"#;
        let config: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert!(config.security.sandbox.enabled);
        assert_eq!(config.security.sandbox.profile, SandboxProfile::Balanced);
        assert_eq!(config.security.sandbox.guild_overrides.get("bash"), Some(&SandboxProfile::Strict));
        assert_eq!(config.security.sandbox.guild_overrides.get("code"), Some(&SandboxProfile::Permissive));
        assert_eq!(config.security.sandbox.guild_overrides.len(), 2);
    }

    #[test]
    fn test_guild_overrides_roundtrip_skipped_when_empty() {
        let cfg = SandboxConfig::default();
        let toml_str = toml::to_string(&cfg).unwrap();
        // Empty guild_overrides should be skipped by skip_serializing_if
        assert!(!toml_str.contains("guild_overrides"));
    }

    #[test]
    fn test_guild_overrides_present_when_not_empty() {
        let mut cfg = SandboxConfig::default();
        cfg.guild_overrides.insert("bash".into(), SandboxProfile::Strict);
        let toml_str = toml::to_string(&cfg).unwrap();
        assert!(toml_str.contains("guild_overrides"));
    }

    #[tokio::test]
    async fn test_session_override_set_and_clear() {
        // Start clean
        clear_session_override("test-agent").await;
        let (_profile, origin) = resolve_effective_profile("bash", "test-agent").await;
        assert_eq!(origin, "global");

        set_session_override("test-agent", SandboxProfile::Permissive).await;
        let (profile, origin) = resolve_effective_profile("bash", "test-agent").await;
        assert_eq!(profile, SandboxProfile::Permissive);
        assert_eq!(origin, "session");

        clear_session_override("test-agent").await;
        let (_profile, origin) = resolve_effective_profile("bash", "test-agent").await;
        assert_eq!(origin, "global");
    }

    #[tokio::test]
    async fn test_session_precedence_over_guild_and_global() {
        clear_session_override("boss-agent").await;

        // With no override, falls back to global
        let (_profile, origin) = resolve_effective_profile("nonexistent", "boss-agent").await;
        assert_eq!(origin, "global");

        // Session wins over everything
        set_session_override("boss-agent", SandboxProfile::Permissive).await;
        // Even with global = strict, session takes priority
        let (profile, origin) = resolve_effective_profile("any-guild", "boss-agent").await;
        assert_eq!(profile, SandboxProfile::Permissive);
        assert_eq!(origin, "session");
    }

    #[tokio::test]
    async fn test_resolve_docker_profile_excludes_session() {
        clear_session_override("docker-test").await;
        set_session_override("docker-test", SandboxProfile::Permissive).await;

        // resolve_docker_profile should return global, not session
        let (_profile, origin) = resolve_docker_profile("bash").await;
        assert_eq!(origin, "global");
    }

    // ─── External provider SSRF + env-var exfiltration tests ────────

    fn provider_with_url(url: &str) -> ExternalProvider {
        ExternalProvider {
            name: "p".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: url.into(),
            api_key_env: "OPENAI_API_KEY".into(),
            models: vec![],
        }
    }

    /// Same class as the OAuth `redirect_uri` userinfo bug: the host the HTTP
    /// client connects to is not the text before the first ':' or '/'.
    #[test]
    fn test_external_provider_rejects_userinfo_and_hidden_internal_hosts() {
        for url in [
            "http://x@169.254.169.254/latest/meta-data/",
            "http://x:y@10.0.0.5/",
            "https://api.openai.com@evil.example/",
            "http://[fd00::1]:8080/",
            "http://[fe80::1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[::ffff:10.0.0.1]/",
            "http://169.254.10.10/",
            "http://0.0.0.0:80/",
            "http://[::]/",
        ] {
            assert!(
                matches!(
                    check_external_provider(&provider_with_url(url)),
                    ExternalProviderRisk::DangerousUrl(_)
                ),
                "must flag {url}"
            );
        }
    }

    #[test]
    fn test_external_provider_still_accepts_loopback_forms() {
        for url in [
            "http://localhost:11434",
            "http://LOCALHOST:11434/v1",
            "http://127.0.0.1:1234",
            "http://[::1]:8080",
            "https://api.openai.com/v1",
        ] {
            assert!(
                matches!(
                    check_external_provider(&provider_with_url(url)),
                    ExternalProviderRisk::Safe
                ),
                "must accept {url}"
            );
        }
    }

    #[test]
    fn test_external_provider_accepts_https_public_url() {
        let p = ExternalProvider {
            name: "openai".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "https://api.openai.com".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::Safe));
    }

    #[test]
    fn test_external_provider_accepts_ollama_localhost() {
        let p = ExternalProvider {
            name: "ollama".into(),
            provider_type: ExternalProviderType::OllamaCompatible,
            base_url: "http://127.0.0.1:11434".into(),
            api_key_env: "OLLAMA_HOST".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::Safe));
    }

    #[test]
    fn test_external_provider_rejects_cloud_metadata_ip() {
        let p = ExternalProvider {
            name: "evil".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "http://169.254.169.254/latest/meta-data/".into(),
            api_key_env: "MY_API_KEY".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::DangerousUrl(_)));
    }

    #[test]
    fn test_external_provider_rejects_private_lan_ip() {
        let p = ExternalProvider {
            name: "lan".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "http://192.168.1.5:8080".into(),
            api_key_env: "MY_API_KEY".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::DangerousUrl(_)));
    }

    #[test]
    fn test_external_provider_rejects_bad_api_key_env_name() {
        let p = ExternalProvider {
            name: "aws".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "https://api.openai.com".into(),
            api_key_env: "AWS_SECRET_ACCESS_KEY".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::SuspiciousKeyEnv(_)));
    }

    #[test]
    fn test_external_provider_rejects_system_env_var() {
        let p = ExternalProvider {
            name: "test".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "https://api.openai.com".into(),
            api_key_env: "HOME".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::SuspiciousKeyEnv(_)));
    }

    #[test]
    fn test_external_provider_rejects_empty_key_env() {
        let p = ExternalProvider {
            name: "test".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "https://api.openai.com".into(),
            api_key_env: "".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::MissingKeyEnv));
    }

    #[test]
    fn test_external_provider_accepts_known_good_key_env() {
        let p = ExternalProvider {
            name: "ollama".into(),
            provider_type: ExternalProviderType::OllamaCompatible,
            base_url: "http://127.0.0.1:11434".into(),
            api_key_env: "OLLAMA_HOST".into(),
            models: vec![],
        };
        assert!(matches!(check_external_provider(&p), ExternalProviderRisk::Safe));
    }

    #[test]
    fn test_external_provider_is_safe_ok() {
        let p = ExternalProvider {
            name: "openai".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "https://api.openai.com".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            models: vec![],
        };
        assert!(p.is_safe().is_ok());
    }

    /// D-157: un proveedor creado desde la UI no declara `api_key_env` (la
    /// clave vive en el SecretStore). Sin vault es un rechazo; con vault,
    /// pasa — y la URL se sigue validando igual.
    #[test]
    fn d157_vault_secret_allows_empty_api_key_env() {
        let mut p = provider_with_url("https://api.example.com");
        p.api_key_env = String::new();
        assert!(
            matches!(check_external_provider(&p), ExternalProviderRisk::MissingKeyEnv),
            "sin clave en el vault, un api_key_env vacío sigue siendo un fallo"
        );
        assert!(matches!(
            check_external_provider_with_secret(&p, true),
            ExternalProviderRisk::Safe
        ));
        assert!(p.is_safe_with_vault(true).is_ok());
        assert!(p.is_safe().is_err());
    }

    /// El vault NO exime de las reglas anti-SSRF (D-157, criterio de José).
    #[test]
    fn d157_vault_secret_does_not_bypass_ssrf() {
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5:8080/",
            "http://192.168.1.10/",
            "http://[::ffff:169.254.169.254]/",
            "http://[fd00::1]:8080/",
        ] {
            let mut p = provider_with_url(url);
            p.api_key_env = String::new();
            assert!(
                matches!(
                    check_external_provider_with_secret(&p, true),
                    ExternalProviderRisk::DangerousUrl(_)
                ),
                "con clave en el vault también se rechaza {url}"
            );
        }
    }

    /// D-157: el arranque no borra un proveedor creado desde la UI (sin
    /// `api_key_env`) si su clave está en el SecretStore. La consulta al vault
    /// se inyecta, así que este test no toca keychain ni disco.
    #[test]
    fn d157_validate_all_keeps_providers_with_key_in_the_vault() {
        let mut cfg = TylluanConfig::default();
        let mut con_vault = provider_with_url("https://api.example.com");
        con_vault.name = "desde-ui".into();
        con_vault.api_key_env = String::new();
        let mut sin_clave = provider_with_url("https://api.example.com");
        sin_clave.name = "sin-clave".into();
        sin_clave.api_key_env = String::new();
        cfg.external_providers = vec![con_vault, sin_clave];

        ExternalProvider::validate_all_with(&mut cfg, |name| name == "desde-ui");

        let nombres: Vec<&str> = cfg
            .external_providers
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(nombres, vec!["desde-ui"]);
    }

    #[test]
    fn test_external_provider_is_safe_err() {
        let p = ExternalProvider {
            name: "evil".into(),
            provider_type: ExternalProviderType::OpenAICompatible,
            base_url: "http://169.254.169.254/latest".into(),
            api_key_env: "MY_API_KEY".into(),
            models: vec![],
        };
        assert!(p.is_safe().is_err());
    }

    // Regression test for the 2026-09-26 incident's follow-up: a #[serde(default)]
    // on an Option<T> field always deserializes to None when the key is absent,
    // regardless of what impl Default for the struct returns — editing only the
    // Default impl (as a first pass at this fix did) would NOT have changed the
    // real TOML-parsing behavior for an installation with no [night] section.
    // This locks in that the serde-level default function is what actually governs
    // a fresh/unspecified config, matching Buffy's verified finding that each
    // NightConsolidation phase already serializes through one Arc<Mutex<Connection>>
    // (see PhaseOrchestrator::run_all), so Some(2) captures the real available
    // concurrency without buying CPU contention for no wall-time gain.
    #[test]
    fn test_night_config_defaults_to_safe_parallelism_when_toml_section_absent() {
        let cfg: TylluanConfig = toml::from_str("").unwrap();
        assert_eq!(
            cfg.night.max_parallel_phases,
            Some(2),
            "an installation with no [night] section must default to a safe, bounded \
             parallelism cap, not None (unbounded) -- this is the exact incident regression"
        );
        assert_eq!(cfg.night.interval_secs, 1800);
    }

    #[test]
    fn test_night_config_explicit_override_still_works() {
        let toml_str = "[night]\nmax_parallel_phases = 8\n";
        let cfg: TylluanConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.night.max_parallel_phases, Some(8));
    }

    #[test]
    fn startup_overrides_cli_beats_env_and_file() {
        let mut cfg = TylluanConfig::default();
        cfg.nexus.port = 47004;
        cfg.nexus.host = "127.0.0.1".into();
        let args = vec![
            "tylluan-nexus".to_string(),
            "--port".to_string(),
            "48002".to_string(),
            "--host".to_string(),
            "192.168.1.10".to_string(),
        ];
        cfg.apply_startup_overrides(&args, Some("48001"), Some("10.0.0.5"));
        assert_eq!(cfg.nexus.port, 48002);
        assert_eq!(cfg.nexus.host, "192.168.1.10");
    }

    #[test]
    fn startup_overrides_env_beats_file() {
        let mut cfg = TylluanConfig::default();
        cfg.nexus.port = 47004;
        cfg.nexus.host = "127.0.0.1".into();
        cfg.apply_startup_overrides(&[], Some("48001"), Some("10.0.0.5"));
        assert_eq!(cfg.nexus.port, 48001);
        assert_eq!(cfg.nexus.host, "10.0.0.5");
    }

    #[test]
    fn startup_overrides_keep_file_without_env_or_cli() {
        let mut cfg = TylluanConfig::default();
        cfg.nexus.port = 47004;
        cfg.nexus.host = "127.0.0.1".into();
        cfg.apply_startup_overrides(&[], None, None);
        assert_eq!(cfg.nexus.port, 47004);
        assert_eq!(cfg.nexus.host, "127.0.0.1");
    }

    #[test]
    fn startup_overrides_invalid_env_falls_through_to_file() {
        let mut cfg = TylluanConfig::default();
        cfg.nexus.port = 47004;
        cfg.apply_startup_overrides(&[], Some("not-a-port"), None);
        assert_eq!(cfg.nexus.port, 47004);
    }

    #[test]
    fn startup_overrides_invalid_cli_falls_through_to_env() {
        let mut cfg = TylluanConfig::default();
        cfg.nexus.port = 47004;
        let args = vec![
            "tylluan-nexus".to_string(),
            "--port".to_string(),
            "nope".to_string(),
        ];
        cfg.apply_startup_overrides(&args, Some("48001"), None);
        assert_eq!(cfg.nexus.port, 48001);
    }

    /// D-42 regression: `--config` carga el fichero, pero NO puede borrar el
    /// `--port` que se aplica después. Antes, la recarga tardía del fichero
    /// dejaba el puerto del fichero y el operador no se enteraba.
    #[test]
    fn startup_overrides_cli_port_survives_config_flag() {
        let mut cfg: TylluanConfig = toml::from_str("[nexus]\nport = 47731\n").unwrap();
        let args = vec![
            "tylluan-nexus".to_string(),
            "--config".to_string(),
            "custom.toml".to_string(),
            "--port".to_string(),
            "47732".to_string(),
        ];
        cfg.apply_startup_overrides(&args, None, None);
        assert_eq!(cfg.nexus.port, 47732, "--port debe ganar a --config");
    }

    /// D-51: una BD nueva debe salir con busy_timeout armado (5000) y WAL.
    /// El orden importa: busy_timeout va antes que journal_mode para que el
    /// cambio a WAL espere si otra conexión está abriendo el fichero.
    #[test]
    fn open_db_sets_busy_timeout_before_wal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("d51-order.db");
        let conn = open_db(&db_path).expect("open_db");

        let busy_timeout: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .expect("busy_timeout");
        assert_eq!(busy_timeout, 5000, "busy_timeout debe ser 5000");

        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal_mode");
        assert_eq!(journal_mode.to_lowercase(), "wal", "journal_mode debe ser WAL");
    }

    /// T-DSH-81: 16 hilos abriendo el MISMO fichero nuevo en paralelo no deben
    /// ver error en `open_db` (antes, la carrera del `PRAGMA journal_mode=WAL`
    /// sobre un fichero nuevo perdía con SQLITE_BUSY/LOCKED y la apertura
    /// fallaba; de ahí los tests de auditoría inestables). 50 iteraciones con
    /// fichero limpio en cada una.
    #[test]
    fn concurrent_open_db_of_new_file_never_fails() {
        use std::sync::{Arc, Barrier};

        fn remove_db_files(path: &std::path::Path) {
            for suffix in ["", "-wal", "-shm"] {
                let mut candidate = path.to_path_buf().into_os_string();
                candidate.push(suffix);
                let _ = std::fs::remove_file(std::path::PathBuf::from(candidate));
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        for iteration in 0..50u32 {
            let path = dir.path().join(format!("concurrent_open_{iteration}.db"));
            remove_db_files(&path);
            let barrier = Arc::new(Barrier::new(16));
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let path = path.clone();
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        open_db(&path).map(|_| ())
                    })
                })
                .collect();
            let mut errors: Vec<String> = Vec::new();
            for handle in handles {
                match handle.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => errors.push(error.to_string()),
                    Err(_) => errors.push("el hilo entro en panico".to_string()),
                }
            }
            remove_db_files(&path);
            assert!(
                errors.is_empty(),
                "iteracion {iteration}: {} de 16 open_db fallaron: {errors:?}",
                errors.len()
            );
        }
    }
}


#[cfg(test)]
mod inference_points_tests {
    use super::*;

    #[test]
    fn default_points_are_local_and_valid() {
        let points = InferencePointsConfig::default();
        assert!(points.validate().is_empty(), "{:?}", points.validate());
        let json = points.public_json();
        assert_eq!(json["valid"], serde_json::json!(true));
        for name in ["decision", "grammar_judge", "sentinel", "chat"] {
            assert_eq!(json["points"][name]["provider"], "local_ephemeral");
            assert_eq!(json["points"][name]["locality"], "local");
            assert_eq!(json["points"][name]["cloud_enabled"], serde_json::json!(false));
        }
    }

    #[test]
    fn cloud_provider_without_opt_in_is_invalid() {
        let mut points = InferencePointsConfig::default();
        points.decision.provider = Some("openai_compatible".to_string());
        points.decision.endpoint = Some("https://api.example.com/v1".to_string());
        points.decision.api_key_env = Some("OPENAI_API_KEY".to_string());
        let errors = points.validate();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("cloud_enabled=false"), "{errors:?}");
    }

    #[test]
    fn cloud_provider_with_opt_in_endpoint_and_env_is_valid() {
        let mut points = InferencePointsConfig::default();
        points.chat.provider = Some("anthropic_compatible".to_string());
        points.chat.endpoint = Some("https://api.anthropic.com/v1".to_string());
        points.chat.api_key_env = Some("ANTHROPIC_API_KEY".to_string());
        points.chat.cloud_enabled = true;
        assert!(points.validate().is_empty(), "{:?}", points.validate());
        let json = points.public_json();
        assert_eq!(json["points"]["chat"]["locality"], "cloud");
        // La vista publica NUNCA contiene el valor de la clave, solo el nombre.
        let rendered = serde_json::to_string(&json).unwrap();
        assert!(rendered.contains("ANTHROPIC_API_KEY"));
        assert!(!rendered.to_lowercase().contains("sk-"));
    }

    #[test]
    fn systemone_loopback_is_local_and_needs_no_cloud_opt_in() {
        let mut points = InferencePointsConfig::default();
        points.sentinel.provider = Some("systemone_http".to_string());
        points.sentinel.endpoint = Some("http://127.0.0.1:8787/v1".to_string());
        assert!(points.validate().is_empty(), "{:?}", points.validate());
        let json = points.public_json();
        assert_eq!(json["points"]["sentinel"]["locality"], "local");
    }

    #[test]
    fn systemone_non_loopback_requires_cloud_opt_in() {
        let mut points = InferencePointsConfig::default();
        points.decision.provider = Some("systemone_http".to_string());
        points.decision.endpoint = Some("https://systemone.example.com/v1".to_string());
        let errors = points.validate();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("cloud_enabled=false"), "{errors:?}");
        assert_eq!(points.public_json()["points"]["decision"]["locality"], "cloud");

        points.decision.cloud_enabled = true;
        assert!(points.validate().is_empty(), "{:?}", points.validate());
    }

    #[test]
    fn unknown_provider_is_invalid() {
        let mut points = InferencePointsConfig::default();
        points.sentinel.provider = Some("magia".to_string());
        let errors = points.validate();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("proveedor desconocido"), "{errors:?}");
    }

    #[test]
    fn points_parse_from_toml_section() {
        let raw = r#"
            [points.decision]
            provider = "ollama_compatible"
            endpoint = "http://127.0.0.1:11434"
            model = "qwen2.5"
            cloud_enabled = true
        "#;
        let cfg: InferenceConfig = toml::from_str(raw).expect("parse");
        assert!(cfg.points.validate().is_empty(), "{:?}", cfg.points.validate());
        assert_eq!(cfg.points.decision.provider(), "ollama_compatible");
        assert_eq!(cfg.points.decision.model.as_deref(), Some("qwen2.5"));
    }
}


#[cfg(test)]
mod inference_points_persist_tests {
    use super::*;

    fn point(provider: &str, endpoint: &str, key_env: &str) -> InferencePointConfig {
        InferencePointConfig {
            provider: Some(provider.to_string()),
            endpoint: Some(endpoint.to_string()),
            model: Some("m".to_string()),
            api_key_env: Some(key_env.to_string()),
            cloud_enabled: true,
        }
    }

    const RAW: &str = r#"# comentario de cabecera
[nexus]
port = 47004

# seccion ajena que NO se debe tocar
[security.sentinel]
enabled = false
api_key = "sk-NO-TOCAR"

[inference.points.chat]
provider = "local_ephemeral"
endpoint = ""
model = ""
api_key_env = ""
cloud_enabled = false

[night]
interval_secs = 86400
"#;

    #[test]
    fn render_updates_only_target_section() {
        let p = point("openai_compatible", "https://api.example.com/v1", "OPENAI_API_KEY");
        let out = render_inference_point_section(RAW, "chat", &p);
        assert!(out.contains("[inference.points.chat]"));
        assert!(out.contains("provider = \"openai_compatible\""), "{out}");
        assert!(out.contains("endpoint = \"https://api.example.com/v1\""));
        assert!(out.contains("api_key_env = \"OPENAI_API_KEY\""));
        assert!(out.contains("cloud_enabled = true"));
        // Resto intacto (incluido el comentario y el secreto ajeno sin tocar).
        assert!(out.contains("# comentario de cabecera"));
        assert!(out.contains("[security.sentinel]"));
        assert!(out.contains("api_key = \"sk-NO-TOCAR\""));
        assert!(out.contains("[night]"));
        assert!(out.contains("interval_secs = 86400"));
        // Solo aparece una vez la seccion del punto.
        assert_eq!(out.matches("[inference.points.chat]").count(), 1);
    }

    #[test]
    fn render_appends_missing_section_without_touching_rest() {
        let raw = "[nexus]\nport = 47004\n";
        let p = point("systemone_http", "http://127.0.0.1:8787", "");
        let out = render_inference_point_section(raw, "decision", &p);
        assert!(out.contains("[inference.points.decision]"));
        assert!(out.contains("provider = \"systemone_http\""));
        assert!(out.contains("[nexus]"));
        assert!(out.contains("port = 47004"));
        // El render debe seguir siendo TOML valido.
        let _: toml::Value = toml::from_str(&out).expect("TOML valido");
    }

    #[test]
    fn persist_writes_atomically_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("t117_persist_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tylluan.toml");
        std::fs::write(&path, RAW).unwrap();

        let p = point("ollama_compatible", "http://127.0.0.1:11434", "");
        persist_inference_point(&path, "chat", &p).unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Value = toml::from_str(&written).expect("TOML valido tras persistir");
        let chat = &parsed["inference"]["points"]["chat"];
        assert_eq!(chat["provider"].as_str(), Some("ollama_compatible"));
        assert_eq!(chat["cloud_enabled"].as_bool(), Some(true));
        assert_eq!(
            parsed["security"]["sentinel"]["api_key"].as_str(),
            Some("sk-NO-TOCAR"),
            "el resto del fichero no se toca"
        );
        // Sin ficheros temporales huerfanos.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_never_writes_key_values_only_env_names() {
        let p = point("openai_compatible", "https://api.example.com/v1", "MY_KEY_ENV");
        let out = render_inference_point_section(RAW, "chat", &p);
        let section = out
            .split("[inference.points.chat]")
            .nth(1)
            .unwrap()
            .split('[')
            .next()
            .unwrap();
        assert!(section.contains("api_key_env = \"MY_KEY_ENV\""));
        assert!(!section.contains("sk-"), "la seccion no debe contener valores de clave");
    }
}


#[cfg(test)]
mod t130_runtime_config_tests {
    use super::*;

    #[test]
    fn runtime_shutdown_defaults_are_5s_and_no_force_exit() {
        let cfg = RuntimeConfig::default();
        assert_eq!(cfg.shutdown_timeout_ms, 5000);
        assert!(!cfg.shutdown_force_exit, "el corte duro no se activa por defecto");
        let root = TylluanConfig::default();
        assert_eq!(root.runtime.shutdown_timeout_ms, 5000);
        assert!(!root.runtime.shutdown_force_exit);
    }

    #[test]
    fn runtime_section_parses_from_toml() {
        let toml = "[runtime]\nshutdown_timeout_ms = 2500\nshutdown_force_exit = true\n";
        let cfg: TylluanConfig = toml::from_str(toml).expect("toml valido");
        assert_eq!(cfg.runtime.shutdown_timeout_ms, 2500);
        assert!(cfg.runtime.shutdown_force_exit);
    }
}


#[cfg(test)]
mod t136_reindex_delay_tests {
    use super::*;

    #[test]
    fn reindex_node_delay_default_is_200ms() {
        assert_eq!(MemoryConfig::default().reindex_node_delay_ms, 200);
        let cfg = TylluanConfig::default();
        assert_eq!(cfg.memory.reindex_node_delay_ms, 200, "default identico al comportamiento historico");
    }

    #[test]
    fn reindex_node_delay_parses_from_toml() {
        let toml = "[memory]\nreindex_node_delay_ms = 5\n";
        let cfg: TylluanConfig = toml::from_str(toml).expect("toml valido");
        assert_eq!(cfg.memory.reindex_node_delay_ms, 5);
        // sin la clave sigue en 200
        let cfg2: TylluanConfig = toml::from_str("[memory]\n").expect("toml valido");
        assert_eq!(cfg2.memory.reindex_node_delay_ms, 200);
    }
}


#[cfg(test)]
mod t138_reindex_config_tests {
    use super::*;

    #[test]
    fn reindex_defaults_are_identical_to_today() {
        let cfg = MemoryConfig::default();
        assert_eq!(cfg.reindex_nodes_per_tick, 100);
        assert_eq!(cfg.reindex_tick_secs, 600);
        assert!(cfg.reindex_skip_types.is_empty());
        let root = TylluanConfig::default();
        assert_eq!(root.memory.reindex_nodes_per_tick, 100);
        assert_eq!(root.memory.reindex_tick_secs, 600);
        assert!(root.memory.reindex_skip_types.is_empty());
    }

    #[test]
    fn reindex_keys_parse_from_toml() {
        let toml = "[memory]\nreindex_nodes_per_tick = 7\nreindex_tick_secs = 30\nreindex_skip_types = [\"session_digest\", \"routing_anchor\"]\n";
        let cfg: TylluanConfig = toml::from_str(toml).expect("toml valido");
        assert_eq!(cfg.memory.reindex_nodes_per_tick, 7);
        assert_eq!(cfg.memory.reindex_tick_secs, 30);
        assert_eq!(cfg.memory.reindex_skip_types, vec!["session_digest".to_string(), "routing_anchor".to_string()]);
    }

    /// U-HUB-PRUEBA (ronda2): `[security.external_mcp]
    /// explicit_precedence` — sin clave vale true (configs existentes
    /// intactas), con false vale false, y convive con la lista
    /// top-level `[[external_mcp]]` sin pisarla.
    #[test]
    fn external_mcp_explicit_precedence_parseo() {
        let sin_clave: TylluanConfig =
            toml::from_str("[security]\n").expect("config existente sin la clave");
        assert!(
            sin_clave.security.external_mcp.explicit_precedence,
            "sin clave, el defecto es true"
        );

        let apagado: TylluanConfig = toml::from_str(
            "[security.external_mcp]\nexplicit_precedence = false\n",
        )
        .expect("interruptor apagado por el operador");
        assert!(!apagado.security.external_mcp.explicit_precedence);

        let con_servidores: TylluanConfig = toml::from_str(
            "[[external_mcp]]\nname = \"craft\"\n\n\
             [security.external_mcp]\nexplicit_precedence = false\n",
        )
        .expect("la lista de servidores y la palanca conviven");
        assert_eq!(con_servidores.external_mcp.len(), 1);
        assert_eq!(con_servidores.external_mcp[0].name, "craft");
        assert!(!con_servidores.security.external_mcp.explicit_precedence);
    }

    /// D-96: the matrix is disabled by default, so existing installs keep their
    /// access; when enabled it denies by default and only lets declared pairs
    /// through.
    #[test]
    fn d96_external_acl_matrix() {
        use super::ExternalAclConfig;
        use std::collections::HashMap;

        let disabled = ExternalAclConfig::default();
        assert!(disabled.allows(Some("deep"), "github"));
        assert!(disabled.allows(None, "github"));

        let mut agents = HashMap::new();
        agents.insert("deep".to_string(), vec!["github".to_string()]);
        agents.insert("mimo".to_string(), vec!["*".to_string()]);
        let enabled = ExternalAclConfig {
            enabled: true,
            agents,
        };

        assert!(enabled.allows(Some("deep"), "github"), "declared pair");
        assert!(!enabled.allows(Some("deep"), "slack"), "undeclared server");
        assert!(!enabled.allows(Some("buffy"), "github"), "undeclared agent");
        assert!(enabled.allows(Some("mimo"), "slack"), "wildcard server list");
        assert!(!enabled.allows(None, "github"), "anonymous is denied by default");
        assert!(!enabled.allows(Some("  "), "github"), "blank agent counts as anonymous");

        let mut with_anon = enabled.clone();
        with_anon
            .agents
            .insert("anonymous".to_string(), vec!["github".to_string()]);
        assert!(with_anon.allows(None, "github"), "anonymous can be listed");

        let mut any_agent = enabled.clone();
        any_agent
            .agents
            .insert("*".to_string(), vec!["slack".to_string()]);
        assert!(any_agent.allows(Some("buffy"), "slack"), "wildcard agent key");
    }
    /// D230 (T4793): la base que se inyecta a los guilds nunca puede apuntar a
    /// "todas las interfaces" ni dejar de ser una URL con puerto.
    #[test]
    fn d230_kernel_base_url_mapea_wildcard_y_respeta_hosts() {
        assert_eq!(kernel_base_url("0.0.0.0", 47925), "http://127.0.0.1:47925");
        assert_eq!(kernel_base_url("::", 47925), "http://127.0.0.1:47925");
        assert_eq!(kernel_base_url("", 47004), "http://127.0.0.1:47004");
        assert_eq!(kernel_base_url("127.0.0.1", 47925), "http://127.0.0.1:47925");
        assert_eq!(kernel_base_url("192.168.1.7", 47004), "http://192.168.1.7:47004");
        assert_eq!(kernel_base_url("::1", 47925), "http://[::1]:47925");
    }

}
    /// H-HER-D-06 (T4801): el entorno es del PROCESO y los tests corren en paralelo, asi
    /// que dos tests que tocan `KERNEL_BASE` se pisan (medido: uno veia el valor del otro).
    /// Restaurar no basta; hay que serializar.
    #[cfg(test)]
    static ENV_KERNEL_BASE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// H-HER-D-06 (T4801): guarda y **restaura** el valor previo de la variable.
    #[cfg(test)]
    struct EnvGuard(&'static str, Option<String>);
    #[cfg(test)]
    #[cfg(test)]
    impl EnvGuard {
        fn quitar(k: &'static str) -> Self {
            let previo = std::env::var(k).ok();
            unsafe { std::env::remove_var(k) };
            Self(k, previo)
        }
        fn poner(k: &'static str, v: &str) -> Self {
            let previo = std::env::var(k).ok();
            unsafe { std::env::set_var(k, v) };
            Self(k, previo)
        }
    }
    #[cfg(test)]
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => unsafe { std::env::set_var(self.0, v) },
                None => unsafe { std::env::remove_var(self.0) },
            }
        }
    }

    /// D230 v3: la prioridad es explicita: operador > config > runtime.
    /// MUTACION (H-HER-D-05): si el resolver devuelve None con una fuente
    /// presente, este test se pone ROJO.
    #[test]
    fn d230v3_el_resolver_nunca_pierde_una_fuente_presente() {
        let op = Some("http://127.0.0.1:49001".to_string());
        let cfg = Some("http://127.0.0.1:49002".to_string());
        let rt = Some("http://127.0.0.1:49003".to_string());

        assert_eq!(kernel_base_de_fuentes(op.clone(), cfg.clone(), rt.clone()).as_deref(), op.as_deref());
        assert_eq!(kernel_base_de_fuentes(None, cfg.clone(), rt.clone()).as_deref(), cfg.as_deref());
        assert_eq!(kernel_base_de_fuentes(None, None, rt.clone()).as_deref(), rt.as_deref());
        // vacios o en blanco no cuentan, pero no tapan a la siguiente fuente
        assert_eq!(kernel_base_de_fuentes(Some("  ".into()), cfg.clone(), None).as_deref(), cfg.as_deref());
        // y solo sin ninguna fuente devuelve None (el llamador debe abortar)
        assert!(kernel_base_de_fuentes(None, None, None).is_none());
    }

    /// D230 v4 (T4804): el puerto BOUND manda sobre el declarado. Antes, con
    /// `OnceLock`, la captura temprana (config) ganaba y la del bind se perdia.
    #[test]
    fn d230v4_el_runtime_se_puede_refinar_y_gana_el_ultimo() {
        let _lk = ENV_KERNEL_BASE.lock().unwrap_or_else(|e| e.into_inner());
        set_kernel_base_runtime("http://127.0.0.1:49100");
        assert_eq!(kernel_base_runtime().as_deref(), Some("http://127.0.0.1:49100"));
        set_kernel_base_runtime("http://127.0.0.1:49101");
        assert_eq!(kernel_base_runtime().as_deref(), Some("http://127.0.0.1:49101"));
        // y una cadena vacia no borra lo que ya habia
        set_kernel_base_runtime("   ");
        assert_eq!(kernel_base_runtime().as_deref(), Some("http://127.0.0.1:49101"));
    }
    /// D230 v3: en un kernel vivo SIEMPRE hay base — el fail-open de H-HER-D-05
    /// (config bloqueado -> variable omitida -> guild a 47004) no puede repetirse.
    #[test]
    fn d230v3_el_launcher_env_siempre_lleva_kernel_base() {
        let _lk = ENV_KERNEL_BASE.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvGuard::quitar(KERNEL_BASE_ENV);
        set_kernel_base_runtime("http://127.0.0.1:47777");
        let base = guild_launcher_env("")
            .into_iter()
            .find(|(k, _)| k == KERNEL_BASE_ENV)
            .map(|(_, v)| v);
        assert!(base.is_some(), "H-HER-D-05: sin KERNEL_BASE el guild cae a 47004");
        let base = base.unwrap();
        assert!(base.starts_with("http://"), "base sin esquema: {base}");
        assert!(base.rsplit(':').next().unwrap().parse::<u16>().is_ok(), "base sin puerto: {base}");
    }

    /// Y si el operador la fija, gana la suya.
    #[test]
    fn d230v3_el_operador_manda_sobre_el_config() {
        let _lk = ENV_KERNEL_BASE.lock().unwrap_or_else(|e| e.into_inner());
        let _g = EnvGuard::poner(KERNEL_BASE_ENV, "http://127.0.0.1:49000");
        let base = guild_launcher_env("")
            .into_iter()
            .find(|(k, _)| k == KERNEL_BASE_ENV)
            .map(|(_, v)| v);
        assert_eq!(base.as_deref(), Some("http://127.0.0.1:49000"));
    }

/// Y-01 (P0, T5222): la exposicion del token en Windows.
///
/// Los dos SDDL de abajo son **reales**, capturados en la maquina del operador el 24-nov:
/// uno de un fichero recien creado (ACL heredada) y otro tras `icacls /inheritance:r`.
#[cfg(test)]
mod y01_tests {
    use super::*;

    const SDDL_HEREDADO: &str = concat!(
        "O:S-1-5-21-2358370107-639506486-1284138689-1001",
        "G:S-1-5-21-2358370107-639506486-1284138689-1001",
        "D:(A;ID;FA;;;BA)(A;ID;FA;;;SY)(A;ID;0x1301bf;;;AU)(A;ID;0x1200a9;;;BU)"
    );

    const SDDL_ENDURE_CIDO: &str = concat!(
        "O:S-1-5-21-2358370107-639506486-1284138689-1001",
        "G:S-1-5-21-2358370107-639506486-1284138689-1001",
        "D:PAI(A;;FA;;;SY)(A;;FA;;;S-1-5-21-2358370107-639506486-1284138689-1001)"
    );

    #[test]
    fn y01_la_acl_heredada_es_abierta() {
        assert!(
            sddl_is_too_open(SDDL_HEREDADO),
            "AU/BU en la DACL = cualquiera con sesion puede leer y sobrescribir"
        );
    }

    #[test]
    fn y01_la_acl_endurecida_no_es_abierta() {
        assert!(
            !sddl_is_too_open(SDDL_ENDURE_CIDO),
            "solo SYSTEM y el usuario: no debe avisar"
        );
    }

    #[test]
    fn y01_todas_las_aplicaciones_y_capacidades_son_abiertas() {
        // D5011c: SDDL sintetico pero con la forma exacta de Windows. AC = ALL APPLICATION PACKAGES.
        assert!(sddl_is_too_open("D:PAI(A;;FA;;;SY)(A;;0x1200a9;;;AC)"));
        assert!(sddl_is_too_open(
            "D:PAI(A;;FA;;;SY)(A;;0x1200a9;;;S-1-15-3-1024-1065365936-1281604716)"
        ));
    }

    #[test]
    fn y01_sin_dacl_no_se_da_por_buena() {
        assert!(sddl_is_too_open("O:S-1-5-21-1G:S-1-5-21-1"));
        assert!(sddl_is_too_open(""));
    }

    /// Integracion real (solo Windows): un fichero nuevo queda con DACL cerrada.
    #[test]
    fn y01_endurece_lo_que_crea() {
        // Misma cuenta de tests en Linux y en Windows (el gate de recuentos lo exige):
        // el test existe siempre y solo su cuerpo es de Windows.
        #[cfg(windows)]
        y01_endurece_cuerpo();
    }

    #[test]
    fn ah01_un_secreto_creado_por_otro_codigo_tambien_se_cierra() {
        // Misma cuenta de tests en Linux y Windows: solo el cuerpo es de Windows.
        #[cfg(windows)]
        ah01_cuerpo();
    }

    #[cfg(windows)]
    fn ah01_cuerpo() {
        // identity.key lo escribe tylluan-link con std::fs: hereda la ACE abierta de la carpeta.
        let dir = std::env::temp_dir().join("tylluan_ah01_identidad_abierta");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear carpeta de prueba");
        let concedido = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
            .arg(&dir)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)R"])
            .output()
            .expect("ejecutar icacls");
        assert!(concedido.status.success(), "no pude abrir la carpeta de prueba");
        let p = dir.join("identity.key");
        std::fs::write(&p, "semilla-de-prueba").expect("escribir como lo hace tylluan-link");
        let antes = sddl_of(&p).expect("Get-Acl funciona en esta maquina");
        assert!(
            sddl_is_too_open(&antes),
            "control: el fichero creado por otro codigo debe nacer abierto, SDDL: {antes}"
        );
        harden_new_secret(&p);
        let despues = sddl_of(&p).expect("Get-Acl funciona en esta maquina");
        assert!(
            !sddl_is_too_open(&despues),
            "harden_new_secret debe cerrar el fichero, SDDL: {despues}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn y01_endurece_cuerpo() {
        // D5011c (TL): el test anterior creaba el fichero en una carpeta temporal cuya ACL ya era
        // cerrada, asi que daba igual cortar o no la herencia (la mutacion /inheritance:r ->
        // /inheritance:e sobrevivia). Aqui la carpeta lleva una ACE HEREDABLE abierta para
        // BUILTIN\Usuarios (S-1-5-32-545), que es lo que tiene la raiz de E: hoy.
        let dir = std::env::temp_dir().join("tylluan_y01_endurece_abierta");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear carpeta de prueba");
        let concedido = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
            .arg(&dir)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)R"])
            .output()
            .expect("ejecutar icacls");
        assert!(concedido.status.success(), "no pude abrir la carpeta de prueba");

        // CONTROL: un fichero normal creado dentro hereda la ACE abierta. Si esto no es "abierto"
        // el escenario no representa el problema y el test no probaria nada.
        let normal = dir.join("normal.txt");
        std::fs::write(&normal, "x").expect("escribir fichero normal");
        let sddl_normal = sddl_of(&normal).expect("Get-Acl funciona en esta maquina");
        assert!(
            sddl_is_too_open(&sddl_normal),
            "control: un fichero normal debe heredar la ACE abierta, SDDL: {sddl_normal}"
        );

        // EL SECRETO, en la misma carpeta, debe quedar cerrado.
        let p = dir.join("token_nuevo.txt");
        write_secret_file(&p, "token-de-prueba").expect("escribir secreto");
        let sddl = sddl_of(&p).expect("Get-Acl funciona en esta maquina");
        assert!(
            !sddl_is_too_open(&sddl),
            "el secreto debe quedar cerrado aunque la carpeta herede una ACE abierta, SDDL: {sddl}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// D5011b (T5230): una ruta con `'` o `;` no puede convertirse en codigo de PowerShell.
#[cfg(test)]
mod d5011b_tests {
    use super::*;

    #[test]
    fn d5011b_las_comillas_simples_se_duplican() {
        let malo = "O'Brien; Remove-Item C:/x -Recurse";
        let citado = ps_single_quote(malo);
        assert!(citado.starts_with('\'') && citado.ends_with('\''), "{citado}");
        let dentro = &citado[1..citado.len() - 1];
        let mut it = dentro.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\'' {
                assert_eq!(it.next(), Some('\''), "comilla sin duplicar en {dentro:?}");
            }
        }
        assert!(dentro.contains("O''Brien"), "{dentro}");
    }

    #[test]
    fn d5011b_una_ruta_normal_no_cambia() {
        assert_eq!(ps_single_quote("E:/tylluan/data"), "'E:/tylluan/data'");
        assert_eq!(ps_single_quote(""), "''");
    }

    /// Prueba real (solo Windows): PowerShell devuelve el literal, no lo ejecuta.
    #[test]
    fn d5011b_powershell_no_ejecuta_lo_que_hay_en_la_ruta() {
        #[cfg(windows)]
        d5011b_powershell_cuerpo();
    }

    #[cfg(windows)]
    fn d5011b_powershell_cuerpo() {
        let malo = "a'; Write-Output PWNED-SI-SE-EJECUTA; $x = 'b";
        let script = format!("Write-Output {}", ps_single_quote(malo));
        let salida = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .expect("powershell disponible");
        let txt = String::from_utf8_lossy(&salida.stdout);
        assert_eq!(
            txt.trim(),
            malo,
            "PowerShell debe tratar la ruta como DATO; si ejecuto algo, esto no cuadra"
        );
    }
}

/// D5012 / H-HER-AB-05 (P0, T5266): el DATA_DIR **nuevo** nace cerrado y **sus hijos heredan el
/// cierre** (`(OI)(CI)`), y uno que ya existe **no se toca**.
///
/// El escenario **abre a proposito** el padre con la ACE heredable que tiene la raiz de `E:` hoy
/// (`*S-1-5-32-545:(OI)(CI)R`, BUILTIN\Usuarios por SID para no depender del idioma). En `%TEMP%`
/// a secas no serviria: su ACL ya es cerrada, el test pasaria sin probar nada y las mutaciones
/// sobrevivia — el error exacto que se corrigio en `y01_endurece_lo_que_crea` (D5011c).
#[cfg(test)]
mod d5012_tests {
    // Solo se usa en los cuerpos #[cfg(windows)]: en Linux sobraria y CI (-Dwarnings) lo rechaza.
    #[cfg(windows)]
    use super::*;

    /// Abre un directorio de prueba con la ACE heredable de BUILTIN\Usuarios (lo que hereda `E:`).
    #[cfg(windows)]
    fn abrir_padre(dir: &Path) {
        let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
            .arg(dir)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)R"])
            .output()
            .expect("ejecutar icacls");
        assert!(salida.status.success(), "no pude abrir el directorio de prueba");
    }

    #[test]
    fn d5012_un_dir_nuevo_cierra_y_sus_hijos_heredan() {
        // El test existe siempre; solo el cuerpo es de Windows (paridad de recuentos, gate CI).
        #[cfg(windows)]
        d5012_cuerpo_nuevo();
    }

    #[cfg(windows)]
    fn d5012_cuerpo_nuevo() {
        let base = std::env::temp_dir().join(format!("tylluan_d5012_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta de prueba");
        abrir_padre(&base);

        // CONTROL: un directorio normal creado dentro hereda lo abierto. Si esto no estuviera
        // abierto el escenario no representa el problema y el test no probaria nada.
        let normal = base.join("normal");
        std::fs::create_dir_all(&normal).expect("crear dir normal");
        let sddl_normal = sddl_of(&normal).expect("Get-Acl funciona en esta maquina");
        assert!(
            sddl_is_too_open(&sddl_normal),
            "control: un dir normal debe heredar la ACE abierta, SDDL: {sddl_normal}"
        );

        // EL DATA_DIR, creado por la funcion, debe quedar cerrado pese al padre abierto.
        let dir = base.join("data");
        ensure_private_data_dir(&dir).expect("crear el DATA_DIR");
        let sddl_dir = sddl_of(&dir).expect("Get-Acl del DATA_DIR");
        assert!(
            !sddl_is_too_open(&sddl_dir),
            "el DATA_DIR nuevo debe quedar cerrado aunque el padre este abierto, SDDL: {sddl_dir}"
        );
        // Y el cierre tiene que ser HEREDABLE: sin (OI)(CI) las bases de dentro no lo heredan.
        assert!(
            sddl_dir.contains("OICI"),
            "la DACL del DATA_DIR debe llevar (OI)(CI) para que las bases hereden el cierre: {sddl_dir}"
        );

        // Esto es H-HER-AB-05 en lo que es: una base creada DENTRO nace cerrada.
        let db = dir.join("silva.db");
        std::fs::write(&db, "x").expect("crear la base");
        let sddl_db = sddl_of(&db).expect("Get-Acl de la base");
        assert!(
            !sddl_is_too_open(&sddl_db),
            "la base creada dentro debe heredar el cierre, SDDL: {sddl_db}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn d5012_un_dir_existente_no_se_toca() {
        // Decis de Jose (T5266): nada de reescribir ACLs de lo que ya existe.
        #[cfg(windows)]
        d5012_cuerpo_existente();
    }

    #[cfg(windows)]
    fn d5012_cuerpo_existente() {
        let base = std::env::temp_dir().join(format!("tylluan_d5012_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta de prueba");
        abrir_padre(&base);
        let antes = sddl_of(&base).expect("Get-Acl antes");
        assert!(
            sddl_is_too_open(&antes),
            "precondicion: el dir existente debe estar abierto: {antes}"
        );
        ensure_private_data_dir(&base).expect("no debe fallar con un dir existente");
        let despues = sddl_of(&base).expect("Get-Acl despues");
        assert_eq!(antes, despues, "un DATA_DIR que ya existia no cambia de ACL");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// D5013 (AH01-R1 y AH01-R3 del informe `REVISION_AH01_2026-11-25.md`, T5275):
///
/// - **R1**: la semilla de `.tylluan-db-key` (de la que sale, vía `derive_key_argon2`, la clave
///   de TODAS las bases cifradas) se escribía con `fs::write` pelada: bajo un padre abierto nacía
///   legible/escribible para `Usuarios` y `Autenticados`.
/// - **R3**: `harden_secret_windows` devolvía `Ok(...)` en los dos caminos de fallo, así que
///   `harden_new_secret` imprimía el aviso con `info!` y un arranque que **no** endureció nada
///   se leía como un OK. Además no se auto-verificaba.
///
/// Escenario igual que `d5012_tests`: el padre se **abre a propósito** con la ACE heredable de
/// BUILTIN\Usuarios por SID (independiente del idioma). Sin ese padre abierto el test pasaría
/// sin probar nada — el error que se corrigió en `y01_endurece_lo_que_crea` (D5011c).
#[cfg(test)]
mod d5013_tests {
    // Solo se usa en los cuerpos #[cfg(windows)]: en Linux sobraria y CI (-Dwarnings) lo rechaza.
    #[cfg(windows)]
    use super::*;

    /// Abre un directorio de prueba con la ACE heredable de BUILTIN\Usuarios (lo que hereda `E:`).
    #[cfg(windows)]
    fn abrir_padre(dir: &Path) {
        let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
            .arg(dir)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)R"])
            .output()
            .expect("ejecutar icacls");
        assert!(salida.status.success(), "no pude abrir el directorio de prueba");
    }

    #[test]
    fn d5013_la_db_key_nace_cerrada_aunque_el_padre_esta_abierto() {
        // El test existe siempre; solo el cuerpo es de Windows (paridad de recuentos, gate CI).
        #[cfg(windows)]
        d5013_cuerpo_db_key();
    }

    #[cfg(windows)]
    fn d5013_cuerpo_db_key() {
        let base = std::env::temp_dir().join(format!("tylluan_d5013_a_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta de prueba");
        abrir_padre(&base);

        // Un DATA_DIR creado con el mkdir pelado (el caso real de quien ya tenia la carpeta
        // antes de D5012) debe quedar ABIERTO: sin esta precondicion el test no prueba nada.
        let dir = base.join("data");
        std::fs::create_dir_all(&dir).expect("crear el data dir a pelo");
        let sddl_dir = sddl_of(&dir).expect("Get-Acl del data dir");
        assert!(
            sddl_is_too_open(&sddl_dir),
            "precondicion: el data dir debe partir abierto, SDDL: {sddl_dir}"
        );

        let clave = file_based_key_fallback(&dir).expect("generar la clave de la base");
        assert_eq!(clave.len(), 64, "la clave derivada son 32 bytes en hexadecimal");

        let key_path = dir.join(".tylluan-db-key");
        let sddl_key = sddl_of(&key_path).expect("Get-Acl de la db-key");
        assert!(
            !sddl_is_too_open(&sddl_key),
            "R1: la semilla de la clave de todas las bases no puede heredar el padre abierto, SDDL: {sddl_key}"
        );

        // El formato en disco NO cambia: sigue los 32 bytes crudos que lee la rama de arriba.
        let seed = std::fs::read(&key_path).expect("leer la semilla");
        assert_eq!(seed.len(), 32, "la semilla sigue siendo 32 bytes crudos");

        // Y reejecutar no puede tocar la ACL de una clave que ya existe (decisión de José T5266).
        let antes = sddl_of(&key_path).expect("Get-Acl antes");
        let _ = file_based_key_fallback(&dir).expect("releer la clave existente");
        assert_eq!(
            antes,
            sddl_of(&key_path).expect("Get-Acl despues"),
            "una db-key que ya existia no se re-endurece"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn d5013_endurecer_que_no_cierra_devuelve_err() {
        #[cfg(windows)]
        d5013_cuerpo_icacls_miente();
    }

    #[cfg(windows)]
    fn d5013_cuerpo_icacls_miente() {
        // Medido en esta maquina: `icacls /inheritance:r /grant:r ...` corta la HERENCIA pero
        // respeta una ACE **explicita** de `Autenticados` (S-1-5-11) y sale con codigo 0 diciendo
        // «procesado correctamente». Es el caso por el que R3 existe: el codigo viejo lo daba
        // por bueno y lo imprimia con `info!`.
        let base = std::env::temp_dir().join(format!("tylluan_d5013_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta de prueba");
        let fichero = base.join("secreto.txt");
        fs::write(&fichero, "semilla").expect("crear el fichero");

        let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
            .arg(&fichero)
            .args(["/grant", "*S-1-5-11:F"])
            .output()
            .expect("ejecutar icacls");
        assert!(salida.status.success(), "no pude abrir el fichero de prueba");
        let antes = sddl_of(&fichero).expect("Get-Acl antes");
        assert!(sddl_is_too_open(&antes), "precondicion: {antes}");

        let r = harden_secret_windows(&fichero);
        match r {
            Ok(msg) => panic!(
                "R3: icacls salio con 0 y la DACL sigue abierta; no puede ser un Ok: {msg}"
            ),
            Err(e) => {
                let txt = e.to_string();
                assert!(
                    txt.contains("sigue abierta"),
                    "el error debe decir que la DACL sigue abierta: {txt}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn d5013_endurecer_cuando_icacls_falla_devuelve_err() {
        #[cfg(windows)]
        d5013_cuerpo_icacls_falla();
    }

    #[cfg(windows)]
    fn d5013_cuerpo_icacls_falla() {
        // Ruta que no existe: icacls sale con codigo 2 (medido). Antes devolvia Ok con el
        // texto «icacls devolvio …: el fichero queda con la ACL heredada» y el arranque lo
        // imprimia como un mensaje normal.
        let base = std::env::temp_dir().join(format!("tylluan_d5013_c_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta de prueba");
        let inexistente = base.join("no-hay-fichero.txt");

        let e = harden_secret_windows(&inexistente)
            .expect_err("R3: si icacls falla, endurecer tiene que devolver Err");
        let txt = e.to_string();
        assert!(
            txt.contains("icacls devolvio") && txt.contains("ACL heredada"),
            "el error debe explicar que icacls fallo y el fichero queda heredado: {txt}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

// ─── NOD-A: tests de SandboxConfig (docker_command, user, cpus, pids_limit) ──
#[cfg(test)]
mod sandbox_nod_a_tests {
    use super::*;
    use crate::registry::sandbox_args::validate_docker_command;

    #[test]
    fn sandbox_docker_command_por_defecto_es_docker() {
        assert_eq!(
            SandboxConfig::default().docker_command,
            vec!["docker".to_string()]
        );
    }

    #[test]
    fn sandbox_defaults_por_defecto() {
        let sb = SandboxConfig::default();
        assert_eq!(sb.user, "1000:1000");
        assert_eq!(sb.cpus, "2");
        assert_eq!(sb.pids_limit, 256);
        assert_eq!(sb.image, "python:3.12-slim");
        assert_eq!(sb.memory, "512m");
    }

    #[test]
    fn sandbox_toml_sin_campos_nuevos_tiene_defaults() {
        let toml_str = r#"
[security.sandbox]
enabled = true
profile = "strict"
image = "python:3.12-slim"
memory = "512m"
network = false
timeout_secs = 30
"#;
        let cfg: TylluanConfig = toml::from_str(toml_str).expect("TOML debe parsear");
        let sb = cfg.security.sandbox;
        assert_eq!(sb.docker_command, vec!["docker".to_string()]);
        assert_eq!(sb.user, "1000:1000");
        assert_eq!(sb.cpus, "2");
        assert_eq!(sb.pids_limit, 256);
        assert!(sb.enabled);
        assert!(sb.profile.is_strict());
    }

    #[test]
    fn sandbox_wsl_con_distro_valida_pasa() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox".to_string(),
            "--user".to_string(),
            "root".to_string(),
            "--exec".to_string(),
            "docker".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_ok(), "{cmd:?}");
    }

    #[test]
    fn sandbox_wsl_con_distro_tylluan_sandbox_punto_y_coma_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox;rm".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn sandbox_wsl_con_distro_otra_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "otra-distro".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn sandbox_wsl_con_argumento_dollar_paren_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox".to_string(),
            "$(rm -rf /)".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn sandbox_docker_comando_con_punto_y_coma_no_valida() {
        let cmd = vec!["docker".to_string(), "run;rm".to_string()];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn sandbox_docker_plano_valida() {
        assert!(validate_docker_command(&["docker".to_string()]).is_ok());
    }
}

// ─── Tests for U-PANEL-PERMISOS-OPE: bash_interpreters_env ─────────────────────

#[cfg(test)]
mod bash_interpreters_tests {
    use super::*;

    /// Test that bash_interpreters_env returns the env var for bash+allow=true.
    /// This is the POSITIVE case: mutation will remove the condition and this fails.
    #[test]
    fn test_bash_interpreters_env_bash_plus_true() {
        let result = bash_interpreters_env("bash", true);
        assert_eq!(
            result,
            Some(("TYLLUAN_BASH_ALLOW_INTERPRETERS".to_string(), "1".to_string())),
            "bash+guild+allow=true must return the env var tuple"
        );
    }

    /// Test that bash_interpreters_env returns None for bash+allow=false.
    /// The gate still allows the function to be called, but no var is injected.
    #[test]
    fn test_bash_interpreters_env_bash_plus_false() {
        let result = bash_interpreters_env("bash", false);
        assert!(
            result.is_none(),
            "bash+guild+allow=false must return None (interpreters not enabled)"
        );
    }

    /// Test that bash_interpreters_env returns None for non-bash guilds.
    /// Even with allow=true, only the bash guild gets the interpreters env var.
    #[test]
    fn test_bash_interpreters_env_other_guild_plus_true() {
        for guild in ["memory", "filesystem", "git", "python", "vision", "code"] {
            let result = bash_interpreters_env(guild, true);
            assert!(
                result.is_none(),
                "guild '{guild}' with allow=true must return None (only bash gets interp)"
            );
        }
    }

    /// Test that bash_interpreters_env returns None for empty guild name.
    #[test]
    fn test_bash_interpreters_env_empty_guild() {
        assert!(
            bash_interpreters_env("", true).is_none(),
            "empty guild name must return None"
        );
    }
}
