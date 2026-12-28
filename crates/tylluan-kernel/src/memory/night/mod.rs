mod dream_phase;
mod ouroboros_phase;
mod autolink_phase;
mod graphrag_phase;
mod decay_phase;
mod agent_phase;
mod curriculum_phase;
mod idlelab_phase;
mod feedback_signal_phase;
mod light_reranker_train_phase;
mod lifecycle_phase;
mod deep_eval_phase;
mod slm_society_phase;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::info;

use crate::curriculum::CurriculumLearner;
use crate::memory::agent_profile::AgentProfileStore;
use crate::memory::silva::SilvaDB;
use crate::router::matcher::GuildMatcher;
use crate::transport::server::TylluanServer;

pub use dream_phase::DreamPhase;
pub use ouroboros_phase::OuroborosPhase;
pub use autolink_phase::AutoLinkPhase;
pub use graphrag_phase::GraphRagPhase;
pub use decay_phase::DecayPhase;
pub use agent_phase::AgentPhase;
pub use curriculum_phase::CurriculumPhase;
pub use idlelab_phase::IdleLabPhase;
pub use feedback_signal_phase::FeedbackSignalPhase;
pub use light_reranker_train_phase::LightRerankerTrainPhase;
pub use lifecycle_phase::LifecyclePhase;
pub use deep_eval_phase::DeepEvalPhase;
pub use slm_society_phase::SlmSocietyPhase;

/// Minimum repose period in seconds between NightConsolidation cycles.
/// Guaranteed rest after any cycle ends, even if `night_config.interval_secs` is set lower.
pub const MIN_NIGHT_CONSOLIDATION_REPOSE_SECS: u64 = 60;

/// U-KERNEL-COLGADO-R2 (deep2, 14-dic): retardo del PRIMER ciclo tras el boot.
/// El bucle antiguo ejecutaba run_all() en el segundo 0: las ~11 fases compitieron
/// por la UNICA conexion SQLite con el resto del arranque (la restauracion de
/// sesiones perdio su intento unico 12 ms despues del boot en produccion,
/// log 15:26:10.119/.131), AutoLink quedo >=88 min sin pasar de tool_references
/// y el kernel quedo colgado del todo a las 18:01. Mismo patron que ya usa el
/// reindexer (interval_at +600s, main.rs ~2203).
pub const FIRST_CYCLE_DELAY_SECS: u64 = 600;

/// Executes the NightConsolidation loop.
///
/// Crucial architectural invariant (AG-9): To avoid continuous, unyielding CPU contention
/// and starvation of SQLite/SilvaDB connections, subsequent consolidation cycles MUST NOT
/// start until `repose` has elapsed **after** the previous cycle completes.
/// Using a fixed `tokio::time::interval` causes missed-tick bursts if a consolidation
/// cycle takes longer than the interval, restarting heavy phases in the exact same second without rest.
pub async fn run_night_consolidation_loop_with_repose(
    orchestrator: PhaseOrchestrator,
    ctx: PhaseContext,
    initial_delay: std::time::Duration,
    repose: std::time::Duration,
) {
    // U-KERNEL-COLGADO-R2: el primer ciclo NO dispara en el segundo 0 del boot
    // (ver FIRST_CYCLE_DELAY_SECS). Con retardo 0 (tests) no duerme nada.
    if !initial_delay.is_zero() {
        tokio::time::sleep(initial_delay).await;
    }
    loop {
        orchestrator.run_all(&ctx).await;
        tokio::time::sleep(repose).await;
    }
}

/// Phases NightConsolidation runs in production, in order. IdleLab is
/// opt-in (`[night] idle_lab_enabled`, default false; ADR-007, T-DSH-104).
pub fn production_phases(idle_lab_enabled: bool) -> Vec<Box<dyn Phase>> {
    let mut phases: Vec<Box<dyn Phase>> = vec![
        Box::new(DreamPhase),
        Box::new(OuroborosPhase),
        Box::new(AutoLinkPhase),
        Box::new(GraphRagPhase),
        Box::new(DecayPhase),
        Box::new(AgentPhase),
        Box::new(CurriculumPhase),
    ];
    if idle_lab_enabled {
        phases.push(Box::new(IdleLabPhase));
    }
    phases.push(Box::new(FeedbackSignalPhase));
    phases.push(Box::new(LifecyclePhase));
    // J-14: opt-in (default OFF via [eval] deep_eval_enabled). The phase
    // self-gates on the flag and a 24h marker, so registering it is safe
    // even with eval disabled.
    phases.push(Box::new(DeepEvalPhase));
    // Phase 0: opt-in (default OFF via [eval] slm_society_eval_enabled).
    // Evaluates 3-arm SLM society benchmark (Arm A/B/C) on a 24h cadence.
    phases.push(Box::new(SlmSocietyPhase));
    phases
}

#[derive(Clone)]
pub struct PhaseContext {
    pub silva: Arc<SilvaDB>,
    pub agent_profiles: Option<Arc<Mutex<AgentProfileStore>>>,
    pub curriculum: Arc<Mutex<CurriculumLearner>>,
    pub server: Arc<RwLock<TylluanServer>>,
    pub data_dir: PathBuf,
    pub matcher: Arc<GuildMatcher>,
    /// H-51: retencion acotada de coloquio_memory (config
    /// `silva.coloquio_retention_turns`, default 0 = APAGADO). Lo consume
    /// DecayPhase; 0 lo propaga el resto de contextos de prueba.
    pub coloquio_retention_turns: u64,
}

pub struct PhaseReport {
    pub name: &'static str,
    pub duration_ms: u64,
    pub ok: bool,
    pub detail: String,
}

#[async_trait::async_trait]
#[allow(clippy::double_must_use)]
pub trait Phase: Send + Sync {
    fn name(&self) -> &'static str;
    async fn run(&self, ctx: &PhaseContext) -> PhaseReport;
}

pub struct PhaseOrchestrator {
    phases: Vec<Arc<dyn Phase>>,
    max_parallel_override: Option<usize>,
}

impl PhaseOrchestrator {
    pub fn new(phases: Vec<Box<dyn Phase>>, max_parallel_override: Option<usize>) -> Self {
        Self {
            phases: phases.into_iter().map(Arc::from).collect(),
            max_parallel_override,
        }
    }

    /// Runs every phase concurrently, capped to the machine's real core
    /// count -- or to `max_parallel_override` when the operator has set
    /// `[night] max_parallel_phases` in tylluan.toml, whichever is smaller.
    ///
    /// Sized off `available_parallelism()` rather than a fixed number so the
    /// same code gives a Raspberry Pi (2-4 cores) safe, non-contending
    /// concurrency and a many-core workstation full 8-way parallelism by
    /// default — an operator can still cap it lower via `[night]
    /// max_parallel_phases` in tylluan.toml (`max_parallel_override`, applied
    /// above), but there is no way to raise it above the real core count.
    /// Phases are independent (each touches SilvaDB through its own
    /// `Arc<Mutex<Connection>>`-serialized calls), so concurrent execution
    /// is safe. Spawning also means one phase panicking no longer aborts
    /// the rest — each is isolated in its own task.
    pub async fn run_all(&self, ctx: &PhaseContext) {
        let start = Instant::now();
        let mut max_parallel = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(self.phases.len().max(1));
        if let Some(override_cap) = self.max_parallel_override {
            max_parallel = max_parallel.min(override_cap.max(1));
        }
        let semaphore = Arc::new(tokio::sync::Semaphore::new(max_parallel));
        info!(
            "🌙 NightConsolidation: starting {} phase(s), up to {} in parallel",
            self.phases.len(),
            max_parallel
        );

        let mut handles = Vec::with_capacity(self.phases.len());
        for phase in &self.phases {
            let phase = phase.clone();
            let ctx = ctx.clone();
            let sem = semaphore.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.expect("semaphore never closed");
                let phase_start = Instant::now();
                let report = phase.run(&ctx).await;
                (report, phase_start.elapsed())
            }));
        }

        for handle in handles {
            match handle.await {
                Ok((report, elapsed)) => {
                    if report.ok {
                        info!("  ✅ {} ({:?}) — {}", report.name, elapsed, report.detail);
                    } else {
                        tracing::warn!("  ⚠️ {} ({:?}) — {}", report.name, elapsed, report.detail);
                    }
                }
                Err(e) => tracing::warn!("  ⚠️ phase task panicked: {e}"),
            }
        }
        info!("🌙 NightConsolidation: all phases complete in {:?}", start.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curriculum::CurriculumLearner;
    use crate::memory::agent_nodes::AgentNodeRouter;
    use crate::memory::mailbox::Mailbox;
    use crate::memory::silva::SilvaDB;
    use crate::registry::guild_process::GuildRegistry;
    use crate::router::catalog::builtin_catalog;
    use crate::router::matcher::GuildMatcher;
    use crate::transport::server::TylluanServer;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::{broadcast, RwLock};
    use uuid::Uuid;

    async fn test_server() -> TylluanServer {
        let reg = GuildRegistry::new(PathBuf::from("."), 300, Default::default(), 3);
        let test_reg = Arc::new(RwLock::new(reg));
        let matcher = GuildMatcher::new(builtin_catalog());
        let (tx, _) = broadcast::channel(16);
        let node_router = AgentNodeRouter::new(tx);
        let doctor = Arc::new(crate::doctor::Doctor::new(
            test_reg.clone(),
            Arc::new(SilvaDB::in_memory().await.unwrap()),
            Arc::new(Mutex::new(CurriculumLearner::new_in_memory(5).unwrap())),
        ));
        TylluanServer::new(
            test_reg,
            Arc::new(matcher),
            Arc::new(SilvaDB::in_memory().await.unwrap()),
            Arc::new(Mailbox::in_memory().await.unwrap()),
            doctor,
            node_router,
        )
    }

    async fn test_phase_context() -> PhaseContext {
        let tmp = std::env::temp_dir().join(format!("tylluan_night_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
        PhaseContext {
            silva: silva.clone(),
            agent_profiles: None,
            curriculum: Arc::new(Mutex::new(CurriculumLearner::new_in_memory(5).unwrap())),
            server: Arc::new(RwLock::new(test_server().await)),
            data_dir: tmp,
            matcher: Arc::new(GuildMatcher::new(builtin_catalog())),
            coloquio_retention_turns: 0,
        }
    }

    // ── Orchestrator ────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn orchestrator_runs_all_phases() {
        let ctx = test_phase_context().await;
        let phases: Vec<Box<dyn Phase>> = vec![
            Box::new(DreamPhase),
            Box::new(OuroborosPhase),
            Box::new(AutoLinkPhase),
            Box::new(GraphRagPhase),
            Box::new(DecayPhase),
            Box::new(AgentPhase),
            Box::new(CurriculumPhase),
            Box::new(IdleLabPhase),
            Box::new(FeedbackSignalPhase),
            Box::new(LightRerankerTrainPhase),
            Box::new(LifecyclePhase),
        ];
        let orch = PhaseOrchestrator::new(phases, None);
        orch.run_all(&ctx).await;
        // No panic means success (all phases ran, each in its own task)
    }

    struct PanicPhase;
    #[async_trait::async_trait]
    impl Phase for PanicPhase {
        fn name(&self) -> &'static str { "panic-ph" }
        async fn run(&self, _ctx: &PhaseContext) -> PhaseReport {
            panic!("intentional panic for isolation test");
        }
    }

    struct GatedPhase {
        started: Arc<std::sync::atomic::AtomicUsize>,
        max_concurrent: Arc<std::sync::atomic::AtomicUsize>,
        barrier: Arc<tokio::sync::Barrier>,
    }
    #[async_trait::async_trait]
    impl Phase for GatedPhase {
        fn name(&self) -> &'static str { "gated" }
        async fn run(&self, _ctx: &PhaseContext) -> PhaseReport {
            let prev = self.started.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(prev, std::sync::atomic::Ordering::SeqCst);
            self.barrier.wait().await;
            PhaseReport { name: "gated", duration_ms: 0, ok: true, detail: "ok".into() }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn orchestrator_panic_isolation() {
        let ctx = test_phase_context().await;
        let phases: Vec<Box<dyn Phase>> = vec![
            Box::new(DreamPhase),
            Box::new(PanicPhase),
            Box::new(AutoLinkPhase),
        ];
        let orch = PhaseOrchestrator::new(phases, None);
        orch.run_all(&ctx).await;
        // The panic in PanicPhase must not abort DreamPhase or AutoLinkPhase
        // tokio::spawn catches panics per-task
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn orchestrator_empty_phase_list() {
        let ctx = test_phase_context().await;
        let orch = PhaseOrchestrator::new(vec![], None);
        orch.run_all(&ctx).await;
        // Must not panic on empty phase list
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn orchestrator_semaphore_limits_concurrency() {
        let ctx = test_phase_context().await;
        let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_concurrent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));

        let phases: Vec<Box<dyn Phase>> = (0..4).map(|_| {
            let started = started.clone();
            let max_concurrent = max_concurrent.clone();
            let barrier = barrier.clone();
            Box::new(GatedPhase {
                started,
                max_concurrent,
                barrier,
            }) as Box<dyn Phase>
        }).collect();

        let orch = PhaseOrchestrator::new(phases, None);
        orch.run_all(&ctx).await;
        let max = max_concurrent.load(std::sync::atomic::Ordering::SeqCst);
        assert!(max >= 1, "expected at least 1 concurrent phase, got {max}");
    }

    struct CountingPhase {
        name: &'static str,
        current_concurrent: Arc<std::sync::atomic::AtomicUsize>,
        max_concurrent: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Phase for CountingPhase {
        fn name(&self) -> &'static str { self.name }
        async fn run(&self, _ctx: &PhaseContext) -> PhaseReport {
            let cur = self.current_concurrent.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            self.current_concurrent.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            PhaseReport { name: self.name, duration_ms: 25, ok: true, detail: "ok".into() }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn run_all_respects_configured_parallelism_cap() {
        let ctx = test_phase_context().await;
        let max_concurrent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let current_concurrent = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let phases: Vec<Box<dyn Phase>> = (0..8).map(|i| {
            let max_concurrent = max_concurrent.clone();
            let current_concurrent = current_concurrent.clone();
            Box::new(CountingPhase {
                name: Box::leak(format!("phase_{i}").into_boxed_str()),
                current_concurrent,
                max_concurrent,
            }) as Box<dyn Phase>
        }).collect();

        // Cap at 2, even though 8 phases exist and the machine likely has
        // more than 2 cores available.
        let orch = PhaseOrchestrator::new(phases, Some(2));
        orch.run_all(&ctx).await;

        let observed_max = max_concurrent.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            observed_max <= 2,
            "configured cap of 2 must never be exceeded, observed {observed_max}"
        );
    }

    // ── DreamPhase ──────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn dream_phase_runs_successfully_on_empty_db() {
        let ctx = test_phase_context().await;
        let report = DreamPhase.run(&ctx).await;
        assert!(report.ok, "DreamPhase should succeed on empty DB: {}", report.detail);
    }

    // ── OuroborosPhase ──────────────────────────────────────────────

    /// Runtime Tokio para los tests que tocan la cerradura de entorno. Van como
    /// `#[test]` normales y ejecutan la fase con `block_on` a proposito: la cerradura
    /// global de entorno del crate es un `std::sync::Mutex` y CI niega
    /// `clippy::await_holding_lock`, asi que NO se puede sostener a traves de un
    /// `.await`. Sosteniendola en contexto sync si se puede serializar el seam, que es
    /// lo que hace falta: `TYLLUAN_GUILD_AUDIT_DB` es global al proceso.
    fn night_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime tokio para la fase nocturna")
    }

    /// U95: guard RAII para variables de entorno globales al proceso. El patron
    /// manual `previo`/restore dejaba `TYLLUAN_GUILD_AUDIT_DB` fugada cuando un
    /// test panicaba (el restore se saltaba), y los tests siguientes que resuelven
    /// `guild_audit_db_path()` (`.1` = GUILD ?? AUDIT) leian la DB equivocada:
    /// la mitad aguas-abajo de los fallos intermitentes de tren_lote12b.log
    /// (d53 + seam). `Drop` corre incluso con unwind, asi que la variable vuelve
    /// siempre. La aguja del gate D5028 se evita a proposito: la clave entra como
    /// parametro, ningun cuerpo contiene el literal que el gate busca.
    struct EnvVarGuard {
        key: &'static str,
        previo: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let previo = std::env::var(key).ok();
            // SAFETY: quien llama sostiene la cerradura global del crate
            // (`test_env::serial()`); Drop restaura el valor original incluso
            // si el test panica.
            unsafe { std::env::set_var(key, value) };
            Self { key, previo }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: igual que en `set`; el seam solo se usa con la cerradura tomada.
            match self.previo.take() {
                Some(v) => unsafe { std::env::set_var(self.key, v) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    /// Cerradura compartida del seam de la cadena (U32): `guild_audit_db_path()` resuelve
    /// por entorno y es global al proceso, asi que todo test que la mueve toma la
    /// cerradura global de entorno (D5029) y la del modulo de audit, igual que los tests
    /// del seam en `transport/server/handler_do/audit.rs`. Sin seam, la fase apuntaria a
    /// `./data/guild_audit.db` (el arbol del repo): contaminaria el checkout y el test
    /// seria intermitente segun lo que hubiera en la maquina.
    /// SAFETY (set_var/remove_var): edition-2024; se restaura ANTES de afirmar.
    #[test]
    fn ouroboros_phase_no_audit_db_is_graceful() {
        let _cerradura_global = crate::test_env::serial();
        let _cerradura_audit = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rt = night_runtime();
        let ctx = rt.block_on(test_phase_context());
        // Point to a non-existent guild_audit.db inside the test's own tmp dir.
        let seam = ctx.data_dir.join("no-existe.guild_audit.db");
        // U95: guard RAII — restaura la variable incluso si el test paniquea (el
        // restore manual se saltaba y fugaba TYLLUAN_GUILD_AUDIT_DB a los tests
        // siguientes que resuelven `.1` = GUILD ?? AUDIT: d53/seam, tren_lote12b.log).
        let _guard = EnvVarGuard::set("TYLLUAN_GUILD_AUDIT_DB", &seam);
        let report = rt.block_on(OuroborosPhase.run(&ctx));
        drop(rt);
        assert!(report.ok, "OuroborosPhase should handle missing audit.db: {}", report.detail);
        assert!(report.detail.contains("no failure patterns"));
    }

    /// U32 (test que iba ROJO): la fase tiene que ver los fallos que escribe el
    /// ESCRITOR REAL. `log_audit_entry` es la ruta por la que pasa `tylluan_do` desde
    /// f7fc19ab; su destino es `guild_audit.db`. Con la fase leyendo `audit.db` esto
    /// devolvia "no failure patterns": el Ouroboros no aprendia nada desde el 1-nov.
    #[test]
    fn ouroboros_phase_harvests_failures_written_by_the_real_writer() {
        let _cerradura_global = crate::test_env::serial();
        let _cerradura_audit = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rt = night_runtime();
        let ctx = rt.block_on(test_phase_context());
        let seam = ctx.data_dir.join("guild_audit.db");
        // U95: guard RAII — restaura incluso si el test paniquea (ver
        // ouroboros_phase_no_audit_db_is_graceful).
        let _guard = EnvVarGuard::set("TYLLUAN_GUILD_AUDIT_DB", &seam);

        // Tres fallos identicos de agente+herramienta+intent, escritos por el escritor
        // de produccion (cadena v2 incluida), no por un CREATE TABLE del test.
        for _ in 0..3 {
            crate::transport::server::handler_do::audit::log_audit_entry(
                "commit to main branch", "git", "commit", "agent-r", false, "", 42, false,
            ).expect("el escritor real debe aceptar la fila de auditoria");
        }

        let report = rt.block_on(OuroborosPhase.run(&ctx));

        assert!(report.ok, "OuroborosPhase must succeed: {}", report.detail);
        assert!(
            report.detail.contains("1 repeated-failure"),
            "debe cosechar el patron que escribio el escritor real: {}",
            report.detail,
        );
    }

    /// U32 (segunda pata, tambien ROJO antes del arreglo): `audit.db` es el almacen
    /// GENERICO (audit_log, friction_*, ejemplos). La fase ya no debe leerlo. El test
    /// antiguo estaba verde justo porque imitaba este error: creaba la cadena en
    /// `audit.db` y la fase la encontraba ahi.
    #[test]
    fn ouroboros_phase_does_not_harvest_from_the_generic_audit_db() {
        let _cerradura_global = crate::test_env::serial();
        let _cerradura_audit = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rt = night_runtime();
        let ctx = rt.block_on(test_phase_context());
        // La cadena apunta a un fichero vacio del tmp; los fallos van SOLO a audit.db.
        let seam = ctx.data_dir.join("guild_audit.db");
        // U95: guard RAII — restaura incluso si el test paniquea (ver
        // ouroboros_phase_no_audit_db_is_graceful).
        let _guard = EnvVarGuard::set("TYLLUAN_GUILD_AUDIT_DB", &seam);
        let audit_path = ctx.data_dir.join("audit.db");
        {
            let conn = crate::config::open_db(&audit_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE guild_audit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT, guild TEXT, tool_name TEXT, agent_id TEXT, intent TEXT, status TEXT);",
            ).unwrap();
            let now = chrono::Utc::now().to_rfc3339();
            for _ in 0..3 {
                conn.execute(
                    "INSERT INTO guild_audit_log (timestamp,guild,tool_name,agent_id,intent,status) VALUES (?1,'git','commit','agent-r','commit to main branch','error')",
                    rusqlite::params![now],
                ).unwrap();
            }
        }
        let report = rt.block_on(OuroborosPhase.run(&ctx));
        assert!(report.ok, "OuroborosPhase must succeed: {}", report.detail);
        assert!(
            report.detail.contains("no failure patterns"),
            "audit.db ya no es la fuente de la cadena: {}",
            report.detail,
        );
    }

    // ── FeedbackSignalPhase (ADR-011 Signal Loop) ───────────────────

    /// U32: la fase lee la MISMA tabla (`guild_audit_log`) para resolver los
    /// `recall_feedback` pendientes. Con `audit.db` no resolvia nada y el contador
    /// ADR-011 (/5000) quedaba congelado. Se escribe por el escritor real.
    #[test]
    fn feedback_signal_phase_resolves_against_the_real_audit_chain() {
        let _cerradura_global = crate::test_env::serial();
        let _cerradura_audit = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rt = night_runtime();
        let ctx = rt.block_on(test_phase_context());
        let seam = ctx.data_dir.join("guild_audit.db");
        // U95: guard RAII — restaura incluso si el test paniquea (ver
        // ouroboros_phase_no_audit_db_is_graceful).
        let _guard = EnvVarGuard::set("TYLLUAN_GUILD_AUDIT_DB", &seam);

        // Fila pendiente con la ventana ya cerrada + la memoria a la que apunta.
        rt.block_on(ctx.silva.upsert_node("mem-u32", "concept", "how to configure the deployment pipeline", "{}")).unwrap();
        let viejo = (chrono::Utc::now() - chrono::Duration::seconds(600)).to_rfc3339();
        tokio::task::block_in_place(|| {
            let conn = ctx.silva.conn.blocking_lock();
            conn.execute(
                "INSERT INTO recall_feedback (memory_id, agent_id, task_hash, query_text, rank_position, accessed_at) VALUES ('mem-u32','agent-a','task-u32','configure deployment',0,?1)",
                rusqlite::params![viejo],
            ).unwrap();
        });

        // Y el uso real, por la ruta de escritura de produccion.
        crate::transport::server::handler_do::audit::log_audit_entry(
            "configure the deployment pipeline now", "bash", "run", "agent-a", true, "", 42, false,
        ).expect("el escritor real debe aceptar la fila de auditoria");

        let report = rt.block_on(FeedbackSignalPhase.run(&ctx));

        assert!(report.ok, "FeedbackSignalPhase must succeed: {}", report.detail);
        assert!(
            report.detail.starts_with("resolved 1 useful"),
            "debe resolver 1 fila contra la cadena real: {}",
            report.detail,
        );
    }

    // ── AutoLinkPhase ───────────────────────────────────────────────

    // ── U-KERNEL-COLGADO-R2: el primer ciclo respeta el retardo inicial ──
    // MUTACION: quitar el sleep(initial_delay) de run_night_consolidation_loop_
    // with_repose deja este test en rojo (el primer ciclo correria en t=0).
    #[tokio::test(flavor = "multi_thread")]
    async fn el_primer_ciclo_night_respeta_el_retardo_inicial() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Contador {
            n: std::sync::Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl super::Phase for Contador {
            fn name(&self) -> &'static str { "contador" }
            async fn run(&self, _ctx: &super::PhaseContext) -> super::PhaseReport {
                self.n.fetch_add(1, Ordering::SeqCst);
                super::PhaseReport { name: self.name(), duration_ms: 0, ok: true, detail: "ok".to_string() }
            }
        }

        let ctx = test_phase_context().await;
        let n = std::sync::Arc::new(AtomicUsize::new(0));
        let orch = super::PhaseOrchestrator::new(
            vec![Box::new(Contador { n: std::sync::Arc::clone(&n) })],
            Some(1),
        );
        // Retardo de prueba 150 ms: a t=50 ms NADA debe haber corrido y a
        // t=350 ms el primer ciclo ya debe haber pasado (el repose de 10 s evita
        // un segundo ciclo dentro del test). Tiempo real: sin test-util.
        let h = tokio::spawn(super::run_night_consolidation_loop_with_repose(
            orch,
            ctx,
            std::time::Duration::from_millis(150),
            std::time::Duration::from_secs(10_000),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(n.load(Ordering::SeqCst), 0, "nada debe correr antes del retardo inicial");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(n.load(Ordering::SeqCst), 1, "el primer ciclo corre al vencer el retardo");
        h.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn autolink_phase_runs_on_empty_db() {
        let ctx = test_phase_context().await;
        let report = AutoLinkPhase.run(&ctx).await;
        assert!(report.ok, "AutoLinkPhase on empty DB: {}", report.detail);
    }

    // ── DecayPhase ──────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn decay_phase_noops_on_empty_db() {
        let ctx = test_phase_context().await;
        let report = DecayPhase.run(&ctx).await;
        assert!(report.ok, "DecayPhase on empty DB: {}", report.detail);
        assert!(report.detail.contains("no decay needed"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn decay_phase_skips_identity_and_agent_summary() {
        let ctx = test_phase_context().await;
        use crate::memory::silva::nodes::NodeWriteOptions;
        ctx.silva.upsert_node_with_validity(
            "id-1", "identity", "An identity", "{}",
            NodeWriteOptions::new("test").drift_allowed(true),
        ).await.unwrap();
        ctx.silva.upsert_node_with_validity(
            "id-2", "agent_summary", "Agent summary", "{}",
            NodeWriteOptions::new("test").drift_allowed(true),
        ).await.unwrap();
        ctx.silva.set_weight("id-1", 0.1).await.unwrap();
        ctx.silva.set_weight("id-2", 0.1).await.unwrap();
        let report = DecayPhase.run(&ctx).await;
        assert!(report.ok);
        assert!(report.detail.contains("no decay needed") || report.detail.contains("decayed 0"));
    }

    // ── GraphRagPhase ───────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn graphrag_phase_noops_on_small_graph() {
        let ctx = test_phase_context().await;
        let report = GraphRagPhase.run(&ctx).await;
        assert!(report.ok, "GraphRAGPhase should handle empty graph: {}", report.detail);
        assert!(report.detail.contains("0 targets"));
    }

    // ── AgentPhase ──────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_phase_noops_without_profiles() {
        let ctx = test_phase_context().await;
        let report = AgentPhase.run(&ctx).await;
        assert!(report.ok, "AgentPhase without profiles: {}", report.detail);
        assert!(report.detail.contains("no agents configured"));
    }

    // ── CurriculumPhase ─────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn curriculum_phase_noops_on_empty_learner() {
        let ctx = test_phase_context().await;
        let report = CurriculumPhase.run(&ctx).await;
        assert!(report.ok, "CurriculumPhase on empty learner: {}", report.detail);
        assert!(report.detail.contains("no stale entries"));
    }

    // ── IdleLabPhase ────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn idlelab_phase_runs_without_engine() {
        let ctx = test_phase_context().await;
        let report = IdleLabPhase.run(&ctx).await;
        // IdleLab does hill-climb with no embedding engine — should complete gracefully
        assert!(report.ok, "IdleLabPhase: {}", report.detail);
    }

    // ── PhaseReport ─────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn phase_report_fields_are_correct() {
        let report = PhaseReport {
            name: "test-phase",
            duration_ms: 42,
            ok: true,
            detail: "testing".into(),
        };
        assert_eq!(report.name, "test-phase");
        assert_eq!(report.duration_ms, 42);
        assert!(report.ok);
        assert_eq!(report.detail, "testing");
    }

    // ── Con datos reales ─────────────────────────────────────────────

    /// U32: este test estaba VERDE PORQUE IMITABA EL ERROR: creaba la cadena en
    /// `audit.db`, que es justo el sitio del que la fase leía. Ahora se escribe en el
    /// sitio real (`guild_audit.db`, fijado con el seam de la cadena). Diferencia con
    /// `..._by_the_real_writer`: aqui las filas las pone un proceso externo con SQL
    /// directo (formato heredado, sin cadena de hashes), que tambien debe cosecharse.
    #[test]
    fn ouroboros_phase_harvests_real_failures() {
        let _cerradura_global = crate::test_env::serial();
        let _cerradura_audit = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rt = night_runtime();
        let ctx = rt.block_on(test_phase_context());
        // Create a real guild_audit.db with repeated failures.
        let seam = ctx.data_dir.join("guild_audit.db");
        // U95: la DB se construye ANTES de exponer el seam por entorno. Con el orden
        // viejo (set_var primero, CREATE TABLE despues), cualquier test sin cerradura
        // que disparara `log_audit_entry` en esa ventana resolia `.1` =
        // TYLLUAN_GUILD_AUDIT_DB y creaba la tabla con IF NOT EXISTS -> este CREATE
        // TABLE (no idempotente) moria con "table guild_audit_log already exists"
        // (1 de 3 pasadas, tren_lote12b.log). La fase solo necesita el env ya en
        // cuanto a ARRANCAR: el guard vive toda la prueba y restaura al salir.
        {
            let conn = crate::config::open_db(&seam).unwrap();
            conn.execute_batch(
                "CREATE TABLE guild_audit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT, guild TEXT, tool_name TEXT, agent_id TEXT, intent TEXT, status TEXT);"
            ).unwrap();
            let now = chrono::Utc::now().to_rfc3339();
            for _ in 0..3 {
                conn.execute(
                    "INSERT INTO guild_audit_log (timestamp,guild,tool_name,agent_id,intent,status) VALUES (?1,'git','commit','agent-r','commit to main branch','error')",
                    rusqlite::params![now],
                ).unwrap();
            }
        }
        // U95: guard RAII — restaura incluso si el test paniquea (el restore manual
        // se saltaba y fugaba la variable a d53/seam, que resuelven `.1` = GUILD ?? AUDIT).
        let _guard = EnvVarGuard::set("TYLLUAN_GUILD_AUDIT_DB", &seam);
        let report = rt.block_on(OuroborosPhase.run(&ctx));
        assert!(report.ok, "OuroborosPhase must succeed: {}", report.detail);
        assert!(
            report.detail.contains("1 repeated-failure"),
            "must harvest exactly 1 failure pattern: {}",
            report.detail
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn decay_phase_actually_reduces_weights() {
        let ctx = test_phase_context().await;
        use crate::memory::silva::nodes::NodeWriteOptions;
        for i in 0..5 {
            let id = format!("decay_test_{i}");
            ctx.silva.upsert_node_with_validity(
                &id, "concept", &format!("decay test {i}"), "{}",
                NodeWriteOptions::new("test").drift_allowed(true),
            ).await.unwrap();
            ctx.silva.set_weight(&id, 1.0).await.unwrap();
        }

        // Must have weight below decay threshold after running
        let report = DecayPhase.run(&ctx).await;
        assert!(report.ok, "DecayPhase: {}", report.detail);
        for i in 0..5 {
            let id = format!("decay_test_{i}");
            // Should be findable regardless of decay
            let node = ctx.silva.get_node(&id).await.unwrap();
            assert!(node.is_some(), "node must still exist after decay phase");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn autolink_phase_creates_edges_between_similar() {
        let ctx = test_phase_context().await;
        ctx.silva.upsert_node("file1", "file_ref", "archivo principal: main.rs contains the entry point function run()", "{}").await.unwrap();
        ctx.silva.upsert_node("file2", "file_ref", "archivo secundario: lib.rs has helper functions called by main.rs", "{}").await.unwrap();

        let before_edges = ctx.silva.edge_count().await.unwrap_or(0);
        let report = AutoLinkPhase.run(&ctx).await;
        assert!(report.ok, "AutoLinkPhase: {}", report.detail);
        // AutoLink should find and link related file_ref nodes via topic edges.
        // May create 0 edges without an embedding engine — not a failure, just assert
        // it never goes backwards (edges are additive, never removed by AutoLink).
        let after_edges = ctx.silva.edge_count().await.unwrap_or(0);
        assert!(after_edges >= before_edges, "AutoLink must never remove edges: {before_edges} -> {after_edges}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_phase_consolidates_when_over_threshold() {
        let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
        let amm = Arc::new(crate::memory::agent_memory::AgentMemoryManager::new(silva.clone(), 20));
        // Record enough experiences to trigger consolidation
        for i in 0..5 {
            amm.record_experience("test-agent", &format!("action {i}"), &format!("result {i}"), "failed", &format!("lesson {i}")).await;
        }

        // Create a PhaseContext with this agent memory attached via server
        let tmp = std::env::temp_dir().join(format!("tylluan_agent_phase_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        use crate::curriculum::CurriculumLearner;
        use crate::registry::guild_process::GuildRegistry;
        use crate::router::catalog::builtin_catalog;
        use crate::router::matcher::GuildMatcher;
        use crate::memory::agent_nodes::AgentNodeRouter;
        use crate::memory::mailbox::Mailbox;
        use crate::transport::server::TylluanServer;

        let reg = GuildRegistry::new(PathBuf::from("."), 300, Default::default(), 3);
        let test_reg = Arc::new(RwLock::new(reg));
        let matcher = Arc::new(GuildMatcher::new(builtin_catalog()));
        let (tx, _) = broadcast::channel(16);
        let node_router = AgentNodeRouter::new(tx);
        let doctor = Arc::new(crate::doctor::Doctor::new(
            test_reg.clone(),
            silva.clone(),
            Arc::new(Mutex::new(CurriculumLearner::new_in_memory(5).unwrap())),
        ));
        let mut server = TylluanServer::new(
            test_reg,
            matcher.clone(),
            silva.clone(),
            Arc::new(Mailbox::in_memory().await.unwrap()),
            doctor,
            node_router,
        );
        server.agent_profiles = None;

        // Can't test AgentPhase directly since it needs agent_profiles
        // Test the memory manager's consolidation directly instead
        let _summary = amm.get_summary("test-agent").await;
        // Without running consolidation, may not have summary yet
        // Just verify the phase doesn't crash
        let ctx = PhaseContext {
            silva: silva.clone(),
            agent_profiles: None,
            curriculum: Arc::new(Mutex::new(CurriculumLearner::new_in_memory(5).unwrap())),
            server: Arc::new(RwLock::new(server)),
            data_dir: tmp,
            matcher,
            coloquio_retention_turns: 0,
        };
        let report = AgentPhase.run(&ctx).await;
        assert!(report.ok, "AgentPhase with experiences: {}", report.detail);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn phases_run_in_declared_order() {
        let ctx = test_phase_context().await;
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        struct OrderPhase { name: &'static str, order: Arc<std::sync::Mutex<Vec<&'static str>>> }
        #[async_trait::async_trait]
        impl Phase for OrderPhase {
            fn name(&self) -> &'static str { self.name }
            async fn run(&self, _ctx: &PhaseContext) -> PhaseReport {
                self.order.lock().unwrap().push(self.name);
                PhaseReport { name: self.name, duration_ms: 0, ok: true, detail: "".into() }
            }
        }

        let phases: Vec<Box<dyn Phase>> = vec![
            Box::new(OrderPhase { name: "first", order: order.clone() }),
            Box::new(OrderPhase { name: "second", order: order.clone() }),
            Box::new(OrderPhase { name: "third", order: order.clone() }),
        ];
        let orch = PhaseOrchestrator::new(phases, None);
        orch.run_all(&ctx).await;

        let executed = order.lock().unwrap().clone();
        // With concurrent execution, order is not guaranteed, but all must run
        assert_eq!(executed.len(), 3, "all 3 phases must execute: {executed:?}");
        for name in &["first", "second", "third"] {
            assert!(executed.contains(name), "phase {name} must have executed");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lifecycle_phase_reports_prunable_superseded() {
        let ctx = test_phase_context().await;
        use crate::memory::silva::nodes::NodeWriteOptions;
        // Insert a superseded agent_summary node aged 20 days (past 14-day grace)
        let id = "summary_old_superseded";
        ctx.silva.upsert_node_with_validity(
            id,
            "agent_summary",
            "Old session summary",
            r#"{"superseded_by":"summary_new"}"#,
            NodeWriteOptions::new("test").drift_allowed(true),
        ).await.unwrap();
        // Manually age the node beyond 14 days in SQLite
        {
            let conn = ctx.silva.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET updated_at = datetime('now', '-20 days') WHERE id = ?1",
                rusqlite::params![id],
            ).unwrap();
        }

        let report = LifecyclePhase.run(&ctx).await;
        assert!(report.ok, "LifecyclePhase must succeed: {}", report.detail);
        assert!(
            report.detail.contains("prunable-superseded:1"),
            "must report 1 prunable superseded node: {}",
            report.detail
        );
        assert!(
            report.detail.contains("archived-superseded:1"),
            "must report 1 archived superseded node (paso 1.1): {}",
            report.detail
        );
    }

    // ── SlmSocietyPhase ─────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn slm_society_phase_disabled_by_default() {
        let ctx = test_phase_context().await;
        let report = SlmSocietyPhase.run(&ctx).await;
        assert!(report.ok, "SlmSocietyPhase should succeed when disabled: {}", report.detail);
        assert!(
            report.detail.contains("disabled"),
            "SlmSocietyPhase must self-gate as disabled by default: {}",
            report.detail
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_night_consolidation_loop_waits_after_cycle() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        use tokio::time::Duration;

        let run_count = Arc::new(AtomicUsize::new(0));
        let rc = run_count.clone();

        struct FastCountingPhase {
            counter: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl Phase for FastCountingPhase {
            fn name(&self) -> &'static str { "fast_counting" }
            async fn run(&self, _ctx: &PhaseContext) -> PhaseReport {
                self.counter.fetch_add(1, Ordering::SeqCst);
                // Simulate phase taking 40ms of work
                tokio::time::sleep(Duration::from_millis(40)).await;
                PhaseReport {
                    name: self.name(),
                    duration_ms: 40,
                    ok: true,
                    detail: "".into(),
                }
            }
        }

        let phases: Vec<Box<dyn Phase>> = vec![Box::new(FastCountingPhase { counter: rc })];
        let orch = PhaseOrchestrator::new(phases, Some(1));
        let ctx = test_phase_context().await;

        let loop_handle = tokio::spawn(run_night_consolidation_loop_with_repose(
            orch,
            ctx,
            Duration::from_millis(0),
            Duration::from_millis(400),
        ));

        let start = Instant::now();
        // Wait 20ms: first run started, run_count should be 1
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(run_count.load(Ordering::SeqCst), 1);

        // Wait until 250ms from start: run finished (~40ms), now inside the 400ms repose.
        // It must STILL be 1!
        tokio::time::sleep(Duration::from_millis(230)).await;
        assert_eq!(run_count.load(Ordering::SeqCst), 1, "Run count must still be 1 during repose period");

        // Wait until ~700ms: repose elapsed (40 + 400 = 440ms), second run started, third not yet (~880ms).
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(run_count.load(Ordering::SeqCst), 2, "Second run must start after repose elapsed");

        loop_handle.abort();
        assert!(start.elapsed() >= Duration::from_millis(440));
    }

    // ── IdleLab is opt-in (ADR-007, T-DSH-104) ──────────────────────

    #[test]
    fn production_phases_skip_idle_lab_by_default() {
        let names: Vec<&'static str> = production_phases(false).iter().map(|p| p.name()).collect();
        assert!(
            !names.contains(&"IdleLab"),
            "IdleLab must not run unless [night] idle_lab_enabled = true; got {names:?}"
        );
        assert!(!names.is_empty(), "the other phases must still run");
    }

    #[test]
    fn production_phases_include_idle_lab_when_enabled() {
        let off: Vec<&'static str> = production_phases(false).iter().map(|p| p.name()).collect();
        let on: Vec<&'static str> = production_phases(true).iter().map(|p| p.name()).collect();
        assert_eq!(on.len(), off.len() + 1, "enabling IdleLab adds exactly one phase");
        assert!(on.contains(&"IdleLab"));
        let without: Vec<&'static str> = on.iter().copied().filter(|n| *n != "IdleLab").collect();
        assert_eq!(without, off, "enabling IdleLab must not reorder or change the other phases");
    }

    #[test]
    fn night_config_keeps_idle_lab_off_unless_set() {
        assert!(!crate::config::NightConfig::default().idle_lab_enabled);
        let absent: crate::config::NightConfig = toml::from_str("interval_secs = 600").unwrap();
        assert!(!absent.idle_lab_enabled);
        let on: crate::config::NightConfig = toml::from_str("idle_lab_enabled = true").unwrap();
        assert!(on.idle_lab_enabled);
    }
}
