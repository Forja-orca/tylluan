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

// `toml::Value` (untyped) para las dos secciones heredadas que se aceptan pero
// no se usan: [proxy.wsl] y [tui]. deny_unknown_fields se conserva en la raiz,
// asi que cualquier otra errata sigue fallando al arrancar.
use toml::Value;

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

/// Sección legada documentada en el ejemplo (`[performance]`): se
/// conserva sin romper configs viejas, pero sus claves también son
/// cerradas — una errata ahí tampoco arranca en silencio.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyPerformanceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reindex_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decay_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_interval_secs: Option<u64>,
}

/// Root configuration structure, parsed from `tylluan.toml`.
///
/// C34 (revisión ciclo 2): raíz cerrada — `[securty]` ya no arranca en
/// silencio con la seguridad que el operador creía puesta apagada. La
/// única legada documentada, `[performance]`, tiene su campo y sigue
/// pasando; el resto de secciones del ejemplo ya eran campos.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(Default)]
#[serde(deny_unknown_fields)]
pub struct TylluanConfig {
    /// Legada documentada: ver [`LegacyPerformanceConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance: Option<LegacyPerformanceConfig>,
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

    /// Secciones heredadas de tylluan.toml pre-oleada 5: se aceptan (para no
    /// romper configs viejas con [proxy.wsl] o [tui]) pero se ignoran por
    /// completo. deny_unknown_fields se conserva en la raiz, con lo que
    /// cualquier otra errata (p. ej. [securitty]) sigue fallando al arrancar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui: Option<Value>,
    /// `[sandbox.default]`: lo escribio el instalador hasta v0.17.4 y nunca
    /// lo leyo nadie. Sin esto, actualizar deja el kernel sin arrancar. Solo
    /// esa forma: el sandbox real es `[security.sandbox]`, y aceptar aqui
    /// cualquier cosa dejaria creer protegido a quien se equivoque de sitio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<RetiredSandbox>,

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

    /// Oleada 4 E/F/G: engaño defensivo, shell-red y equipo-incidente.
    /// Interruptores en lenguaje llano; defectos prudentes (solo avisar,
    /// solo esta máquina). Ver security::defense_shell.
    #[serde(default)]
    pub defense: crate::security::defense_shell::DefenseConfig,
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
    // AISLAMIENTO (TL 27-dic): con carpeta de datos propia la auditoría vive
    // dentro de ella; sin ella, el histórico `./data/audit` exacto. Un
    // `audit_dir` explícito en el TOML del operador manda siempre.
    match explicit_data_dir() {
        Some(dir) => dir.join("audit").to_string_lossy().into_owned(),
        None => "./data/audit".to_string(),
    }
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
#[serde(deny_unknown_fields)]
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
    /// Circulo Nebula entre hogares (oleada3-D): puerta de autorizacion de
    /// la replicacion/dispatch entre hogares. Interruptores del operador
    /// en llano, en `tylluan.toml`:
    ///
    /// ```toml
    /// [federation.circle]
    /// enabled = true              # defecto: sin seccion o false = no manda
    /// shared_spaces = ["familia"] # que puede replicarse; vacio = nada
    /// # allow_dangerous_dispatch = false  # puerta dura bash/filesystem/code
    /// [[federation.circle.members]]
    /// name = "casa-b"             # miembro; groups/revoked/cert_not_after_unix opcionales
    /// peer = "casa-b"             # par de federacion autenticado ligado (defecto: name)
    /// ```
    ///
    /// Sin seccion o con `enabled = false` la federacion sigue como
    /// siempre (permisos por par, sin friccion). Encendido, solo replican
    /// los miembros ligados a un par autenticado, solo los
    /// `shared_spaces` tambien concedidos a ese par, y el dispatch remoto
    /// exige la lista del par (peligroso: ademas
    /// `allow_dangerous_dispatch`). La lectura/escritura local no se toca.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circle: Option<tylluan_common::nebula_circle::Circle>,
    /// B28 (pentest oleada 3) — interruptor del operador «permitir
    /// replicación transitiva». El circulo de pares aprobados es el
    /// territorio; reenviar lo recibido a otro par es cruzar de un
    /// territorio a otro y solo lo decide el operador. Apagado por
    /// defecto: lo que un par te
    /// replicó no se reenvía a otro par aunque este lo pida con
    /// `include_received=true` (esa petición es del par, no tuya).
    /// Encendido (`[federation] allow_transitive_replication = true`),
    /// tu nodo actúa de puente entre tus pares y lo recibido puede
    /// seguir viajando, siempre dentro de los permisos por espacio de
    /// cada par.
    #[serde(default)]
    pub allow_transitive_replication: bool,
    /// Retirada tras v0.16.0, que la escribia al guardar la configuracion.
    /// Se acepta y no se usa.
    #[serde(default, skip_serializing)]
    pub auto_sync_interval_secs: Option<u64>,
}
fn default_auto_sync_mode() -> String { "push".to_string() }

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            auto_sync_mode: "push".to_string(),
            sync_interval_ms: default_sync_interval(),
            circle: None,
            allow_transitive_replication: false,
            auto_sync_interval_secs: None,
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
    /// Default (BUSQUEDA-FIX, TL 29-dic): ["routing_anchor_archived"] — el
    /// re-embedder no re-embede las anclas archivadas (en produccion 2000
    /// re-embebidos ocupaban la ventana de 5000 del busco lineal). El resto
    /// de tipos no cambia; una lista vacia seguiria siendo el comportamiento
    /// historico.
    #[serde(default = "default_reindex_skip_types")]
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

fn default_reindex_skip_types() -> Vec<String> {
    vec!["routing_anchor_archived".to_string()]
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
            reindex_skip_types: default_reindex_skip_types(),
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
// C34 (ciclo 2 + revisión): una errata en [security] o en cualquiera
// de sus subsecciones ya no arranca en silencio dejando la protección
// apagada: es error duro y en llano al cargar. La raíz también está
// cerrada, con la legada documentada [performance] conservada.
#[serde(deny_unknown_fields)]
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
    /// Interruptor del operador: cifrado en reposo SQLCipher (AES-256).
    /// Defecto: `true` en el binario oficial de release, que desde
    /// oleada3-C se compila siempre con la feature `encryption`
    /// (SQLCipher+OpenSSL vendored; Windows con nasm en CI). En un
    /// binario compilado a mano sin esa feature el defecto es `false`
    /// (no puede cifrar) y pedir `true` es error duro, nunca un
    /// «cifrado» de mentira. Poner `false` es decisión consciente del
    /// operador: bases en claro, declaradas. Al activar el cifrado sobre
    /// bases en claro existentes, `open_db` las migra de forma segura
    /// (ver `ensure_db_encrypted`); apagarlo no descifra nada.
    /// Clave: TYLLUAN_DB_KEY > llavero del sistema > fichero semilla.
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
    /// Oleada 4-D (pentest C43/A34/A60/A61): «diagnóstico público».
    /// Apagado por defecto: `/health` y `/discovery` sin credencial solo
    /// dicen estado/protocolo, sin versión, commit, guilds caídas por
    /// nombre ni catálogo de herramientas; y un guest no enumera
    /// `tools/list`. Encenderlo (`public_diagnostics = true`) restaura
    /// el detalle público anterior para quien lo quiera en su red.
    /// El detalle completo sigue disponible para el operador
    /// (`/health?verbose=true` loopback/token maestro) sin este interruptor.
    /// Oleada 4-D (pentest A:C06): tope de codes OAuth vivos en memoria.
    /// Al emitir se podan los caducados y, si se llega al tope, se
    /// desaloja el que antes caduca. `0` = sin tope (la poda de
    /// caducados sigue). Default 128: un login legítimo usa 1.
    #[serde(default = "default_oauth_codes_max")]
    pub oauth_codes_max: usize,
    /// Vida de un code OAuth en segundos (default 60, se acota 10..=600).
    #[serde(default = "default_oauth_code_ttl_secs")]
    pub oauth_code_ttl_secs: u64,
    #[serde(default)]
    pub public_diagnostics: bool,
    /// Oleada 4-D (pentest C28/C29): límites de recursos de guilds en el
    /// host, ver [`GuildLimitsConfig`].
    #[serde(default)]
    pub guild_limits: GuildLimitsConfig,
    /// Oleada 2 bloque 1: sesion del panel con cookie HttpOnly
    /// (`[security.panel_session]`). Interruptores del operador, ver
    /// [`PanelSessionConfig`]: default seguro, nada bloquea el uso normal
    /// de agentes (el bearer <redacted> cabecera sigue valiendo siempre).
    #[serde(default)]
    pub panel_session: PanelSessionConfig,
    /// Oleada 2 bloque 3: guardian Cedar (`[security.guardian_cedar]`).
    /// Interruptor del operador, ver [`GuardianCedarConfig`].
    #[serde(default)]
    pub guardian_cedar: GuardianCedarConfig,
    /// Oleada 5 bloque B: vigia firmado + autocuracion acotada del
    /// guardian (`[security.guardian_watch]`), ver [`GuardianWatchConfig`].
    #[serde(default)]
    pub guardian_watch: GuardianWatchConfig,
    /// Ciclo 2 (enumeración de flota): «flota visible para agentes».
    /// Apagado por defecto: un agente solo ve su propio `last_intent` y
    /// sus nodos recientes; el operador siempre ve todo. Encenderlo
    /// (`fleet_visible_to_agents = true`) devuelve la vista colectiva
    /// en casa (sesiones, agentes y silva/recent) sin tocar el
    /// aislamiento de recall, que sigue mandando aparte.
    #[serde(default)]
    pub fleet_visible_to_agents: bool,
    /// Ciclo 2 (B05): «mostrar argumentos completos al aprobar».
    /// Apagado por defecto: la vista previa de aprobación redacta
    /// cualquier clave que huela a secreto. Solo el operador puede
    /// encenderlo en tylluan.toml si necesita ver el valor exacto para
    /// aprobar; quien no aprueba nunca recibe la vista previa.
    #[serde(default)]
    pub show_full_args_on_approval: bool,
    /// Ciclo 2 (C45): «permitir ejemplos de inyección en notas».
    /// Encendido por defecto: una nota visible que cita un ejemplo de
    /// inyección (clase de seguridad) se guarda MARCADA como no
    /// confiable, sin autoridad ni efecto, en vez de rechazarse. Lo
    /// oculto (caracteres invisibles/bidi que esconden el payload) se
    /// rechaza siempre. Apagarlo (`= false`) vuelve al rechazo duro de
    /// cualquier patrón conocido, para el operador que lo prefiera.
    #[serde(default = "default_allow_injection_examples_in_notes")]
    pub allow_injection_examples_in_notes: bool,
    /// C17 (pentest oleada 3) — interruptor del operador «agentes A2A en
    /// mi red local». La red local es el territorio del operador (su
    /// maquina, su router, su circulo): dentro, el agente se mueve libre;
    /// la friccion esta solo en cruzar la frontera de egress hacia ese
    /// territorio desde una card externa. Apagado por defecto: un agente
    /// A2A externo no puede
    /// anunciar en su card un destino en loopback/LAN y recibir ahí el
    /// POST con el bearer configurado (SSRF interno). Encendido
    /// (`[security] allow_a2a_agents_on_local_network = true`), los
    /// agentes A2A que el operador tiene en su propia red local funcionan
    /// como siempre; las direcciones de metadata/link-local siguen
    /// bloqueadas también encendido, y el bearer solo viaja al origen
    /// que el operador configuró para ese agente.
    #[serde(default)]
    pub allow_a2a_agents_on_local_network: bool,
    /// Oleada 5-A (hueco guardian G-04): «guardar resumen de argumentos
    /// en el diario». Encendido por defecto: cada ejecucion de tool deja
    /// en `guild_audit_log.args_summary` el hash de los argumentos reales
    /// y solo campos seguros (comando/binario y booleanos) con secretos
    /// redactados (B05), para que el guardian juzgue la allowlist con
    /// evidencia real y no solo con el intent. Apagarlo
    /// (`journal_args_summary = false`) deja la columna vacia y el
    /// doctor nombra esas filas como G-04 no evaluado; no bloquea nada.
    #[serde(default = "default_journal_args_summary")]
    pub journal_args_summary: bool,
    /// Oleada 5-A (hueco TTL cadena): segundos que el doctor reutiliza
    /// el veredicto de la cadena de auditoria antes de reverificarla
    /// entera. Defecto 60 (antes 3600 fijo). Una edicion de fila ya
    /// verificada sin filas nuevas se detecta al momento por huella del
    /// fichero, sin esperar este TTL; el TTL acota el caso edicion+alta
    /// simultaneas. `0` = verificar entera en cada diagnose.
    #[serde(default = "default_audit_chain_cache_ttl_secs")]
    pub audit_chain_cache_ttl_secs: u64,
    /// Oleada 5-C — «modo menor» (interruptor del operador, en llano):
    /// `[security] modo_menor = true` cuando un menor usa los agentes.
    /// Lo seguro fluye sin friccion; lo peligroso o irreversible nunca
    /// se ejecuta directo para un agente: sandbox estricto real de
    /// Tylluan o aprobacion del operador (plan pendiente). El aviso a
    /// los agentes conectados va en initialize/bootstrap. Apagado por
    /// defecto (dev/Code sin friccion). Sensible solo-TOML: la API no
    /// lo escribe ni para apagarlo; la transicion queda auditada en el
    /// log de la puerta. Ver `security::minor_mode`.
    #[serde(default)]
    pub modo_menor: bool,
}

fn default_allow_injection_examples_in_notes() -> bool { true }
fn default_journal_args_summary() -> bool { true }
fn default_audit_chain_cache_ttl_secs() -> u64 { 60 }
/// Oleada 4-D — límites de recursos de una guild que corre en el host
/// (sin sandbox Docker). Interruptores del operador en llano
/// (`[security.guild_limits]`), generosos por defecto para no crear
/// fricción a guilds legítimas; `0` apaga ese límite:
///
/// | Interruptor | Default | Efecto |
/// |---|---|---|
/// | `cpu_seconds` | `86400` (24 h de CPU acumulada) | Tiempo de CPU total del proceso guild (Linux `RLIMIT_CPU`); al pasarlo el sistema lo para. No es tiempo de reloj: una guild dormida no gasta. |
/// | `memory_mb` | `8192` (8 GiB) | Memoria virtual máxima del proceso guild (Linux `RLIMIT_AS`). |
///
/// En Windows no hay rlimits: el kernel avisa en llano al arrancar la
/// guild si el sandbox está apagado y estos límites no se pueden aplicar
/// (quedan los timeouts por llamada). Con sandbox Docker mandan los
/// límites del contenedor (`[security.sandbox] memory/cpus/timeout_secs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct GuildLimitsConfig {
    pub cpu_seconds: u64,
    pub memory_mb: u64,
}

impl Default for GuildLimitsConfig {
    fn default() -> Self {
        Self { cpu_seconds: 86_400, memory_mb: 8_192 }
    }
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
/// | `ttl_hours` | `12` | `ttl_hours = 168` (1 semana) | TTL de INACTIVIDAD: cada uso renueva. Se acota a 1..=720. Cambiarlo pide reiniciar. |
/// | `absolute_ttl_hours` | `168` (7 días) | `absolute_ttl_hours = 720` o `0` | TTL ABSOLUTO desde el login (oleada 4-D, pentest A:C05): aunque se use a diario, la sesión caduca y pide login de nuevo. `0` = sin tope absoluto (decisión del operador). Se acota a 1..=8760. Cambiarlo pide reiniciar. |
/// | `cookie_secure` | `false` | `cookie_secure = true` | Marca la cookie `Secure` (solo HTTPS). Default `false` porque el panel local va por `http://127.0.0.1`; activalo si sirves el panel tras HTTPS. |
/// | `csrf_protection` | `true` | `csrf_protection = false` | Exige cabecera `X-CSRF-Token` en peticiones mutantes autenticadas SOLO por cookie. El Origin se valida aparte y solo SI la peticion lo trae (presente y no permitido = 403; sin Origin pasa, no se exige). Apagarlo deja cookie+SameSite=Strict+guard de Origin. El bearer nunca lleva CSRF: no es ambiente. |
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct PanelSessionConfig {
    pub enabled: bool,
    pub ttl_hours: u64,
    #[serde(default = "default_panel_absolute_ttl_hours")]
    pub absolute_ttl_hours: u64,
    pub cookie_secure: bool,
    pub csrf_protection: bool,
}

fn default_panel_absolute_ttl_hours() -> u64 { 168 }

impl Default for PanelSessionConfig {
    fn default() -> Self {
        Self { enabled: true, ttl_hours: 12, absolute_ttl_hours: 168, cookie_secure: false, csrf_protection: true }
    }
}

impl PanelSessionConfig {
    /// TTL acotado: un valor absurdo en config no crea sesiones eternas ni
    /// de un minuto; se acota y el doctor/log lo puede nombrar.
    pub fn ttl_hours_clamped(&self) -> u64 {
        self.ttl_hours.clamp(1, 720)
    }

    /// TTL absoluto acotado; `0` en config = sin tope absoluto
    /// (interruptor del operador), `None` aquí.
    pub fn absolute_ttl_hours_clamped(&self) -> Option<u64> {
        if self.absolute_ttl_hours == 0 {
            None
        } else {
            Some(self.absolute_ttl_hours.clamp(1, 8760))
        }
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
#[serde(deny_unknown_fields)]
pub struct GuardianCedarConfig {
    pub mode: String,
}

impl Default for GuardianCedarConfig {
    fn default() -> Self {
        Self { mode: "enforce".to_string() }
    }
}

/// Oleada 5 bloque B — vigia firmado y autocuracion acotada del
/// guardian (huecos 3 y 4 de 1.2). Interruptores del operador en
/// lenguaje llano (`[security.guardian_watch]`); el operador manda y
/// ningun valor desconocido enciende nada peligroso en silencio: se
/// nombra en el informe del vigia y cae al default seguro.
///
/// | Interruptor | Default | Efecto |
/// |---|---|---|
/// | `vigia_firmado = "encendido"` | si | Exporta el estado del guardian + resumen del diario firmado (HMAC, clave de instalacion) a `guardian-export.json` y lo verifica en asincrono antes de regenerarlo; firma invalida = hallazgo, evidencia preservada. `"apagado"` no exporta ni verifica y lo nombra. |
/// | `autocuracion = "preguntar"` | si | Solo propone reparaciones de la lista blanca derivada reversible; repara unicamente si el operador confirma por endpoint. `"apagado"` ni propone. `"automatica"` aplica solo esa lista blanca con snapshot + verificacion + rollback. Nunca borra datos reales ni memoria. |
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct GuardianWatchConfig {
    pub vigia_firmado: String,
    pub autocuracion: String,
}

impl Default for GuardianWatchConfig {
    fn default() -> Self {
        Self {
            vigia_firmado: "encendido".to_string(),
            autocuracion: "preguntar".to_string(),
        }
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
#[serde(deny_unknown_fields)]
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
fn default_oauth_codes_max() -> usize { 128 }
fn default_oauth_code_ttl_secs() -> u64 { 60 }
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
            oauth_codes_max: default_oauth_codes_max(),
            oauth_code_ttl_secs: default_oauth_code_ttl_secs(),
            public_diagnostics: false,
            guild_limits: GuildLimitsConfig::default(),
            panel_session: PanelSessionConfig::default(),
            guardian_cedar: GuardianCedarConfig::default(),
            guardian_watch: GuardianWatchConfig::default(),
            fleet_visible_to_agents: false,
            show_full_args_on_approval: false,
            allow_injection_examples_in_notes: default_allow_injection_examples_in_notes(),
            allow_a2a_agents_on_local_network: false,
            journal_args_summary: default_journal_args_summary(),
            audit_chain_cache_ttl_secs: default_audit_chain_cache_ttl_secs(),
            modo_menor: false,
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
/// Aviso que no puede perderse aunque los logs aún no estén montados.
macro_rules! early_warn {
    ($($t:tt)*) => {{ eprintln!($($t)*); tracing::warn!($($t)*); }};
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

/// AISLAMIENTO (TL 27-dic): carpeta de datos **propia** de esta instancia,
/// solo si el operador la fijó con `TYLLUAN_DATA_DIR`. Sin ella es la
/// instalación normal y cada ruta conserva su ubicación histórica exacta.
pub fn explicit_data_dir() -> Option<std::path::PathBuf> {
    std::env::var("TYLLUAN_DATA_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(std::path::PathBuf::from)
}

/// AISLAMIENTO: logs del kernel. Con carpeta propia, dentro de ella
/// (`<data>/logs`); sin ella, el histórico `./logs` de la instalación.
pub fn logs_dir() -> std::path::PathBuf {
    match explicit_data_dir() {
        Some(dir) => dir.join("logs"),
        None => std::path::PathBuf::from("./logs"),
    }
}

/// AISLAMIENTO: token maestro. Con carpeta propia, dentro de ella
/// (`<data>/.tylluan-token`), nunca en el cwd compartido con producción;
/// sin ella, el histórico `.tylluan-token` junto a la instalación.
pub fn master_token_path() -> std::path::PathBuf {
    let historico = std::path::Path::new(".tylluan-token");
    match explicit_data_dir() {
        Some(dir) => legacy_if_upgrading(dir.join(historico), historico, &dir, std::path::Path::new(".")),
        None => historico.to_path_buf(),
    }
}

/// Actualización de una instalación cuya carpeta de datos es su propio `data/`:
/// si aún no tiene fichero de estado propio, sigue usando el histórico (no se
/// copia ni se regenera nada). Cualquier otra carpeta (pruebas, rutas externas)
/// nunca toma el estado de la instalación desde la que se lanza.
pub fn legacy_if_upgrading(
    own: std::path::PathBuf,
    legacy: &std::path::Path,
    data_dir: &std::path::Path,
    install_dir: &std::path::Path,
) -> std::path::PathBuf {
    if !own.exists() && legacy.is_file() && same_dir(data_dir, &install_dir.join("data")) {
        legacy.to_path_buf()
    } else {
        own
    }
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Carpeta de logs lista para escribir. Con carpeta de datos propia, esta se
/// crea **cerrada** antes de que el escritor de logs la cree abierta.
pub fn prepare_logs_dir() -> std::path::PathBuf {
    prepare_logs_dir_in(explicit_data_dir())
}

fn prepare_logs_dir_in(data_dir: Option<std::path::PathBuf>) -> std::path::PathBuf {
    match data_dir {
        Some(dir) => {
            // Antes de que haya logs: el aviso va a stderr.
            if let Err(e) = ensure_private_data_dir(&dir) {
                eprintln!("WARN: DATA_DIR {}: {e}", dir.display());
            }
            dir.join("logs")
        }
        None => std::path::PathBuf::from("./logs"),
    }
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

/// Cabecera de un SQLite en claro. Una base SQLCipher no la lleva: es la
/// forma barata y segura de distinguir «en claro» de «cifrada o corrupta»
/// sin abrirla (abrir una cifrada sin clave solo da un error ambiguo).
pub const SQLITE_PLAINTEXT_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Estado de un fichero de base antes de abrirlo (oleada3-C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbFileState {
    /// No existe (o el directorio padre tampoco): se creará.
    Missing,
    /// Existe con 0 bytes: SQLite lo trata como base vacía nueva.
    Empty,
    /// SQLite en claro (cabecera estándar).
    Plaintext,
    /// Ni vacío ni SQLite en claro: cifrada con SQLCipher o corrupta.
    NotPlaintext,
}

pub fn db_file_state(path: &Path) -> anyhow::Result<DbFileState> {
    use std::io::Read;
    // `:memory:` no es un fichero (H-O5-01): SQLite lo abre en memoria
    // aunque exista un fichero con ese nombre en el cwd, y en Windows
    // abrirlo da os error 123. Se decide antes de tocar disco: no hay
    // nada en disco que cifrar ni que juzgar.
    if path == Path::new(":memory:") {
        return Ok(DbFileState::Missing);
    }
    // Cabecera parcial (1-15 bytes), a ceros o fichero menor que una
    // pagina: otro hilo/proceso puede estar creando la base en este
    // instante (SQLite crea el fichero y luego escribe la primera
    // pagina; en WAL la cabecera puede tardar en aterrizar). Juzgarla
    // "cifrada o corrupta" en ese instante es un falso rojo de
    // concurrencia que ademas tira filas de auditoria: se reintenta un
    // rato breve y solo si sigue asi se declara NotPlaintext. Una base
    // cifrada real ocupa al menos una pagina y su cabecera no es cero:
    // esa se declara NotPlaintext al instante, fail-closed igual.
    for attempt in 0..50 {
        let mut f = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(DbFileState::Missing)
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "no se pudo leer {} para saber si está cifrada: {e}. \
                     Revisa permisos y que el disco esté montado; no se ha tocado nada",
                    path.display()
                ))
            }
        };
        let mut buf = [0u8; 16];
        let mut filled = 0usize;
        while filled < buf.len() {
            match f.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "no se pudo leer la cabecera de {}: {e}; no se ha tocado nada",
                        path.display()
                    ))
                }
            }
        }
        match filled {
            // 0 bytes tambien puede ser creacion en curso (fichero creado
            // o truncado antes de que aterrice la cabecera): esperar igual
            // que con cabecera parcial; solo tras el reintento es Empty.
            0 if attempt + 1 < 50 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            0 => return Ok(DbFileState::Empty),
            16 if &buf == SQLITE_PLAINTEXT_MAGIC => return Ok(DbFileState::Plaintext),
            16 if attempt + 1 < 50
                && (buf.iter().all(|b| *b == 0)
                    || f.metadata().map(|m| m.len() < 512).unwrap_or(false)) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            16 => return Ok(DbFileState::NotPlaintext),
            _ if attempt + 1 < 50 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => return Ok(DbFileState::NotPlaintext),
        }
    }
    Ok(DbFileState::NotPlaintext)
}

/// ¿Se pide cifrado según la configuración viva? Fail-closed, igual que
/// `encrypt_at_rest_requested`: si la configuración no se puede leer
/// (fichero ilegible o recarga en curso sujetando el escritor) se
/// reintenta un rato breve y, si sigue sin leerse, es error en llano —
/// nunca un `false` silencioso que abriría en claro una base que el
/// operador pidió cifrada.
fn encrypt_at_rest_configured() -> anyhow::Result<bool> {
    read_encrypt_at_rest_with_retry(
        || {
            let cfg_lock = TylluanConfig::load_cached().map_err(|e| e.to_string())?;
            cfg_lock
                .try_read()
                .map(|cfg| cfg.security.encrypt_at_rest)
                .map_err(|e| e.to_string())
        },
        50,
        std::time::Duration::from_millis(10),
    )
}

/// Reintento breve de la lectura anterior, separado para poder testearlo
/// sin tocar la configuración global del proceso.
fn read_encrypt_at_rest_with_retry<F>(
    mut read: F,
    attempts: u32,
    delay: std::time::Duration,
) -> anyhow::Result<bool>
where
    F: FnMut() -> Result<bool, String>,
{
    let mut last_err = String::new();
    for attempt in 0..attempts.max(1) {
        match read() {
            Ok(value) => return Ok(value),
            Err(e) => last_err = e,
        }
        if attempt + 1 < attempts {
            std::thread::sleep(delay);
        }
    }
    Err(anyhow::anyhow!(
        "no se pudo leer la configuración para saber si las bases deben ir \
         cifradas ({last_err}); no se abre ninguna base en claro por si acaso. \
         Revisa que tylluan.toml exista, se pueda leer y sea válido, y \
         arranca de nuevo. No se ha tocado ningún fichero"
    ))
}

/// Ficheros hermanos deterministas de la migración a cifrado. Nombres fijos
/// (no aleatorios) a propósito: si el proceso muere a mitad del intercambio,
/// el siguiente arranque reconoce exactamente en qué punto quedó y lo
/// termina o lo deshace, sin adivinar ni perder la única copia.
#[cfg(feature = "encryption")]
fn encryption_sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tylluan.db".to_string());
    path.with_file_name(format!(".{name}{suffix}"))
}

#[cfg(feature = "encryption")]
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg(feature = "encryption")]
fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(feature = "encryption")]
fn remove_sidecars(path: &Path) {
    remove_if_exists(&sidecar(path, "-wal"));
    remove_if_exists(&sidecar(path, "-shm"));
    remove_if_exists(&sidecar(path, "-journal"));
}

#[cfg(all(unix, feature = "encryption"))]
fn fsync_dir(path: &Path) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

#[cfg(all(not(unix), feature = "encryption"))]
fn fsync_dir(_path: &Path) {}

pub fn open_db(path: &Path) -> anyhow::Result<rusqlite::Connection> {
    open_db_inner(path, false)
}

/// Como `open_db`, pero la conexión es de solo lectura de verdad
/// (SQLITE_OPEN_READ_ONLY): endpoints de auditoría que no deben poder
/// mutar el almacén ni por accidente. Si la base aún está en claro y el
/// operador pide cifrado, primero se migra igual que en `open_db` (es la
/// única escritura, declarada) y después se abre en solo lectura.
pub fn open_db_readonly(path: &Path) -> anyhow::Result<rusqlite::Connection> {
    open_db_inner(path, true)
}

fn open_db_inner(path: &Path, readonly: bool) -> anyhow::Result<rusqlite::Connection> {
    if encrypt_at_rest_configured()? {
        let data_dir = path.parent().unwrap_or(Path::new("."));
        #[cfg(feature = "encryption")]
        {
            let key_hex = ensure_db_key(data_dir)?;
            // Migración automática y segura de bases en claro existentes
            // (oleada3-C): el binario release ya lleva SQLCipher y el
            // defecto es cifrar; una instalación anterior no debe quedarse
            // sin arrancar ni perder datos por actualizar.
            ensure_db_encrypted(path, &key_hex)?;
            let conn = open_connection(path, readonly)?;
            apply_hexkey_and_verify(&conn, path, &key_hex)?;
            tracing::info!("🔒 SQLCipher encryption active: {}", path.display());
            return finish_open(conn, path, readonly);
        }
        #[cfg(not(feature = "encryption"))]
        {
            // P0 seguridad pasiva: fail-closed. Pedir cifrado y seguir en
            // claro es peor que no arrancar: el operador cree que sus
            // bases están cifradas y no lo están. Se rechaza ANTES de
            // abrir para no crear siquiera un fichero vacío en claro.
            let _ = data_dir;
            return Err(anyhow::anyhow!(
                "encrypt_at_rest=true pero este binario no se compiló con soporte de cifrado; \
                 se rechaza abrir {} en claro. Usa el binario oficial de release (ya lleva \
                 SQLCipher), recompila con: cargo build --release -p tylluan-kernel \
                 --features encryption, o pon [security] encrypt_at_rest = false en \
                 tylluan.toml asumiendo bases sin cifrar (decisión tuya, declarada)",
                path.display()
            ));
        }
    }

    // Interruptor apagado = decisión consciente del operador: bases en
    // claro. Pero si el fichero está cifrado, abrirlo «en claro» solo
    // daría errores crípticos en cada consulta; se dice en llano y no se
    // toca el fichero.
    if db_file_state(path)? == DbFileState::NotPlaintext {
        return Err(anyhow::anyhow!(
            "{} no es un SQLite en claro: parece cifrada con SQLCipher (o está corrupta) \
             y [security] encrypt_at_rest está apagado, así que no se abre. Si es tu base \
             cifrada, pon [security] encrypt_at_rest = true en tylluan.toml (es el defecto \
             del binario oficial) y arranca de nuevo. Si está corrupta, restaura tu copia \
             de seguridad. No se ha tocado el fichero",
            path.display()
        ));
    }
    let conn = open_connection(path, readonly)?;
    finish_open(conn, path, readonly)
}

fn open_connection(path: &Path, readonly: bool) -> anyhow::Result<rusqlite::Connection> {
    if readonly {
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        rusqlite::Connection::open_with_flags(path, flags)
            .map_err(|e| anyhow::anyhow!("no se pudo abrir {} en solo lectura: {e}", path.display()))
    } else {
        rusqlite::Connection::open(path)
            .map_err(|e| anyhow::anyhow!("no se pudo abrir {}: {e}", path.display()))
    }
}

fn finish_open(
    conn: rusqlite::Connection,
    path: &Path,
    readonly: bool,
) -> anyhow::Result<rusqlite::Connection> {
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
    // En solo lectura no se cambia el journal_mode: sería escribir.
    if !readonly {
        enable_wal_best_effort(&conn, Some(path));
    }
    Ok(conn)
}

/// Aplica la clave y comprueba que abre de verdad. Clave errónea =
/// fail-closed con pasos en llano; jamás se sigue con la base «a medias»
/// ni se crea una nueva encima.
#[cfg(feature = "encryption")]
fn apply_hexkey_and_verify(
    conn: &rusqlite::Connection,
    path: &Path,
    key_hex: &str,
) -> anyhow::Result<()> {
    conn.pragma_update(None, "hexkey", key_hex)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
        .map_err(|_| {
            anyhow::anyhow!(
                "la clave de cifrado no abre {}: clave errónea o fichero corrupto. \
                 No se ha tocado nada y Tylluan no sigue con esta base. Revisa, en orden: \
                 1) si defines TYLLUAN_DB_KEY, que sea la misma clave con la que se cifró \
                 (64 caracteres hexadecimales); 2) que arrancas como el mismo usuario del \
                 sistema (la clave puede vivir en su llavero); 3) que la carpeta de datos \
                 es la misma (la clave de fichero se deriva de su ruta). Si perdiste la \
                 clave, la base cifrada no se puede recuperar: restaura tu copia de \
                 seguridad. Apagar [security] encrypt_at_rest no descifra nada",
                path.display()
            )
        })
}

/// Serializa la comprobación/migración dentro del proceso: al arrancar,
/// varias bases (y la misma base desde varios hilos) se abren a la vez y
/// solo una debe migrar cada fichero. Es un cerrojo breve (leer una
/// cabecera); la migración en sí solo ocurre una vez en la vida de la base.
#[cfg(feature = "encryption")]
static ENCRYPTION_MIGRATION_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();

/// Garantiza que `path` queda cifrada con `key_hex` (oleada3-C):
///
/// - no existe / vacía: no hace nada; se creará ya cifrada al abrirla.
/// - ya cifrada: verifica que la clave la abre; si quedó una copia en
///   claro de una migración interrumpida justo tras el intercambio, la
///   borra solo tras esa verificación.
/// - en claro: la migra con `sqlcipher_export` a un temporal cifrado,
///   verifica integridad y contenido, intercambia los ficheros y borra
///   la copia en claro. Cualquier fallo deja el original intacto.
/// - interrupción a mitad del intercambio: el siguiente arranque lo
///   termina o lo deshace según los ficheros deterministas presentes.
///
/// Devuelve `true` si migró en esta llamada.
#[cfg(feature = "encryption")]
pub fn ensure_db_encrypted(path: &Path, key_hex: &str) -> anyhow::Result<bool> {
    if key_hex.len() != 64 || !key_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!(
            "clave de cifrado inválida para {}: deben ser 64 caracteres hexadecimales; \
             no se ha tocado nada",
            path.display()
        );
    }
    let lock = ENCRYPTION_MIGRATION_LOCK.get_or_init(|| std::sync::Mutex::new(()));
    let _guard = lock
        .lock()
        .map_err(|_| anyhow::anyhow!("cerrojo de migración de cifrado envenenado; reinicia Tylluan"))?;

    let tmp = encryption_sibling(path, ".encrypting.tmp");
    let pre = encryption_sibling(path, ".pre-encryption.bak");
    let state = db_file_state(path)?;

    match state {
        DbFileState::Missing | DbFileState::Empty => {
            if pre.exists() && tmp.exists() {
                // Corte entre renombrar el original y poner el cifrado:
                // se termina el intercambio si el cifrado verifica; si no,
                // se restaura el original en claro y se migra de nuevo.
                if verify_encrypted_file(&tmp, key_hex).is_ok() {
                    if state == DbFileState::Empty {
                        remove_if_exists(path);
                    }
                    fs::rename(&tmp, path).map_err(|e| {
                        anyhow::anyhow!(
                            "migración a cifrado de {} interrumpida y no se pudo completar \
                             el intercambio: {e}. Tu copia en claro sigue en {} y la cifrada \
                             en {}; no borres ninguna y revisa permisos de la carpeta",
                            path.display(),
                            pre.display(),
                            tmp.display()
                        )
                    })?;
                    remove_if_exists(&pre);
                    remove_sidecars(path);
                    remove_sidecars(&pre);
                    fsync_dir(path);
                    warn!(
                        "🔒 Migración a cifrado de {} completada tras una interrupción; \
                         copia en claro borrada",
                        path.display()
                    );
                    return Ok(true);
                }
                remove_if_exists(&tmp);
                remove_sidecars(&tmp);
                if state == DbFileState::Empty {
                    remove_if_exists(path);
                }
                fs::rename(&pre, path).map_err(|e| {
                    anyhow::anyhow!(
                        "no se pudo restaurar {} desde {} tras una migración interrumpida: {e}; \
                         no borres {}",
                        path.display(),
                        pre.display(),
                        pre.display()
                    )
                })?;
                remove_sidecars(path);
                return migrate_plaintext_db(path, key_hex, &tmp, &pre).map(|()| true);
            }
            if pre.exists() {
                // Corte antes de producir el cifrado: el original vuelve
                // a su sitio y se migra desde cero.
                if state == DbFileState::Empty {
                    remove_if_exists(path);
                }
                fs::rename(&pre, path).map_err(|e| {
                    anyhow::anyhow!(
                        "no se pudo restaurar {} desde {} tras una migración interrumpida: {e}; \
                         no borres {}",
                        path.display(),
                        pre.display(),
                        pre.display()
                    )
                })?;
                remove_sidecars(path);
                return migrate_plaintext_db(path, key_hex, &tmp, &pre).map(|()| true);
            }
            if tmp.exists() {
                // Temporal cifrado sin original ni copia previa: no se
                // adivina si es tu única copia. Error duro en llano.
                anyhow::bail!(
                    "{} no existe pero quedó un temporal de migración {}: podría ser tu \
                     única copia, así que no se toca ni se borra. Si tienes copia de \
                     seguridad, restaura la base y borra el temporal; si no, conserva el \
                     temporal y pide ayuda antes de seguir",
                    path.display(),
                    tmp.display()
                );
            }
            Ok(false)
        }
        DbFileState::Plaintext => {
            if pre.exists() {
                anyhow::bail!(
                    "hay dos copias en claro de {}: la base y {} (resto de una migración \
                     interrumpida o de una restauración manual). No se toca ninguna para \
                     no perder datos: deja solo la que quieras conservar con el nombre {} \
                     (mueve la otra a otra carpeta) y arranca de nuevo",
                    path.display(),
                    pre.display(),
                    path.display()
                );
            }
            // Temporal de una exportación interrumpida: el original está
            // intacto en su sitio, el temporal sobra.
            remove_if_exists(&tmp);
            remove_sidecars(&tmp);
            migrate_plaintext_db(path, key_hex, &tmp, &pre).map(|()| true)
        }
        DbFileState::NotPlaintext => {
            remove_if_exists(&tmp);
            remove_sidecars(&tmp);
            if pre.exists() {
                // Corte justo tras el intercambio: la cifrada ya manda,
                // pero la copia en claro solo se borra si la clave abre
                // la cifrada de verdad (si no, es tu vía de rescate).
                verify_encrypted_file(path, key_hex).map_err(|e| {
                    anyhow::anyhow!(
                        "{e}. Además quedó tu copia en claro previa en {}: no la borres, \
                         es tu vía de rescate si la clave no aparece",
                        pre.display()
                    )
                })?;
                remove_if_exists(&pre);
                remove_sidecars(&pre);
                remove_sidecars(path);
                fsync_dir(path);
                warn!(
                    "🔒 {} ya estaba cifrada; copia en claro de la migración interrumpida borrada",
                    path.display()
                );
            }
            Ok(false)
        }
    }
}

/// Abre un fichero cifrado con la clave y comprueba integridad real.
#[cfg(feature = "encryption")]
fn verify_encrypted_file(path: &Path, key_hex: &str) -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| anyhow::anyhow!("no se pudo abrir {} para verificarla: {e}", path.display()))?;
    apply_hexkey_and_verify(&conn, path, key_hex)?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| anyhow::anyhow!("integrity_check falló en {}: {e}", path.display()))?;
    if integrity != "ok" {
        anyhow::bail!(
            "{} no pasa integrity_check ({integrity}): no se da por buena",
            path.display()
        );
    }
    Ok(())
}

/// Migra una base en claro a SQLCipher sin perderla si algo falla:
/// exportar a temporal cifrado → verificar → intercambiar → borrar el
/// claro. El original no se mueve hasta que el cifrado está verificado.
#[cfg(feature = "encryption")]
fn migrate_plaintext_db(path: &Path, key_hex: &str, tmp: &Path, pre: &Path) -> anyhow::Result<()> {
    warn!(
        "🔒 {} está en claro y el cifrado en reposo está activado: migrándola a \
         SQLCipher ahora (una sola vez). Si otro Tylluan está usando esta misma \
         carpeta de datos, páralo antes de seguir",
        path.display()
    );
    let export = (|| -> anyhow::Result<(i64, i64, i64)> {
        let conn = rusqlite::Connection::open(path)
            .map_err(|e| anyhow::anyhow!("no se pudo abrir {} para migrarla: {e}", path.display()))?;
        conn.execute_batch("PRAGMA busy_timeout=5000;")?;
        // Vuelca el WAL al fichero principal antes de exportar: el
        // intercambio de ficheros no debe dejar transacciones en un
        // -wal en claro que luego se borra.
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        });
        // Cerrojo exclusivo SIN transacción abierta: sqlcipher_export no
        // puede correr dentro de una transacción («database
        // tylluan_encrypted is locked» con BEGIN EXCLUSIVE e IMMEDIATE,
        // medido en test). locking_mode=EXCLUSIVE retiene el cerrojo tras
        // el COMMIT hasta cerrar la conexión, así ningún otro proceso
        // escribe en claro mientras se exporta e intercambia. Si otro
        // proceso ya está escribiendo, se espera el busy_timeout y luego
        // se falla en llano sin tocar nada.
        conn.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;",
        )
        .map_err(|e| {
            anyhow::anyhow!(
                "no se pudo bloquear {} para migrarla a cifrado ({e}): probablemente otro \
                 Tylluan está usando esta carpeta de datos. Páralo y arranca de nuevo; \
                 tu base en claro no se ha tocado",
                path.display()
            )
        })?;
        let result = (|| -> anyhow::Result<(i64, i64, i64)> {
            let quick: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            if quick != "ok" {
                anyhow::bail!(
                    "{} no pasa quick_check ({quick}): no se migra una base dañada ni se \
                     borra nada. Restaura tu copia de seguridad o repara la base y \
                     arranca de nuevo",
                    path.display()
                );
            }
            let objects: i64 =
                conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
            let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            let application_id: i64 =
                conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
            remove_if_exists(tmp);
            remove_sidecars(tmp);
            let tmp_sql = tmp.to_string_lossy().replace('\'', "''");
            // KEY como literal blob x'<hex>': es la forma que luego abre
            // PRAGMA hexkey (medido en test: KEY "x'<hex>'" entre comillas
            // y KEY '<hex>' como passphrase producen temporales que
            // hexkey no abre). key_hex ya está validado (64 hex): la
            // interpolación no puede inyectar SQL.
            conn.execute_batch(&format!(
                "ATTACH DATABASE '{tmp_sql}' AS tylluan_encrypted KEY x'{key_hex}'"
            ))?;
            let exported = (|| -> anyhow::Result<()> {
                conn.query_row("SELECT sqlcipher_export('tylluan_encrypted')", [], |_| Ok(()))?;
                // sqlcipher_export copia esquema y datos, no estos dos
                // pragmas de cabecera que el kernel usa para versionar.
                conn.execute_batch(&format!(
                    "PRAGMA tylluan_encrypted.user_version={user_version}; \
                     PRAGMA tylluan_encrypted.application_id={application_id};"
                ))?;
                Ok(())
            })();
            let detached = conn.execute_batch("DETACH DATABASE tylluan_encrypted");
            exported?;
            detached?;
            Ok((objects, user_version, application_id))
        })();
        // Sin transacción abierta (ver locking_mode arriba): el cerrojo
        // se suelta al cerrar la conexión, justo antes del intercambio.
        result
    })();
    let (objects, user_version, _application_id) = match export {
        Ok(v) => v,
        Err(e) => {
            remove_if_exists(tmp);
            remove_sidecars(tmp);
            return Err(e);
        }
    };

    // Verificar el temporal cifrado ANTES de tocar el original:
    // integridad, mismo número de objetos y misma user_version.
    let verify = (|| -> anyhow::Result<()> {
        verify_encrypted_file(tmp, key_hex)?;
        let conn = rusqlite::Connection::open_with_flags(
            tmp,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "hexkey", key_hex)?;
        let tmp_objects: i64 =
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        if tmp_objects != objects {
            anyhow::bail!(
                "la copia cifrada de {} tiene {tmp_objects} objetos y el original {objects}: \
                 no se intercambia nada",
                path.display()
            );
        }
        let tmp_user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if tmp_user_version != user_version {
            anyhow::bail!(
                "la copia cifrada de {} perdió user_version ({tmp_user_version} != \
                 {user_version}): no se intercambia nada",
                path.display()
            );
        }
        Ok(())
    })();
    if let Err(e) = verify {
        remove_if_exists(tmp);
        remove_sidecars(tmp);
        return Err(anyhow::anyhow!(
            "migración a cifrado de {} abortada sin tocar tu base en claro: {e}",
            path.display()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(tmp, fs::Permissions::from_mode(0o600));
    }
    if let Ok(f) = fs::File::open(tmp) {
        let _ = f.sync_all();
    }

    // Intercambio: original -> copia previa, cifrado -> sitio. Si el
    // segundo renombrado falla se deshace el primero. Un corte entre
    // ambos lo resuelve `ensure_db_encrypted` en el siguiente arranque.
    fs::rename(path, pre).map_err(|e| {
        anyhow::anyhow!(
            "no se pudo apartar {} para poner la copia cifrada ({e}); tu base sigue en \
             su sitio y el temporal cifrado en {}",
            path.display(),
            tmp.display()
        )
    })?;
    if let Err(e) = fs::rename(tmp, path) {
        let restored = fs::rename(pre, path);
        return Err(anyhow::anyhow!(
            "no se pudo poner la copia cifrada en {} ({e}); original restaurado: {}. \
             No se ha perdido nada",
            path.display(),
            if restored.is_ok() { "sí" } else { "NO, está en la copia previa" }
        ));
    }
    // La copia en claro y sus sidecars se borran solo ahora, con la
    // cifrada verificada ya en su sitio: dejarlos sería dejar la base
    // legible junto a la cifrada.
    remove_if_exists(pre);
    remove_sidecars(pre);
    remove_sidecars(path);
    fsync_dir(path);
    warn!(
        "🔒 {} migrada a SQLCipher y verificada; copia en claro borrada",
        path.display()
    );
    Ok(())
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

/// B33 (ciclo2): identidad estable de la instalacion. La clave de las
/// bases ya no depende de como se escriba la ruta de la carpeta de
/// datos (`data`, `./data`, absoluta, con symlink): depende de este id,
/// que vive DENTRO de la carpeta y viaja con ella. La cuenta del
/// llavero es `install:<id>` y la sal de Argon2 es `salt_domain`.
/// Migracion sin cambiar el valor de la clave (las bases cifradas y la
/// boveda de secretos siguen abriendo igual):
/// - Llavero: si la cuenta nueva no existe, se busca la clave en las
///   cuentas legadas por grafia de ruta y se copia a la nueva.
/// - Semilla de fichero legada: `salt_domain` guarda la grafia exacta
///   con la que se derivo (la que abre una base cifrada existente, si
///   la hay); desde entonces la derivacion usa ese dominio guardado,
///   no la ruta actual.
pub(crate) const INSTALL_ID_FILE: &str = ".tylluan-install-id";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallIdentity {
    pub id: String,
    pub salt_domain: String,
}

fn parse_install_identity(text: &str) -> Option<InstallIdentity> {
    let mut id: Option<String> = None;
    let mut salt_domain: Option<String> = None;
    let mut salt_domain_hex: Option<String> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("id=") {
            id = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("salt_domain_hex=") {
            salt_domain_hex = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("salt_domain=") {
            // Sin trim: los espacios finales de una grafia de ruta son
            // parte del dominio; recortarlos cambiaba la clave en
            // silencio al re-leer (B33 ciclo2). `lines()` ya quita el
            // salto de linea y un \r final de CRLF.
            salt_domain = Some(v.to_string());
        }
    }
    let id = id?;
    // El hex es la copia exacta (saltos de linea incluidos); manda
    // sobre la linea legible cuando esta presente.
    let salt_domain = match salt_domain_hex {
        Some(hex_domain) => {
            let bytes = (0..hex_domain.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex_domain.get(i..i + 2)?, 16).ok())
                .collect::<Option<Vec<u8>>>()?;
            String::from_utf8(bytes).ok()?
        }
        None => salt_domain?,
    };
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) || salt_domain.is_empty() {
        return None;
    }
    Some(InstallIdentity { id, salt_domain })
}

/// Lee la identidad si existe. Corrupta = error en llano y NO se
/// regenera: regenerarla cambiaria la clave y dejaria las bases
/// inabribles en silencio.
pub(crate) fn read_install_identity(data_dir: &Path) -> anyhow::Result<Option<InstallIdentity>> {
    let path = data_dir.join(INSTALL_ID_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => parse_install_identity(&text).map(Some).ok_or_else(|| {
            anyhow::anyhow!(
                "{} esta corrupto y no lo regenero: hacerlo cambiaria la clave de \
                 las bases. Restauralo de tu copia de seguridad o, si es una \
                 instalacion nueva sin bases cifradas, borralo tu mismo y arranca \
                 de nuevo. No se ha tocado nada",
                path.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::anyhow!("no se pudo leer {}: {e}", path.display())),
    }
}

fn write_install_identity(data_dir: &Path, identity: &InstallIdentity) -> anyhow::Result<InstallIdentity> {
    fs::create_dir_all(data_dir)
        .map_err(|e| anyhow::anyhow!("no se pudo crear {}: {e}", data_dir.display()))?;
    let path = data_dir.join(INSTALL_ID_FILE);
    if let Some(existing) = read_install_identity(data_dir)? {
        return Ok(existing);
    }
    let tmp = data_dir.join(format!(".tylluan-install-id.tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .map_err(|e| anyhow::anyhow!("no se pudo escribir {}: {e}", tmp.display()))?;
        let salt_hex: String = identity
            .salt_domain
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        writeln!(f, "v=1")
            .and_then(|()| writeln!(f, "id={}", identity.id))
            .and_then(|()| writeln!(f, "salt_domain={}", identity.salt_domain))
            .and_then(|()| writeln!(f, "salt_domain_hex={salt_hex}"))
        .map_err(|e| anyhow::anyhow!("no se pudo escribir {}: {e}", tmp.display()))?;
        f.sync_all().ok();
    }
    // B33 ciclo2: publicar con hard_link, que NO pisa un destino
    // existente en ningun sistema (el rename de Unix si pisaba la
    // identidad del proceso que gano la carrera y devolvia la propia:
    // dos arranques simultaneos derivaban claves distintas). Si otro
    // proceso gano, manda la identidad que quedo en disco y se devuelve
    // esa, no la nuestra.
    match fs::hard_link(&tmp, &path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            harden_new_secret(&path);
            Ok(identity.clone())
        }
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            if let Some(existing) = read_install_identity(data_dir)? {
                return Ok(existing);
            }
            // Sin identidad en disco el hard_link fallo por el sistema
            // de ficheros (p. ej. sin hard links): reintento clasico
            // tmp+rename, re-leyendo al final lo que quedo publicado.
            let tmp2 = data_dir.join(format!(".tylluan-install-id.tmp-{}", std::process::id()));
            fs::write(
                &tmp2,
                format!(
                    "v=1\nid={}\nsalt_domain={}\nsalt_domain_hex={}\n",
                    identity.id,
                    identity.salt_domain,
                    identity
                        .salt_domain
                        .bytes()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                ),
            )
            .map_err(|e| anyhow::anyhow!("no se pudo escribir {}: {e}", tmp2.display()))?;
            if let Some(existing) = read_install_identity(data_dir)? {
                let _ = fs::remove_file(&tmp2);
                return Ok(existing);
            }
            fs::rename(&tmp2, &path).map_err(|e| {
                anyhow::anyhow!(
                    "no se pudo guardar la identidad de instalacion en {}: {e}",
                    path.display()
                )
            })?;
            harden_new_secret(&path);
            read_install_identity(data_dir)?.ok_or_else(|| {
                anyhow::anyhow!(
                    "no se pudo guardar la identidad de instalacion en {}",
                    path.display()
                )
            })
        }
    }
}

/// Grafias equivalentes de la carpeta que el codigo legado pudo usar
/// como cuenta del llavero / sal de Argon2.
fn data_dir_spelling_variants(data_dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |v: String| {
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    };
    let raw = data_dir.to_string_lossy().into_owned();
    push(raw.clone());
    if let Ok(canon) = fs::canonicalize(data_dir) {
        push(canon.to_string_lossy().into_owned());
    }
    if let Some(stripped) = raw.strip_prefix("./") {
        push(stripped.to_string());
    } else if !data_dir.is_absolute() {
        push(format!("./{raw}"));
    }
    out
}

fn encrypted_db_in(data_dir: &Path) -> Option<PathBuf> {
    let mut dbs: Vec<PathBuf> = fs::read_dir(data_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x.eq_ignore_ascii_case("db"))
                && matches!(db_file_state(p), Ok(DbFileState::NotPlaintext))
        })
        .collect();
    dbs.sort();
    dbs.into_iter().next()
}

/// Resuelve (creando si hace falta) la identidad estable. Con semilla
/// legada, el dominio de sal es la grafia que de verdad deriva la clave
/// actual; si hay una base cifrada y ninguna grafia equivalente la
/// abre, para en llano sin cementar un dominio equivocado.
fn resolve_install_identity(
    data_dir: &Path,
    legacy_seed: Option<&[u8]>,
) -> anyhow::Result<InstallIdentity> {
    if let Some(existing) = read_install_identity(data_dir)? {
        return Ok(existing);
    }
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let salt_domain = match legacy_seed {
        Some(seed) => {
            if let Some(db) = encrypted_db_in(data_dir) {
                let mut winner: Option<String> = None;
                for variant in data_dir_spelling_variants(data_dir) {
                    let Ok(key_hex) = derive_key_with_domain(seed, &variant) else {
                        continue;
                    };
                    // Sin feature encryption esto no abre una base
                    // SQLCipher y la migracion para en llano abajo.
                    let abre = open_connection(&db, true)
                        .and_then(|conn| {
                            conn.pragma_update(None, "hexkey", &key_hex)?;
                            conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
                                .map_err(anyhow::Error::from)
                        })
                        .is_ok();
                    if abre {
                        winner = Some(variant);
                        break;
                    }
                }
                match winner {
                    Some(domain) => domain,
                    None => anyhow::bail!(
                        "hay bases cifradas en {} pero la clave derivada de la semilla \
                         no las abre con ninguna grafia equivalente de la ruta: la \
                         instalacion se creo con otra escritura de la carpeta. No \
                         cemento una identidad nueva que dejaria las bases inabribles. \
                         Arranca una vez con la grafia original de la carpeta de datos \
                         (la de cuando se cifro) para migrar, o define TYLLUAN_DB_KEY \
                         con la clave correcta. No se ha tocado nada",
                        data_dir.display()
                    ),
                }
            } else {
                // Sin bases cifradas todavia: se fija la grafia actual y
                // desde ahora manda el dominio guardado, no la ruta.
                data_dir.to_string_lossy().into_owned()
            }
        }
        None => format!("tylluan-install:{id}"),
    };
    write_install_identity(data_dir, &InstallIdentity { id, salt_domain })
}

/// B33 ciclo2 fail-closed: con bases cifradas presentes, una clave o
/// semilla NUEVA no abre nada y cementarla solo convierte una perdida
/// recuperable (llavero de otro usuario/maquina, semilla borrada) en
/// lockout permanente con pinta de exito. Se para en llano con la
/// resolucion guiada y no se escribe nada.
fn bail_if_encrypted_dbs_without_key(data_dir: &Path, que_falta: &str) -> anyhow::Result<()> {
    if encrypted_db_in(data_dir).is_some() {
        anyhow::bail!(
            "hay bases cifradas en {} pero {que_falta}: la clave vivia en el \
             llavero de otro usuario/maquina, en la semilla .tylluan-db-key \
             perdida o en TYLLUAN_DB_KEY. No genero ni guardo una clave nueva \
             que no abriria nada. Resolucion guiada: arranca como el usuario \
             de siempre, restaura la semilla/identidad de tu copia de \
             seguridad (backup --with-secrets la incluye), o define \
             TYLLUAN_DB_KEY con la clave correcta. No se ha tocado nada",
            data_dir.display()
        );
    }
    Ok(())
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

    // B33: la cuenta del llavero es la identidad estable de la
    // instalacion, no la grafia de la ruta. La semilla legada (si la
    // hay) se pasa para que el dominio de sal nazca migrado.
    let legacy_seed = fs::read(data_dir.join(".tylluan-db-key"))
        .ok()
        .filter(|seed| seed.len() == 32);
    // B33 ciclo2: sin identidad, sin semilla y con bases cifradas no se
    // crea identidad nueva a ciegas: su dominio de sal cementaria una
    // derivacion que no abre nada aunque luego vuelva la semilla. Solo
    // se sigue si la clave legada del llavero aparece (migracion); si
    // no, parada guiada sin escribir nada.
    if legacy_seed.is_none()
        && read_install_identity(data_dir)?.is_none()
        && encrypted_db_in(data_dir).is_some()
    {
        let valid = |k: &str| k.len() == 64 && k.chars().all(|c| c.is_ascii_hexdigit());
        let hay_legada = data_dir_spelling_variants(data_dir).iter().any(|variant| {
            keyring::Entry::new("tylluan-nexus-db", variant)
                .and_then(|e| e.get_password())
                .is_ok_and(|k| valid(&k))
        });
        if !hay_legada {
            bail_if_encrypted_dbs_without_key(
                data_dir,
                "no esta la identidad de la instalacion ni ninguna clave en el llavero",
            )?;
        }
    }
    let identity = resolve_install_identity(data_dir, legacy_seed.as_deref())?;
    let account = format!("install:{}", identity.id);
    let valid_key = |k: &str| k.len() == 64 && k.chars().all(|c| c.is_ascii_hexdigit());
    match keyring::Entry::new("tylluan-nexus-db", &account) {
        Ok(entry) => match entry.get_password() {
            Ok(key_hex) if valid_key(&key_hex) => {
                tracing::info!("🔒 DB encryption key loaded from OS keychain");
                return Ok(key_hex);
            }
            Ok(_) => {
                // B33 fail-closed: una entrada corrupta no se regenera
                // en silencio (eso cambiaria la clave y dejaria las
                // bases inabribles sin decir por que).
                anyhow::bail!(
                    "la entrada del llavero para esta instalacion esta corrupta y no \
                     la regenero en silencio: hacerlo cambiaria la clave de las \
                     bases. Restaura la clave correcta en el llavero, define \
                     TYLLUAN_DB_KEY con ella, o borra la entrada tu mismo si es una \
                     instalacion nueva sin bases cifradas. No se ha tocado nada"
                );
            }
            Err(keyring::Error::NoEntry) => {
                // Migracion B33: buscar la clave en las cuentas legadas
                // por grafia de ruta y copiarla a la cuenta estable,
                // sin cambiar su valor.
                for variant in data_dir_spelling_variants(data_dir) {
                    if let Ok(legacy) = keyring::Entry::new("tylluan-nexus-db", &variant)
                        && let Ok(key_hex) = legacy.get_password()
                        && valid_key(&key_hex)
                    {
                        match entry.set_password(&key_hex) {
                            Ok(()) => tracing::info!(
                                "🔑 Clave de bases migrada a la identidad estable de la instalacion (mismo valor)"
                            ),
                            Err(e) => tracing::warn!(
                                "No pude copiar la clave a la cuenta estable del llavero ({e}); se usa la legada y se reintentara al arrancar"
                            ),
                        }
                        return Ok(key_hex);
                    }
                }
                // B33 ciclo2: sin entrada estable ni legada y con bases
                // cifradas, generar aqui cementaba el lockout (carpeta
                // copiada a otra maquina/usuario, entrada perdida).
                // Con semilla en disco la clave sale de ella (llavero
                // inoperante, p. ej. keyring sin backend de sistema): se
                // sigue al fallback por fichero, que valida la semilla.
                if legacy_seed.is_none() {
                    bail_if_encrypted_dbs_without_key(
                        data_dir,
                        "el llavero no tiene ninguna clave para esta instalacion",
                    )?;
                }
                let mut raw = [0u8; 32];
                OsRng.fill_bytes(&mut raw);
                let key_hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
                match entry.set_password(&key_hex) {
                    Ok(()) if keychain_returns_key(&account, &key_hex) => {
                        tracing::info!("🔑 Generated DB encryption key, stored in OS keychain (never written to disk)");
                        return Ok(key_hex);
                    }
                    Ok(()) => {
                        // El llavero acepto la clave pero no la devuelve a una
                        // entrada nueva (sin backend de sistema, `keyring` cae en
                        // un almacen en memoria que muere con el proceso). Fiarse
                        // dejaria las bases cifradas con una clave perdida.
                        tracing::warn!("OS keychain does not persist keys (read-back failed) — falling back to file-based key. \
                             This does NOT protect against filesystem/disk access. \
                             Set TYLLUAN_DB_KEY explicitly for real at-rest protection.");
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

/// Comprueba con una entrada NUEVA que el llavero devuelve la clave recien
/// guardada. Un backend en memoria (sin soporte de sistema compilado) acepta
/// `set_password` y olvida la clave al crear otra entrada.
fn keychain_returns_key(account: &str, key_hex: &str) -> bool {
    keyring::Entry::new("tylluan-nexus-db", account)
        .and_then(|e| e.get_password())
        .is_ok_and(|k| k == key_hex)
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
        // B33: dominio guardado en la identidad, no la ruta actual.
        let identity = resolve_install_identity(data_dir, Some(&seed))?;
        return derive_key_with_domain(&seed, &identity.salt_domain);
    }

    // B33 ciclo2 fail-closed: bases cifradas sin semilla = la clave
    // vivia en el llavero (u otro sitio) y generar una semilla nueva
    // aqui solo cementaria el lockout, haya identidad o no (con
    // identidad presente y semilla borrada tambien se generaba).
    bail_if_encrypted_dbs_without_key(data_dir, "no esta la semilla .tylluan-db-key")?;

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

    let identity = resolve_install_identity(data_dir, None)?;
    derive_key_with_domain(&seed, &identity.salt_domain)
}

/// Derive a 64-char hex SQLCipher key from a 32-byte seed using Argon2id.
/// Uses SHA-256(seed + salt_domain) as the deterministic salt (16 bytes).
/// B33: el dominio es el guardado en la identidad de la instalacion,
/// no la grafia actual de la ruta.
///
/// Cacheada por huella de (semilla, dominio) en el proceso: con
/// cifrado por defecto, `open_db` se llama por apertura (el diario de
/// auditoria abre por entrada) y sin cache cada apertura pagaba un
/// Argon2id completo. La clave ya vive en memoria del proceso mientras
/// las bases estan abiertas; la cache no la escribe a disco y una
/// semilla distinta deriva otra clave (huella distinta).
fn derive_key_with_domain(seed: &[u8], salt_domain: &str) -> anyhow::Result<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

    let mut hasher = sha2::Sha256::new();
    hasher.update(seed);
    hasher.update(salt_domain.as_bytes());
    let hash = hasher.finalize();
    let fingerprint: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(cached) = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&fingerprint)
    {
        return Ok(cached.clone());
    }

    let mut salt = [0u8; 16];
    salt.copy_from_slice(&hash[..16]);

    let argon2 = argon2::Argon2::default();
    let mut key = [0u8; 32];
    argon2
        .hash_password_into(seed, &salt, &mut key)
        .map_err(|e| anyhow::anyhow!("Argon2id key derivation failed: {e}"))?;

    let key_hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(fingerprint, key_hex.clone());
    Ok(key_hex)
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
/// Forma exacta de la seccion retirada `[sandbox.default]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetiredSandbox {
    pub default: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

/// Oleada 4-D: límites de recursos de guild en host
/// (`[security.guild_limits]`), generosos por defecto, `0` apaga cada uno.
pub fn load_guild_limits() -> GuildLimitsConfig {
    TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.security.guild_limits.clone()))
        .unwrap_or_default()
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

/// B27 (ciclo2) + corrección J: forma canónica de un agent_id para
/// alcances de sesión. Es LA MISMA canonicalización única de B11
/// (`security::identity`): espacios/invisibles no distinguen, mayúsculas
/// tampoco y los acentos se pliegan (`José` = `jose`), nunca una
/// identidad distinta que herede o reclame su override.
pub fn canonical_agent_id(raw: &str) -> Option<String> {
    crate::security::identity::canonical_agent_id(raw)
}

/// B27: caducidad corta del override `this_session` de un grant: el
/// operador aprobo UN efecto, no una sesion abierta sin fin.
pub const THIS_SESSION_TTL_SECS: u64 = 15 * 60;

#[derive(Debug, Clone)]
struct SessionOverride {
    profile: SandboxProfile,
    /// None = override de sesion del operador (endpoint admin, alcance
    /// declarado en su respuesta). Some(guild) = grant this_session,
    /// ligado ademas al hash del efecto exacto aprobado.
    guild: Option<String>,
    effect_hash: Option<String>,
    expires_at: Option<std::time::Instant>,
}

/// In-memory session-level profile overrides, keyed by canonical
/// agent_id. NOT persisted — lives only while the kernel runs. Un
/// agente puede tener varios: el del operador y los de grants por
/// efecto; cada uno caduca por su cuenta si trae caducidad.
static SESSION_OVERRIDES: OnceLock<RwLock<HashMap<String, Vec<SessionOverride>>>> = OnceLock::new();

fn session_overrides() -> &'static RwLock<HashMap<String, Vec<SessionOverride>>> {
    SESSION_OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn purge_expired(overrides: &mut HashMap<String, Vec<SessionOverride>>) {
    let now = std::time::Instant::now();
    overrides.retain(|_, list| {
        list.retain(|o| o.expires_at.is_none_or(|exp| exp > now));
        !list.is_empty()
    });
}

/// Override de sesion del OPERADOR (endpoint admin): alcance sesion
/// declarado, para la identidad canonica, sin caducidad mientras el
/// kernel vive. No es el camino de un grant: ver
/// `set_scoped_session_override`.
pub async fn set_session_override(agent_id: &str, profile: SandboxProfile) {
    let Some(canonical) = canonical_agent_id(agent_id) else { return };
    let mut overrides = session_overrides().write().await;
    purge_expired(&mut overrides);
    let list = overrides.entry(canonical).or_default();
    list.retain(|o| o.guild.is_some());
    list.push(SessionOverride { profile, guild: None, effect_hash: None, expires_at: None });
}

/// B27: override de un grant `this_session`, ligado al hash del efecto
/// exacto que el operador aprobo + guild + identidad canonica, con
/// caducidad corta. Otro efecto, otra guild u otra identidad piden
/// aprobacion nueva: el override ya no es permisivo para todo.
pub async fn set_scoped_session_override(
    agent_id: &str,
    guild_name: &str,
    effect_hash: &str,
    profile: SandboxProfile,
    ttl: std::time::Duration,
) {
    let Some(canonical) = canonical_agent_id(agent_id) else { return };
    let mut overrides = session_overrides().write().await;
    purge_expired(&mut overrides);
    let list = overrides.entry(canonical).or_default();
    list.retain(|o| {
        !(o.guild.as_deref() == Some(guild_name)
            && o.effect_hash.as_deref() == Some(effect_hash))
    });
    list.push(SessionOverride {
        profile,
        guild: Some(guild_name.to_string()),
        effect_hash: Some(effect_hash.to_string()),
        expires_at: Some(std::time::Instant::now() + ttl),
    });
}

/// Remove every session override for a given agent_id (canonical).
pub async fn clear_session_override(agent_id: &str) {
    if let Some(canonical) = canonical_agent_id(agent_id) {
        session_overrides().write().await.remove(&canonical);
    }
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

async fn session_profile_for(
    guild_name: &str,
    agent_id: &str,
    effect_hash: Option<&str>,
) -> Option<SandboxProfile> {
    let canonical = canonical_agent_id(agent_id)?;
    let mut overrides = session_overrides().write().await;
    purge_expired(&mut overrides);
    let list = overrides.get(&canonical)?;
    // El grant acotado manda sobre el override general del operador
    // solo para su efecto exacto; sin efecto (o con otro) no aplica.
    if let Some(hash) = effect_hash
        && let Some(scoped) = list.iter().find(|o| {
            o.guild.as_deref() == Some(guild_name)
                && o.effect_hash.as_deref() == Some(hash)
        })
    {
        return Some(scoped.profile);
    }
    list.iter().find(|o| o.guild.is_none()).map(|o| o.profile)
}

/// Resolve the effective sandbox profile using the hierarchical cascade:
///   session (agent_id) > guild > global
///
/// Returns `(SandboxProfile, origin)` where origin is one of
/// `"session"`, `"guild"`, or `"global"`. Sin hash de efecto solo
/// aplica el override de sesion del operador: un grant `this_session`
/// acotado (B27) NO se filtra a esta resolucion general.
///
/// ## Asymmetry (documented):
/// Session-level overrides only affect enforcement (check_capabilities)
/// and dry-run classification. They do NOT affect Docker spawn decisions —
/// a guild is launched once per kernel start, not per-agent, so the guild
/// and global levels are the only ones that can decide Docker isolation.
pub async fn resolve_effective_profile(guild_name: &str, agent_id: &str) -> (SandboxProfile, &'static str) {
    resolve_effective_profile_for_effect(guild_name, agent_id, None).await
}

/// B27: como `resolve_effective_profile`, pero con el hash del efecto
/// concreto: solo entonces puede aplicar el override acotado de un
/// grant `this_session` (mismo efecto + guild + identidad canonica y
/// sin caducar).
pub async fn resolve_effective_profile_for_effect(
    guild_name: &str,
    agent_id: &str,
    effect_hash: Option<&str>,
) -> (SandboxProfile, &'static str) {
    if let Some(profile) = session_profile_for(guild_name, agent_id, effect_hash).await {
        return (profile, "session");
    }
    if let Some(profile) = load_guild_override(guild_name) {
        return (profile, "guild");
    }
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
            Self::from_toml_str(&content).map_err(|e| {
                anyhow::anyhow!(
                    "tylluan.toml no es válido y no arranco con una configuración a medias: {e}. \
                     Si es una errata en [security] (por ejemplo `encrypt_at_restt` en vez de \
                     `encrypt_at_rest`), corrige el nombre: un interruptor de seguridad mal \
                     escrito ya no se ignora en silencio."
                )
            })?
        } else {
            info!("📄 No tylluan.toml found, using defaults.");
            Self::default()
        };

        // Corrección J: [defense] fuera de rango o con agentes inválidos
        // es error ruidoso al arrancar, en llano. Antes el shell caía a
        // la defensa por defecto en silencio y el operador creía tener
        // espejo/perímetro/agentes que no tenía.
        config.defense.validate().map_err(|e| {
            anyhow::anyhow!(
                "tylluan.toml [defense] no es válida y no arranco con la defensa por defecto en silencio: {e}. Corrige la sección [defense] (rangos e ids de agentes declarados) y reinicia."
            )
        })?;

        config.validate_security();

        Ok(config)
    }

    /// Parsea un `tylluan.toml` (texto) y avisa de las secciones heredadas.
    ///
    /// Las secciones heredadas `[proxy.wsl]` y `[tui]` se aceptan pero se
    /// ignoran por completo (deny_unknown_fields se conserva en la raíz,
    /// con lo que cualquier otra errata sigue fallando al arrancar) y se
    /// anuncia su presencia con un WARN para que el operador las quite.
    fn from_toml_str(s: &str) -> anyhow::Result<Self> {
        let cfg: Self = toml::from_str(s)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if cfg.proxy.is_some() {
            warn!("seccion heredada [proxy] ignorada: quitala de tylluan.toml");
        }
        if cfg.tui.is_some() {
            warn!("seccion heredada [tui] ignorada: quitala de tylluan.toml");
        }
        if cfg.sandbox.is_some() {
            warn!("seccion heredada [sandbox.default] ignorada: quitala de tylluan.toml (el sandbox real es [security.sandbox])");
        }
        Ok(cfg)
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
        // Con carpeta propia el token ya no va al cwd: el aviso D226 no aplica.
        if explicit_data_dir().is_none()
            && let Ok(cwd) = std::env::current_dir() {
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

        // 2. Check .tylluan-token file (AISLAMIENTO: dentro de la carpeta
        // propia si la hay; si no, el histórico junto a la instalación).
        let token_path = master_token_path();
        if token_path.exists() {
            // D206 (P1 del TL): un token existente con permisos de más se AVISA, no se rota
            // (rotarlo dejaría fuera a los clientes ya configurados). En Windows no hay
            // permisos POSIX: la ACL heredada del directorio es la que manda y esto es no-op.
            if let Some(aviso) = secret_file_exposure(&token_path) {
                warn!("⚠️ {aviso}");
            }
            let content = std::fs::read_to_string(&token_path)?;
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

        if let Some(parent) = token_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = write_secret_file(&token_path, &new_token) {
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
    // PowerShell cierra un literal '...' también con las comillas tipográficas.
    let mut out = String::from("'");
    for c in s.chars() {
        out.push(c);
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
    }
    out.push('\'');
    out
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
        // Heredada de PowerShell 7 impide cargar `Get-Acl` en 5.1.
        .env_remove("PSModulePath")
        .output()
        .ok()?;
    if !salida.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Dominio de la cuenta para `icacls`: `WORKGROUP` no es una autoridad de
/// cuentas, así que en ese caso manda el nombre del equipo.
pub fn account_domain(domain: Option<&str>, computer: Option<&str>) -> Option<String> {
    let limpio = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(String::from);
    match limpio(domain) {
        Some(d) if d.eq_ignore_ascii_case("WORKGROUP") => limpio(computer),
        otro => otro,
    }
}

/// SID del usuario actual con `whoami` (sin dependencias nuevas; el mismo patrón
/// que `restrict_to_owner` en tylluan-cli/src/join.rs). La ruta sale de
/// `SystemRoot`, no del PATH: el PATH no decide qué binario ejecuta una operación
/// de seguridad (misma razón que la de `icacls` en Y-01). El SID no depende de
/// variables de entorno del usuario: funciona igual con `USERNAME` mutado.
#[cfg(windows)]
fn current_user_sid() -> std::io::Result<String> {
    let system32 = std::env::var_os("SystemRoot")
        .map(|r| std::path::PathBuf::from(r).join("System32"))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no SystemRoot"))?;
    let who = std::process::Command::new(system32.join("whoami.exe"))
        .args(["/user", "/fo", "csv", "/nh"])
        .output()?;
    String::from_utf8_lossy(&who.stdout)
        .rsplit('"')
        .find(|part| part.starts_with("S-1-"))
        .map(str::to_string)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "SID no encontrado"))
}

#[cfg(test)]
mod account_domain_tests {
    use super::account_domain;

    #[test]
    fn workgroup_no_es_un_dominio_de_cuentas() {
        assert_eq!(account_domain(Some("WORKGROUP"), Some("PC1")).as_deref(), Some("PC1"));
        assert_eq!(account_domain(Some("EMPRESA"), Some("PC1")).as_deref(), Some("EMPRESA"));
        assert_eq!(account_domain(Some("PC1"), Some("PC1")).as_deref(), Some("PC1"));
        assert_eq!(account_domain(Some("workgroup"), None), None);
        assert_eq!(account_domain(None, Some("PC1")), None);
    }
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
    let sid = current_user_sid()?;
    let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("*{sid}:F"))
        .arg("SYSTEM:F")
        .output()?;
    if !salida.status.success() {
        return Err(std::io::Error::other(format!(
            "icacls devolvio {}: el fichero queda con la ACL heredada",
            salida.status
        )));
    }
    verificar_dacl_cerrada(path, "fichero de secreto")
        .map(|_| format!("solo *{sid} y SYSTEM, sin herencia"))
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
            Err(e) => early_warn!(
                "No pude endurecer la ACL del DATA_DIR: {e}. Las bases que se creen dentro \
                 heredaran la ACL del padre; arreglalo con `icacls` (ver aviso del doctor)"
            ),
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
            early_warn!("No pude poner 0700 en el DATA_DIR: {e}");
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
    let sid = current_user_sid()?;
    let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("*{sid}:(OI)(CI)F"))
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
        .map(|_| format!("solo *{sid} y SYSTEM, con (OI)(CI), sin herencia del padre"))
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
             Arreglalo con: icacls \"{}\" /inheritance:r /grant:r \"*<SID-del-usuario>:F\" \"SYSTEM:F\" \
             (no se rota nada; el SID del usuario actual sale de `whoami /user`)",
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

    #[test]
    fn c34_errata_en_security_es_error_llano_y_config_valida_intacta() {
        // Ataque/errata: la protección creída quedaba apagada en silencio.
        let err = toml::from_str::<TylluanConfig>(
            "[security]\nencrypt_at_restt = true\n",
        )
        .expect_err("encrypt_at_restt debe ser error, no silencio");
        assert!(err.to_string().contains("encrypt_at_restt"), "{err}");
        // Legítimo: la grafía correcta y los interruptores nuevos pasan.
        let ok: TylluanConfig = toml::from_str(
            "[security]\nencrypt_at_rest = true\nfleet_visible_to_agents = true\n\
             show_full_args_on_approval = false\nallow_injection_examples_in_notes = false\n\
             journal_args_summary = false\naudit_chain_cache_ttl_secs = 0\n",
        )
        .expect("config válida");
        assert!(ok.security.encrypt_at_rest);
        assert!(ok.security.fleet_visible_to_agents);
        assert!(!ok.security.show_full_args_on_approval);
        assert!(!ok.security.allow_injection_examples_in_notes);
        assert!(!ok.security.journal_args_summary);
        assert_eq!(ok.security.audit_chain_cache_ttl_secs, 0);
        // Defectos anti-jaula: flota no visible, preview redactada,
        // ejemplos en notas permitidos marcados.
        let def = TylluanConfig::default();
        assert!(!def.security.fleet_visible_to_agents);
        assert!(!def.security.show_full_args_on_approval);
        assert!(def.security.allow_injection_examples_in_notes);
        assert!(def.security.journal_args_summary);
        assert_eq!(def.security.audit_chain_cache_ttl_secs, 60);
    }

    /// U-CONFIG-SANDBOX / U-ALTA-ROLES: lo que `tylluan-cli install` escribe
    /// tiene que arrancar con este kernel y permitir aprobar un alta. Se lee
    /// la plantilla de la propia CLI, no una copia.
    #[test]
    fn plantilla_de_instalacion_arranca_y_define_roles_de_alta() {
        let cli = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tylluan-cli/src/main.rs"
        ))
        .expect("leer la CLI")
        .replace("\r\n", "\n");
        let entre = |abre: &str, cierra: &str| {
            let i = cli.find(abre).unwrap_or_else(|| panic!("no encuentro {abre}"));
            let resto = &cli[i + abre.len()..];
            let j = resto.find(cierra).unwrap_or_else(|| panic!("no cierra {abre}"));
            resto[..j].to_string()
        };
        let plantilla = entre("format!(\n        r##\"", "\"##");
        let silva = entre("InstallProfile::Portable => r#\"", "\"#,");
        for (modelo, dim, bloque) in [("none", "0", silva.as_str()), ("bge-small", "384", "")] {
            let toml_txt = plantilla
                .replace("{profile}", "portable")
                .replace("{port}", "47004")
                .replace("{embedding_model}", modelo)
                .replace("{vector_dimensions}", dim)
                .replace("{silva_block}", bloque);
            let cfg: TylluanConfig = toml::from_str(&toml_txt)
                .unwrap_or_else(|e| panic!("la configuracion instalada no arranca: {e}"));
            assert!(cfg.sandbox.is_none(), "la plantilla no debe escribir [sandbox]");
            let acl = &cfg.security.acl;
            assert_eq!(acl.default_role, "guest");
            // Alta aprobada = lo minimo: nada que lea ficheros ni ejecute.
            for rol in ["reader", "writer"] {
                let guilds = acl.roles.get(rol).unwrap_or_else(|| panic!("falta el rol {rol}"));
                assert_eq!(guilds, &["knowledge", "coloquio"], "{rol}");
            }
            assert!(acl.roles.get("guest").is_some_and(|g| g.is_empty()));
        }
    }

    /// Actualizar desde v0.17.4: su instalador escribio [sandbox.default].
    /// Se acepta y se ignora; una errata en la raiz sigue fallando.
    #[test]
    fn config_de_v0174_con_sandbox_sigue_arrancando() {
        let viejo = "[nexus]\nport = 47004\n\n[sandbox.default]\n\
                     image = \"python:3.12-slim\"\nmemory = \"512m\"\ntimeout_secs = 60\n";
        let cfg: TylluanConfig = toml::from_str(viejo).expect("config de v0.17.4");
        assert!(cfg.sandbox.is_some());
        for mal_puesto in ["[sandbox]\nenabled = true\n", "[sandbox]\nprofile = \"strict\"\n"] {
            toml::from_str::<TylluanConfig>(mal_puesto)
                .expect_err("un sandbox mal puesto no puede arrancar en silencio");
        }
        toml::from_str::<TylluanConfig>("[federation]\nauto_sync_interval_secs = 300\n")
            .expect("config de v0.16.0");
        let err = toml::from_str::<TylluanConfig>("[sandbx.default]\nimage = \"x\"\n")
            .expect_err("una errata no puede pasar");
        assert!(err.to_string().contains("sandbx"), "{err}");
    }

    /// Lote 101: los tomls que la imagen Docker copia como configuracion
    /// de arranque tienen que parsear con `deny_unknown_fields` (la oleada 5
    /// lo puso en [federation]; `enabled = false` ahi tumbo el docker-smoke:
    /// el kernel se niega a arrancar con una configuracion a medias).
    #[test]
    fn tomls_de_docker_parsean_como_config_de_arranque() {
        for nombre in ["tylluan.docker.toml", "tylluan.docker-secondary.toml"] {
            let ruta = format!("{}/../../{nombre}", env!("CARGO_MANIFEST_DIR"));
            let texto = std::fs::read_to_string(&ruta)
                .unwrap_or_else(|e| panic!("leer {nombre}: {e}"));
            toml::from_str::<TylluanConfig>(&texto)
                .unwrap_or_else(|e| panic!("{nombre} debe parsear como config de arranque: {e}"));
        }
    }

    /// M-8 (oleada 5): el ejemplo que el operador copia parsea tal
    /// cual, y descomentar las claves oleada 5 en su sitio tambien:
    /// journal/TTL bajo [security], webhook/escaneo bajo [defense],
    /// vigia bajo [security.guardian_watch]. Antes el bloque cruzado
    /// metia claves desconocidas en la seccion vecina y el kernel no
    /// arrancaba al seguir el ejemplo.
    #[test]
    fn m8_ejemplo_toml_parsea_y_claves_oleada5_en_su_seccion() {
        let ejemplo = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tylluan.example.toml"
        ))
        .expect("leer tylluan.example.toml de la raiz del repo");
        let cfg: TylluanConfig = toml::from_str(&ejemplo)
            .expect("tylluan.example.toml debe parsear como config de arranque");
        assert!(!cfg.security.modo_menor);
        assert!(!cfg.defense.aviso_webhook_activo);

        // Descomentar solo las claves oleada 5, tal como haria el
        // operador siguiendo el ejemplo.
        let claves = [
            "modo_menor",
            "journal_args_summary",
            "audit_chain_cache_ttl_secs",
            "escaneo_cuerpo_rest_max_bytes",
            "aviso_webhook_activo",
            "aviso_webhook_url",
            "aviso_webhook_secreto",
            "aviso_webhook_permitir_loopback",
            "vigia_firmado",
            "autocuracion",
        ];
        let mut descomentadas = 0;
        let activado: String = ejemplo
            .lines()
            .map(|linea| {
                let t = linea.trim_start();
                if let Some(resto) = t.strip_prefix("# ")
                    && claves.iter().any(|k| {
                        resto.starts_with(k)
                            && resto[k.len()..].trim_start().starts_with('=')
                    })
                {
                    descomentadas += 1;
                    resto.to_string()
                } else {
                    linea.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(descomentadas, claves.len(),
            "cada clave oleada 5 aparece una vez comentada en el ejemplo");
        let cfg: TylluanConfig = toml::from_str(&activado).expect(
            "descomentar las claves oleada 5 en su seccion debe parsear",
        );
        assert!(cfg.security.journal_args_summary);
        assert_eq!(cfg.security.audit_chain_cache_ttl_secs, 60);
        assert_eq!(cfg.security.guardian_watch.vigia_firmado, "encendido");
        assert_eq!(cfg.security.guardian_watch.autocuracion, "preguntar");
        assert!(!cfg.defense.aviso_webhook_activo);
        assert_eq!(
            cfg.defense.aviso_webhook_url.as_deref(),
            Some("https://tu-destino.example/aviso")
        );
        assert!(cfg.defense.aviso_webhook_secreto.is_some());
        assert!(!cfg.defense.aviso_webhook_permitir_loopback);
    }

    #[test]
    fn c34_erratas_en_subsecciones_y_raiz_son_ruidosas_legadas_intactas() {
        // Erratas de la revisión ciclo 2: ninguna arranca en silencio.
        for (toml_src, errata) in [
            ("[security.guild_limits]\nmemory_mbb = 1024\n", "memory_mbb"),
            ("[security.panel_session]\nabsolute_ttl_hourss = 24\n", "absolute_ttl_hourss"),
            ("[security.sandbox]\nenabledd = true\n", "enabledd"),
            ("[security.acl]\ndefault_rolee = \"reader\"\n", "default_rolee"),
            ("[security.external_acl]\nenabledd = true\n", "enabledd"),
            ("[security.sentinel]\nenabledd = true\n", "enabledd"),
            ("[security.guardian_cedar]\nmodee = \"off\"\n", "modee"),
            ("[federation]\nallow_transitive_replicationn = true\n", "allow_transitive_replicationn"),
            ("[federation.circle]\nenabledd = true\n", "enabledd"),
            ("[[federation.circle.members]]\nname = \"casa-b\"\nrevokedd = true\n", "revokedd"),
            ("[securty]\nencrypt_at_rest = true\n", "securty"),
            ("[performance]\nreindex_interval_sec = 600\n", "reindex_interval_sec"),
        ] {
            let err = toml::from_str::<TylluanConfig>(toml_src)
                .expect_err("errata debe ser error, no silencio");
            assert!(
                err.to_string().contains(errata),
                "{errata} debe nombrarse: {err}"
            );
        }
        // Legítimo: subsecciones correctas y la legada documentada
        // [performance] del ejemplo pasan sin fricción.
        let ok: TylluanConfig = toml::from_str(
            "[performance]\nreindex_interval_secs = 600\ndecay_interval_secs = 300\n\
             checkpoint_interval_secs = 300\n\
             [security.guild_limits]\nmemory_mb = 4096\ncpu_seconds = 3600\n\
             [security.panel_session]\nabsolute_ttl_hours = 24\n\
             [security.sandbox]\nenabled = false\n\
             [security.acl]\ndefault_role = \"reader\"\n\
             [federation]\nallow_transitive_replication = true\n",
        )
        .expect("config válida con legada");
        assert_eq!(ok.performance.unwrap().reindex_interval_secs, Some(600));
        assert_eq!(ok.security.guild_limits.memory_mb, 4096);
        assert_eq!(ok.security.panel_session.absolute_ttl_hours, 24);
        assert!(ok.federation.allow_transitive_replication);
    }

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

    /// C17: «agentes A2A en mi red local» nace apagado; solo el operador
    /// lo enciende en llano y el uso normal (agente público) no cambia.
    #[test]
    fn a2a_local_network_switch_defaults_off() {
        let omitted: TylluanConfig = toml::from_str("").expect("empty config parses");
        assert!(!omitted.security.allow_a2a_agents_on_local_network);
        assert!(!SecurityConfig::default().allow_a2a_agents_on_local_network);
        let on: TylluanConfig =
            toml::from_str("[security]\nallow_a2a_agents_on_local_network = true\n")
                .expect("explicit opt-in parses");
        assert!(on.security.allow_a2a_agents_on_local_network);
    }

    /// B28: la replicación transitiva nace apagada; solo el operador la
    /// enciende en llano.
    #[test]
    fn transitive_replication_switch_defaults_off() {
        let omitted: TylluanConfig = toml::from_str("").expect("empty config parses");
        assert!(!omitted.federation.allow_transitive_replication);
        assert!(!FederationConfig::default().allow_transitive_replication);
        let on: TylluanConfig =
            toml::from_str("[federation]\nallow_transitive_replication = true\n")
                .expect("explicit opt-in parses");
        assert!(on.federation.allow_transitive_replication);
    }

    /// Oleada3-D: el circulo Nebula nace ausente (no manda); el operador lo
    /// enciende en llano con miembros ligados a pares y espacios a replicar.
    #[test]
    fn federation_circle_defaults_off_and_parses_minimal_toml() {
        let omitted: TylluanConfig = toml::from_str("").expect("empty config parses");
        assert!(omitted.federation.circle.is_none(), "sin seccion no hay circulo");
        assert!(FederationConfig::default().circle.is_none());

        let cfg: TylluanConfig = toml::from_str(
            "[federation.circle]\n\
             enabled = true\n\
             shared_spaces = [\"familia\"]\n\
             [[federation.circle.members]]\n\
             name = \"casa-b\"\n\
             peer = \"hogar-b\"\n\
             groups = [\"tylluan-familia\"]\n\
             [[federation.circle.members]]\n\
             name = \"casa-a\"\n",
        )
        .expect("minimal [federation.circle] parses");
        let circle = cfg.federation.circle.expect("circulo presente");
        assert!(circle.enabled);
        assert_eq!(circle.shared_spaces, vec!["familia".to_string()]);
        assert!(!circle.allow_dangerous_dispatch, "peligroso apagado por defecto");
        assert_eq!(circle.members[0].peer_name(), "hogar-b");
        assert_eq!(circle.members[1].peer_name(), "casa-a", "sin peer, el nombre");

        // Presente pero apagado: el interruptor es del operador.
        let off: TylluanConfig = toml::from_str("[federation.circle]\n")
            .expect("circle section without enabled parses");
        assert!(!off.federation.circle.expect("presente").enabled);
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

    /// B27 ataque: el operador aprueba un efecto con this_session y el
    /// agente intenta otro efecto / otra guild / otra identidad con el
    /// mismo nombre declarado. Solo el efecto exacto pasa.
    #[tokio::test]
    async fn b27_this_session_solo_el_efecto_aprobado() {
        clear_session_override("b27-agent").await;
        set_scoped_session_override(
            "b27-agent",
            "bash",
            "hash-efecto-aprobado",
            SandboxProfile::Permissive,
            std::time::Duration::from_secs(THIS_SESSION_TTL_SECS),
        )
        .await;
        // El efecto aprobado, con grafia equivalente: pasa.
        let (profile, origin) = resolve_effective_profile_for_effect(
            "bash",
            " B27-Agent ",
            Some("hash-efecto-aprobado"),
        )
        .await;
        assert_eq!((profile, origin), (SandboxProfile::Permissive, "session"));
        // Otro efecto en la misma guild: no.
        let (_p, origin) = resolve_effective_profile_for_effect(
            "bash",
            "b27-agent",
            Some("hash-otro-efecto"),
        )
        .await;
        assert_eq!(origin, "global");
        // Mismo hash en otra guild: no.
        let (_p, origin) = resolve_effective_profile_for_effect(
            "filesystem",
            "b27-agent",
            Some("hash-efecto-aprobado"),
        )
        .await;
        assert_eq!(origin, "global");
        // Sin hash (resolucion general/dry-run): no se filtra.
        let (_p, origin) = resolve_effective_profile("bash", "b27-agent").await;
        assert_eq!(origin, "global");
        // Otra identidad declarando el hash: no.
        let (_p, origin) = resolve_effective_profile_for_effect(
            "bash",
            "otro-agent",
            Some("hash-efecto-aprobado"),
        )
        .await;
        assert_eq!(origin, "global");
        clear_session_override("b27-agent").await;
    }

    /// B27 caducidad: pasado el TTL corto, el mismo efecto vuelve a
    /// pedir aprobacion. Y el override del operador (admin) sigue
    /// siendo de sesion, como declara su endpoint.
    #[tokio::test]
    async fn b27_this_session_caduca_y_admin_sigue_sesion() {
        clear_session_override("b27-ttl").await;
        set_scoped_session_override(
            "b27-ttl",
            "bash",
            "hash-x",
            SandboxProfile::Permissive,
            std::time::Duration::ZERO,
        )
        .await;
        let (_p, origin) =
            resolve_effective_profile_for_effect("bash", "b27-ttl", Some("hash-x")).await;
        assert_eq!(origin, "global", "caducado al instante con TTL cero");
        set_session_override("b27-ttl", SandboxProfile::Permissive).await;
        let (profile, origin) = resolve_effective_profile("cualquier-guild", " B27-TTL").await;
        assert_eq!((profile, origin), (SandboxProfile::Permissive, "session"));
        clear_session_override("b27-ttl").await;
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

    /// Oleada3-C (revisión F): si la configuración no se puede leer al
    /// primer intento (recarga en curso), se reintenta y se usa el valor
    /// real; si nunca se lee, error fail-closed — jamás un `false`
    /// silencioso que abra en claro lo que el operador pidió cifrado.
    /// H-O5-01: en Windows `File::open(":memory:")` da os error 123 (nombre
    /// no valido), no NotFound; una base en memoria no tiene fichero que cifrar.
    #[test]
    fn db_file_state_memory_no_es_fichero_h_o5_01() {
        assert_eq!(
            db_file_state(Path::new(":memory:")).unwrap(),
            DbFileState::Missing
        );
    }

    #[test]
    fn db_file_state_espera_cabecera_parcial_en_creacion() {
        // Otro hilo crea la base: primero 8 bytes, luego el resto de la
        // cabecera. Sin reintento, open_db la juzgaba cifrada/corrupta.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creandose.db");
        std::fs::write(&path, b"SQLite f").unwrap();
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            std::fs::write(&writer_path, b"SQLite format 3\0resto").unwrap();
        });
        assert_eq!(db_file_state(&path).unwrap(), DbFileState::Plaintext);
        writer.join().unwrap();
        // Cabecera a ceros en creacion (WAL aun sin aterrizar): espera.
        let zero = dir.path().join("ceros.db");
        std::fs::write(&zero, [0u8; 64]).unwrap();
        let writer_path = zero.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            std::fs::write(&writer_path, b"SQLite format 3\0resto").unwrap();
        });
        assert_eq!(db_file_state(&zero).unwrap(), DbFileState::Plaintext);
        writer.join().unwrap();
        // Parcial que nunca se completa: NotPlaintext tras el reintento.
        let stuck = dir.path().join("atascada.db");
        std::fs::write(&stuck, b"SQLite f").unwrap();
        assert_eq!(db_file_state(&stuck).unwrap(), DbFileState::NotPlaintext);
    }

    #[test]
    fn encrypt_at_rest_read_retries_then_fails_closed() {
        let mut calls = 0;
        let value = read_encrypt_at_rest_with_retry(
            || {
                calls += 1;
                if calls < 3 {
                    Err("configuración ocupada".to_string())
                } else {
                    Ok(true)
                }
            },
            5,
            std::time::Duration::ZERO,
        )
        .expect("debe leer tras reintentar");
        assert!(value);
        assert_eq!(calls, 3);

        let mut calls = 0;
        let err = read_encrypt_at_rest_with_retry(
            || {
                calls += 1;
                Err::<bool, String>("tylluan.toml ilegible".to_string())
            },
            4,
            std::time::Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(calls, 4, "agota los reintentos antes de fallar");
        let msg = err.to_string();
        assert!(msg.contains("no se abre ninguna base en claro"), "got: {msg}");
        assert!(msg.contains("tylluan.toml"), "got: {msg}");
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
        // BUSQUEDA-FIX (TL 29-dic): el default de reindex_skip_types ya no es
        // vacio — incluye routing_anchor_archived (ver el test de abajo).
        assert_eq!(cfg.reindex_skip_types, vec!["routing_anchor_archived".to_string()]);
        let root = TylluanConfig::default();
        assert_eq!(root.memory.reindex_nodes_per_tick, 100);
        assert_eq!(root.memory.reindex_tick_secs, 600);
        assert_eq!(root.memory.reindex_skip_types, vec!["routing_anchor_archived".to_string()]);
    }

    /// BUSQUEDA-FIX (TL 29-dic): sin la clave en el toml (produccion) el
    /// default de reindex_skip_types incluye routing_anchor_archived: el
    /// re-embedder deja de re-embeder las anclas archivadas.
    #[test]
    fn reindex_skip_types_default_incluye_archivadas() {
        let cfg: TylluanConfig = toml::from_str("[memory]\n").expect("toml valido");
        assert_eq!(cfg.memory.reindex_skip_types, vec!["routing_anchor_archived".to_string()]);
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
mod b33_tests {
    use super::*;

    fn temp_data_dir(nombre: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tylluan-b33-{nombre}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// B33 legitimo: rutas equivalentes de la misma carpeta dan la
    /// misma clave (antes: lockout al cambiar la grafia).
    #[test]
    fn b33_rutas_equivalentes_misma_clave() {
        let dir = temp_data_dir("equivalentes");
        let clave1 = file_based_key_fallback(&dir).unwrap();
        assert!(dir.join(INSTALL_ID_FILE).exists());
        let clave2 = file_based_key_fallback(&dir.join(".")).unwrap();
        let canon = fs::canonicalize(&dir).unwrap();
        let clave3 = file_based_key_fallback(&canon).unwrap();
        assert_eq!(clave1, clave2);
        assert_eq!(clave1, clave3);
        let _ = fs::remove_dir_all(&dir);
    }

    /// B33 migracion: semilla legada sin identidad conserva el valor
    /// exacto de la clave derivada con la grafia original, y despues
    /// otra grafia ya no cambia nada.
    #[test]
    fn b33_migracion_legada_conserva_la_clave() {
        let dir = temp_data_dir("legada");
        let seed = [7u8; 32];
        fs::write(dir.join(".tylluan-db-key"), seed).unwrap();
        let clave_legada = derive_key_with_domain(&seed, &dir.to_string_lossy()).unwrap();
        let clave1 = file_based_key_fallback(&dir).unwrap();
        assert_eq!(clave1, clave_legada, "mismo valor tras migrar");
        let clave2 = file_based_key_fallback(&dir.join(".")).unwrap();
        assert_eq!(clave2, clave_legada, "la grafia ya no manda");
        let _ = fs::remove_dir_all(&dir);
    }

    fn base_cifrada_falsa(dir: &Path) {
        // Cabecera no-SQLite de una pagina: db_file_state la declara
        // NotPlaintext (cifrada o corrupta), como una SQLCipher real.
        fs::write(dir.join("silva.db"), vec![0xABu8; 4096]).unwrap();
    }

    /// B33 ciclo2 ataque/perdida: bases cifradas sin semilla, con
    /// identidad presente (semilla borrada) o sin ella (carpeta copiada
    /// a otra maquina). No se genera semilla ni identidad nueva que
    /// cemente el lockout; parada guiada sin tocar nada.
    #[test]
    fn b33_sin_semilla_con_bases_cifradas_no_cementa_clave_nueva() {
        let dir = temp_data_dir("sin-semilla-identidad");
        base_cifrada_falsa(&dir);
        let identidad = InstallIdentity {
            id: "0123456789abcdef0123456789abcdef".into(),
            salt_domain: "tylluan-install:0123456789abcdef0123456789abcdef".into(),
        };
        write_install_identity(&dir, &identidad).unwrap();
        let err = file_based_key_fallback(&dir).unwrap_err();
        assert!(err.to_string().contains("TYLLUAN_DB_KEY"), "guiada: {err}");
        assert!(!dir.join(".tylluan-db-key").exists(), "no se crea semilla nueva");
        assert_eq!(read_install_identity(&dir).unwrap(), Some(identidad));
        let _ = fs::remove_dir_all(&dir);

        let dir = temp_data_dir("sin-semilla-sin-identidad");
        base_cifrada_falsa(&dir);
        assert!(file_based_key_fallback(&dir).is_err());
        assert!(!dir.join(".tylluan-db-key").exists(), "sin semilla cementada");
        assert!(!dir.join(INSTALL_ID_FILE).exists(), "sin identidad cementada");
        // El guardian del llavero comparte criterio.
        assert!(bail_if_encrypted_dbs_without_key(&dir, "falta la clave").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Llavero sin backend de sistema (el `keyring` del workspace no activa
    /// ninguno): acepta la clave y no la devuelve. Dos arranques seguidos
    /// sobre la misma carpeta, con una base cifrada ya creada entre medias,
    /// deben dar la MISMA clave desde la semilla en disco, sin parada.
    #[test]
    fn llavero_sin_persistencia_cae_a_la_semilla_y_es_estable() {
        if std::env::var("TYLLUAN_DB_KEY").is_ok() { return; }
        let dir = temp_data_dir("llavero-mock");
        let k1 = ensure_db_key(&dir).unwrap();
        assert!(dir.join(".tylluan-db-key").exists(), "semilla creada");
        base_cifrada_falsa(&dir);
        let k2 = ensure_db_key(&dir).unwrap();
        assert_eq!(k1, k2, "misma clave tras reabrir con una base cifrada");
        let _ = fs::remove_dir_all(&dir);
    }

    /// B33 ciclo2 legitimo: instalacion nueva sin bases cifradas crea
    /// semilla e identidad sin friccion, y el guardian no bloquea.
    #[test]
    fn b33_instalacion_nueva_sin_bases_crea_clave() {
        let dir = temp_data_dir("nueva");
        assert!(bail_if_encrypted_dbs_without_key(&dir, "falta la clave").is_ok());
        let clave = file_based_key_fallback(&dir).unwrap();
        assert_eq!(clave.len(), 64);
        assert!(dir.join(".tylluan-db-key").exists());
        assert!(dir.join(INSTALL_ID_FILE).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// B33 ciclo2 carrera: si otro proceso ya publico su identidad,
    /// manda la de disco y se devuelve esa (nunca la propia pisando).
    /// Y el dominio de sal con espacios finales/salto de linea sobrevive
    /// exacto a la re-lectura (antes cambiaba la clave en silencio).
    #[test]
    fn b33_carrera_identidad_manda_la_de_disco_y_dominio_exacto() {
        let dir = temp_data_dir("carrera");
        let ganadora = InstallIdentity {
            id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            salt_domain: " /ruta con espacios finales \nsegunda linea ".into(),
        };
        let publicada = write_install_identity(&dir, &ganadora).unwrap();
        assert_eq!(publicada, ganadora);
        assert_eq!(
            read_install_identity(&dir).unwrap(),
            Some(ganadora.clone()),
            "dominio exacto al re-leer"
        );
        let perdedora = InstallIdentity {
            id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            salt_domain: "tylluan-install:bbbb".into(),
        };
        let devuelta = write_install_identity(&dir, &perdedora).unwrap();
        assert_eq!(devuelta, ganadora, "devuelve la que quedo en disco");
        assert_eq!(read_install_identity(&dir).unwrap(), Some(ganadora));
        let _ = fs::remove_dir_all(&dir);
    }

    /// B33 fail-closed: identidad corrupta no se regenera en silencio.
    #[test]
    fn b33_identidad_corrupta_no_se_regenera() {
        let dir = temp_data_dir("corrupta");
        fs::write(dir.join(".tylluan-db-key"), [3u8; 32]).unwrap();
        fs::write(dir.join(INSTALL_ID_FILE), "basura").unwrap();
        let err = file_based_key_fallback(&dir).unwrap_err();
        assert!(err.to_string().contains("corrupto"), "got: {err}");
        assert_eq!(
            fs::read_to_string(dir.join(INSTALL_ID_FILE)).unwrap(),
            "basura",
            "no se toca el fichero corrupto"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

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

        // Los logs se abren antes que las bases: preparar su carpeta no puede
        // dejar el DATA_DIR nuevo creado sin cerrar.
        let aislado = base.join("aislado");
        let logs = super::prepare_logs_dir_in(Some(aislado.clone()));
        std::fs::create_dir_all(&logs).expect("lo que hace el escritor de logs");
        let sddl_aislado = sddl_of(&aislado).expect("Get-Acl del aislado");
        assert!(
            !sddl_is_too_open(&sddl_aislado),
            "preparar los logs debe dejar el DATA_DIR cerrado: {sddl_aislado}"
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

    // ────────────────────────────────────────────────────────────────
    //  NEW TESTS FOR PROXY/TUI HEREDADAS + SECURITY REGRESSIONS
    // ────────────────────────────────────────────────────────────────

    #[test]
    fn proxy_tui_heredadas_parsean_ignoradas_con_warn() {
        let toml = "[proxy.wsl]\nenabled = true\nport = 3030\n[tui]\ntheme = \"dark\"\n";
        let warns = crate::test_support::capture_warns(|| {
            let _cfg: TylluanConfig = TylluanConfig::from_toml_str(toml)
                .expect("parsed");
        });
        assert!(
            warns.contains("seccion heredada [proxy] ignorada: quitala de tylluan.toml"),
            "faltó el WARN de [proxy]: {warns}"
        );
        assert!(
            warns.contains("seccion heredada [tui] ignorada: quitala de tylluan.toml"),
            "faltó el WARN de [tui]: {warns}"
        );
    }

    #[test]
    fn securitty_errata_todavia_falla_al_arrancar() {
        let err = toml::from_str::<TylluanConfig>(
            "[securitty]\nencrypt_at_rest = true\n",
        )
        .expect_err("securitty debe ser error");
        assert!(
            err.to_string().contains("securitty"),
            "debe nombrarse: {err}"
        );
    }

    #[test]
    fn campo_desconocido_en_otra_seccion_todavia_falla() {
        let err = toml::from_str::<TylluanConfig>(
            "[security]\nexist_no_such_key = true\n",
        )
        .expect_err("campo desconocido debe ser error");
        assert!(
            err.to_string().contains("exist_no_such_key"),
            "debe nombrar el campo desconocido: {err}"
        );
    }
}

#[cfg(test)]
mod ps_comillas_tipograficas_tests {
    use super::ps_single_quote;

    #[test]
    fn todas_las_comillas_de_powershell_se_duplican() {
        for q in ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
            let dentro = ps_single_quote(&format!("a{q});x;#"));
            assert_eq!(dentro, format!("'a{q}{q});x;#'"), "comilla U+{:04X}", q as u32);
        }
    }
}
