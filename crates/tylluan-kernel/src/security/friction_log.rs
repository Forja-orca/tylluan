//! Friction logging: track where agents hit resistance in Tylluan workflows.
//!
//! Design validated from Qwen's friction research report. Three core entities:
//!
//! 1. **Sessions** — tracks an agent's work session from start to end.
//! 2. **Workflows** — a multi-step task within a session (e.g., "investigate bug X").
//! 3. **Events** — individual friction points (routing errors, manual interventions,
//!    Coloquio round-trips, timeouts, retries).
//!
//! Tables live in `data/audit.db` alongside the existing guild_audit_log.
//! Schema is additive — zero migration needed for existing databases
//! (CREATE TABLE IF NOT EXISTS).
//!
//! [`FrictionStore`] wraps a `rusqlite::Connection` with a stable path, so
//! production and tests can each open their own isolated database without
//! sharing a global mutex.

use rusqlite::params;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// FrictionStore — owns a connection to a specific friction DB
// ---------------------------------------------------------------------------

/// A handle to a single friction-database instance.
///
/// Call [`FrictionStore::open`] to create one; pass the returned store to
/// any function that needs DB access. Production uses `./data/audit.db`;
/// tests use a dedicated [`tempfile::TempDir`] path.
pub struct FrictionStore {
    conn: rusqlite::Connection,
    #[allow(dead_code)]
    path: PathBuf,
}

impl FrictionStore {
    /// Open (or create) the friction database at `path`.
    ///
    /// Creates the parent directory if needed, applies `busy_timeout(5s)`,
    /// and ensures the schema is up-to-date.
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("friction mkdir: {e}"))?;
        }
        let conn =
            crate::config::open_db(path).map_err(|e| format!("friction open: {e}"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).ok();
        ensure_schema(&conn)?;
        Ok(Self { conn, path: path.to_path_buf() })
    }

    /// Borrow the underlying connection.
    pub fn conn(&self) -> &rusqlite::Connection {
        &self.conn
    }
}

// ---------------------------------------------------------------------------
// Backward-compatible helpers — delegate to FrictionStore internally
// ---------------------------------------------------------------------------

// Test-only override for the friction DB path — THREAD-LOCAL (2026-10-03,
// root cause of the security::llm_examples flake). The previous GLOBAL
// Mutex<Option<PathBuf>> meant ANY friction/example write from a thread
// that never opted into the test-DB protocol (production code exercised by
// another test: handler_do routing friction, matcher tiebreak) resolved to
// the LAST participant's unique DB and corrupted its exact-count assertions
// (stats.total == 40, agreement 1/3). Thread-local scoping guarantees a
// non-participant thread NEVER sees another test's DB. TEST_MUTEX still
// serializes the participating tests among themselves (belt and suspenders).
#[cfg(test)]
thread_local! {
    static TEST_DB_PATH: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Per-process scratch DB for test builds: where friction/example writes
/// land from threads that never called `set_unique_test_db()`. Never
/// `./data/audit.db` (the live kernel holds it — the original cross-process
/// flake) and never another test's unique DB. Every writer to it is
/// best-effort (`let _ = log_*`), so contention on it is harmless.
///
/// Keyed on the process INSTANCE, not on the PID alone (2026-10-15): the
/// path used to be `tylluan_friction_scratch_<pid>.db` and was never
/// deleted, so it outlived the process that created it. Windows reuses
/// PIDs, so a later suite run could inherit an earlier one's file — and its
/// rows — which is the "expected N telemetry rows, saw M" symptom of this
/// flake family: every write/read that resolves here (any thread that did
/// not opt into the per-test DB: `tokio::spawn`ed tasks, `spawn_blocking`,
/// production friction writers on foreign threads) silently saw foreign
/// rows. `scratch_db_never_inherits_a_previous_process_file` pins it.
#[cfg(test)]
fn test_scratch_db_path() -> std::path::PathBuf {
    static SCRATCH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    SCRATCH
        .get_or_init(|| {
            // Wall-clock nonce + PID: unique per process instance, exactly
            // like `set_unique_test_db` (pid+counter alone is not unique
            // across runs — that was the earlier 43-vs-3 / 4-vs-1 sighting).
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "tylluan_friction_scratch_{}_{}.db",
                std::process::id(),
                nonce
            ));
            // Never inherit: start from a file that cannot already hold rows.
            for suffix in ["", "-wal", "-shm"] {
                let mut p = path.clone().into_os_string();
                p.push(suffix);
                let _ = std::fs::remove_file(std::path::PathBuf::from(p));
            }
            path
        })
        .clone()
}

/// Serializa los tests que escriben a la DB de test (friction_log,
/// llm_examples, router matcher): TODOS apuntan al mismo TEST_DB_PATH global,
/// así que un seteo concurrente desviaría los INSERTs a otra db temporal.
/// Tómalo en cualquier test que (transitivamente) escriba al audit path.
#[cfg(test)]
pub(crate) static TEST_DB_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
static TEST_COUNTER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Point every friction write on THIS thread at a dedicated temp DB (one per
/// test, unique within the process). Production keeps `./data/audit.db`;
/// tests never touch it, so the live kernel can hold it without flaking us.
/// Visible to other modules' tests (e.g. router::matcher) whose code paths
/// log friction events.
#[cfg(test)]
pub(crate) fn set_unique_test_db() {
    let n = TEST_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // pid+counter alone is NOT unique across runs: Windows reuses PIDs and
    // nothing deleted the files, so a later process inherited an earlier
    // run's rows (exact-count asserts saw 43 vs 3, 4 vs 1). Add a wall-clock
    // nonce and clear any leftover file (+ WAL/SHM) before the test uses it.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "tylluan_friction_test_{}_{}_{}.db",
        std::process::id(),
        n,
        nonce
    ));
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(std::path::PathBuf::from(p));
    }
    TEST_DB_PATH.with(|c| *c.borrow_mut() = Some(path));
}

/// Resolve the friction DB path.
/// - Production: `./data/audit.db` (unchanged).
/// - Test builds, thread that opted in (`set_unique_test_db()` on THIS
///   thread): that test's unique DB.
/// - Test builds, any other thread (non-participant: production friction
///   code exercised by another test's runtime, e.g. handler_do routing or
///   the matcher tiebreak): the per-process scratch DB — NEVER another
///   test's unique DB and never the live kernel's audit.db.
#[cfg(test)]
pub(crate) fn friction_db_path() -> std::path::PathBuf {
    if let Some(p) = TEST_DB_PATH.with(|c| c.borrow().clone()) {
        return p;
    }
    test_scratch_db_path()
}

/// Resolve the friction DB path (production): `audit.db` bajo el DATA_DIR efectivo
/// (`TYLLUAN_DATA_DIR`), no relativo al cwd — D4979. Sin la variable, el histórico
/// `./data/audit.db`.
#[cfg(not(test))]
pub(crate) fn friction_db_path() -> std::path::PathBuf {
    crate::config::data_file("audit.db")
}

/// Open the friction database using the default path resolution
/// (`friction_db_path()`). All production functions delegate here.
fn open_friction_db() -> Result<FrictionStore, String> {
    FrictionStore::open(&friction_db_path())
}

// ---------------------------------------------------------------------------
// Schema — each ALTER TABLE is verified independently
// ---------------------------------------------------------------------------

fn ensure_schema(conn: &rusqlite::Connection) -> Result<(), String> {
    // Core tables (idempotent)
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS friction_sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            agent_id TEXT NOT NULL,
            started_at TEXT NOT NULL,
            ended_at TEXT,
            status TEXT NOT NULL DEFAULT 'active'
        );

        CREATE TABLE IF NOT EXISTS friction_workflows (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL,
            intent TEXT NOT NULL,
            guild TEXT DEFAULT '',
            tool TEXT DEFAULT '',
            started_at TEXT NOT NULL,
            first_result_at TEXT,
            completed_at TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            round_trips INTEGER NOT NULL DEFAULT 0,
            ttfua_seconds REAL
        );

        CREATE TABLE IF NOT EXISTS friction_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            workflow_id INTEGER NOT NULL,
            event_type TEXT NOT NULL,
            timestamp TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            resolved INTEGER NOT NULL DEFAULT 0,
            resolution TEXT DEFAULT ''
        );

        CREATE INDEX IF NOT EXISTS idx_friction_sessions_agent ON friction_sessions(agent_id);
        CREATE INDEX IF NOT EXISTS idx_friction_workflows_session ON friction_workflows(session_id);
        CREATE INDEX IF NOT EXISTS idx_friction_events_workflow ON friction_events(workflow_id);
        CREATE INDEX IF NOT EXISTS idx_friction_events_type ON friction_events(event_type);"
    )
    .map_err(|e| format!("friction schema: {e}"))?;

    // Schema v2: add TTFUA columns only if missing.
    // Each ALTER is verified independently so a partial v19→v20 DB does not
    // cause the entire batch to fail.
    ensure_column(conn, "friction_workflows", "first_result_at", "TEXT")?;
    ensure_column(conn, "friction_workflows", "ttfua_seconds", "REAL")?;

    Ok(())
}

/// If `table` does not already have `column`, add it with the given SQL type.
///
/// Table and column names are interpolated into SQL (PRAGMA/ALTER don't take
/// bound parameters), so both are whitelisted against the known friction
/// schema -- anything else is rejected before it can reach the connection.
const KNOWN_TABLES: &[&str] = &["friction_sessions", "friction_workflows", "friction_events"];
const KNOWN_COLUMNS: &[&str] = &[
    "id", "agent_id", "started_at", "ended_at", "status", "task_goal",
    "first_result_at", "ttfua_seconds", "workflow_id", "event_type",
    "timestamp", "description", "resolved", "resolution",
];

fn ensure_column(
    conn: &rusqlite::Connection,
    table: &str,
    column: &str,
    sql_type: &str,
) -> Result<(), String> {
    if !KNOWN_TABLES.contains(&table) {
        return Err(format!("ensure_column: table '{table}' not in friction schema whitelist"));
    }
    if !KNOWN_COLUMNS.contains(&column) {
        return Err(format!("ensure_column: column '{column}' not in friction schema whitelist"));
    }
    if !sql_type.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '(' || c == ')') {
        return Err(format!("ensure_column: suspicious sql_type '{sql_type}'"));
    }
    let exists: bool = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("friction ensure_column pragma: {e}"))?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("friction ensure_column query: {e}"))?
        .filter_map(|r| r.ok())
        .any(|name| name == column);

    if !exists {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {sql_type}"
        ))
        .map_err(|e| format!("friction ensure_column add {table}.{column}: {e}"))?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Public API — session / workflow / event management
// ---------------------------------------------------------------------------

/// Start a new friction session for an agent. Returns the session_id.
pub fn start_session(agent_id: &str) -> Result<i64, String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "INSERT INTO friction_sessions (agent_id, started_at, status) VALUES (?1, ?2, 'active')",
        params![agent_id, now],
    ).map_err(|e| format!("start_session: {e}"))?;
    Ok(store.conn().last_insert_rowid())
}

/// End a friction session.
pub fn end_session(session_id: i64) -> Result<(), String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "UPDATE friction_sessions SET ended_at = ?1, status = 'closed' WHERE id = ?2",
        params![now, session_id],
    ).map_err(|e| format!("end_session: {e}"))?;
    Ok(())
}

/// Start a friction workflow within a session. Returns workflow_id.
pub fn start_workflow(session_id: i64, intent: &str, guild: &str, tool: &str) -> Result<i64, String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    let preview = crate::security::limits::truncate_bytes(intent, 200);
    store.conn().execute(
        "INSERT INTO friction_workflows (session_id, intent, guild, tool, started_at, status)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending')",
        params![session_id, preview, guild, tool, now],
    ).map_err(|e| format!("start_workflow: {e}"))?;
    Ok(store.conn().last_insert_rowid())
}

/// End a workflow with its final status and round-trip count.
pub fn end_workflow(workflow_id: i64, status: &str, round_trips: i64) -> Result<(), String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "UPDATE friction_workflows SET completed_at = ?1, status = ?2, round_trips = ?3 WHERE id = ?4",
        params![now, status, round_trips, workflow_id],
    ).map_err(|e| format!("end_workflow: {e}"))?;

    // Compute TTFUA if first_result_at was set
    let ttfua: Option<f64> = store.conn().query_row(
        "SELECT CASE WHEN first_result_at IS NOT NULL
         THEN (julianday(first_result_at) - julianday(started_at)) * 86400.0
         ELSE NULL END FROM friction_workflows WHERE id = ?1",
        params![workflow_id],
        |r| r.get(0),
    ).unwrap_or(None);

    if let Some(seconds) = ttfua {
        store.conn().execute(
            "UPDATE friction_workflows SET ttfua_seconds = ?1 WHERE id = ?2",
            params![seconds, workflow_id],
        ).ok();
    }

    Ok(())
}

/// Record the first result from a workflow (successful or not).
/// Used to compute TTFUA: time from workflow start to first actionable output.
pub fn record_workflow_result(workflow_id: i64) -> Result<(), String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "UPDATE friction_workflows SET first_result_at = ?1
         WHERE id = ?2 AND first_result_at IS NULL",
        params![now, workflow_id],
    ).map_err(|e| format!("record_workflow_result: {e}"))?;
    Ok(())
}

/// Log a friction event without a workflow binding. For use from the router
/// and handler_do where workflow context is not available.
pub fn log_friction_event_standalone(event_type: &str, description: &str) -> Result<i64, String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "INSERT INTO friction_events (workflow_id, event_type, timestamp, description, resolved)
         VALUES (0, ?1, ?2, ?3, 0)",
        params![event_type, now, description],
    ).map_err(|e| format!("log_friction_standalone: {e}"))?;
    Ok(store.conn().last_insert_rowid())
}

/// Intervalo mínimo entre warns por fallo al escribir un evento de fricción.
const FRICTION_WARN_INTERVAL_SECS: u64 = 60;

/// Rate limiter del warn de fricción (mismo patrón que `audit_or_warn` de
/// `handler_do/audit.rs`): como mucho 1 warn/minuto + contador de suprimidos.
struct FrictionWarnLimiter {
    last_warn_secs: AtomicU64,
    suppressed: AtomicU64,
}

impl FrictionWarnLimiter {
    const fn new() -> Self {
        Self {
            last_warn_secs: AtomicU64::new(0),
            suppressed: AtomicU64::new(0),
        }
    }

    /// Registra un fallo. `Some(suprimidos)` si toca warn (resetea contador),
    /// `None` si se suprime por el rate limit.
    fn on_failure(&self, now_secs: u64) -> Option<u64> {
        let last = self.last_warn_secs.load(Ordering::Relaxed);
        if now_secs.saturating_sub(last) >= FRICTION_WARN_INTERVAL_SECS
            && self
                .last_warn_secs
                .compare_exchange(last, now_secs, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            Some(self.suppressed.swap(0, Ordering::Relaxed))
        } else {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

static FRICTION_WARN_LIMITER: FrictionWarnLimiter = FrictionWarnLimiter::new();

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Best-effort: escribe un evento de fricción y, si falla, deja un
/// `tracing::warn!` rate-limited (1/minuto + `suppressed`). No cambia el
/// retorno `()` de los helpers públicos que lo usan.
pub(crate) fn friction_or_warn(event_type: &str, description: &str) {
    if let Err(error) = log_friction_event_standalone(event_type, description)
        && let Some(suppressed) = FRICTION_WARN_LIMITER.on_failure(now_unix_secs())
    {
        tracing::warn!(
            error = %error,
            event_type,
            suppressed,
            "friction event write failed (best-effort; el flujo continua)"
        );
    }
}

/// Shorthand: log a routing mismatch (wrong guild selected, tool call failed).
pub fn log_routing_mismatch(intent: &str, guild: &str, tool: &str, error: &str) {
    let desc = format!("intent='{intent}' routed to guild={guild} tool={tool} — {error:.100}");
    friction_or_warn("routing_mismatch", &desc);
}

/// Shorthand: log a command blocklist rejection.
pub fn log_blocklist_rejection(intent: &str, command: &str) {
    let desc = format!("intent='{intent}' blocked: '{command}' not in allowed command list");
    friction_or_warn("command_blocklist_rejection", &desc);
}

/// Shorthand: log a semantic precision failure (retrieval returned noise).
pub fn log_semantic_noise(intent: &str, expected_guild: &str, actual_guild: &str) {
    let desc = format!("intent='{intent}' expected guild={expected_guild} but semantic similarity routed to guild={actual_guild}");
    friction_or_warn("semantic_precision_failure", &desc);
}

pub fn log_friction_event(
    workflow_id: i64,
    event_type: &str,
    description: &str,
) -> Result<i64, String> {
    let store = open_friction_db()?;
    let now = chrono::Utc::now().to_rfc3339();
    store.conn().execute(
        "INSERT INTO friction_events (workflow_id, event_type, timestamp, description, resolved)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![workflow_id, event_type, now, description],
    ).map_err(|e| format!("log_friction_event: {e}"))?;
    Ok(store.conn().last_insert_rowid())
}

/// Mark a friction event as resolved.
pub fn resolve_friction_event(event_id: i64, resolution: &str) -> Result<(), String> {
    let store = open_friction_db()?;
    store.conn().execute(
        "UPDATE friction_events SET resolved = 1, resolution = ?1 WHERE id = ?2",
        params![resolution, event_id],
    ).map_err(|e| format!("resolve_friction_event: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

/// Friction summary for a session.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FrictionStats {
    pub total_workflows: i64,
    pub completed_workflows: i64,
    pub failed_workflows: i64,
    pub total_events: i64,
    pub resolved_events: i64,
    pub manual_interventions: i64,
    pub routing_errors: i64,
    pub routing_ambiguous: i64,
    pub coloquio_roundtrips: i64,
    pub timeouts: i64,
    pub retries: i64,
    pub guild_errors: i64,
    pub avg_round_trips: f64,
    pub total_friction_score: f64,
    pub avg_ttfua_seconds: f64,
    pub median_ttfua_seconds: f64,
}

/// Get friction stats for a session.
pub fn get_session_friction(session_id: i64) -> Result<FrictionStats, String> {
    let store = open_friction_db()?;
    let conn = store.conn();

    let stats = FrictionStats {
        total_workflows: conn.query_row(
            "SELECT COUNT(*) FROM friction_workflows WHERE session_id = ?1",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0),
        completed_workflows: conn.query_row(
            "SELECT COUNT(*) FROM friction_workflows WHERE session_id = ?1 AND status = 'completed'",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0),
        failed_workflows: conn.query_row(
            "SELECT COUNT(*) FROM friction_workflows WHERE session_id = ?1 AND status = 'failed'",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0),
        total_events: conn.query_row(
            "SELECT COUNT(*) FROM friction_events e JOIN friction_workflows w ON e.workflow_id = w.id WHERE w.session_id = ?1",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0),
        resolved_events: conn.query_row(
            "SELECT COUNT(*) FROM friction_events e JOIN friction_workflows w ON e.workflow_id = w.id WHERE w.session_id = ?1 AND e.resolved = 1",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0),
        manual_interventions: count_events(conn, session_id, "manual_intervention"),
        routing_errors: count_events(conn, session_id, "routing_error"),
        routing_ambiguous: count_events(conn, session_id, "routing_ambiguous"),
        coloquio_roundtrips: count_events(conn, session_id, "coloquio_roundtrip"),
        timeouts: count_events(conn, session_id, "timeout"),
        retries: count_events(conn, session_id, "retry"),
        guild_errors: count_events(conn, session_id, "guild_error"),
        avg_round_trips: conn.query_row(
            "SELECT COALESCE(AVG(round_trips), 0.0) FROM friction_workflows WHERE session_id = ?1",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0.0),
        total_friction_score: compute_friction_score(conn, session_id),
        avg_ttfua_seconds: conn.query_row(
            "SELECT COALESCE(AVG(ttfua_seconds), 0.0) FROM friction_workflows WHERE session_id = ?1 AND ttfua_seconds IS NOT NULL",
            params![session_id], |r| r.get(0),
        ).unwrap_or(0.0),
        median_ttfua_seconds: compute_median_ttfua(conn, session_id),
    };

    Ok(stats)
}

fn count_events(conn: &rusqlite::Connection, session_id: i64, event_type: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM friction_events e JOIN friction_workflows w ON e.workflow_id = w.id WHERE w.session_id = ?1 AND e.event_type = ?2",
        params![session_id, event_type], |r| r.get(0),
    ).unwrap_or(0)
}

fn compute_median_ttfua(conn: &rusqlite::Connection, session_id: i64) -> f64 {
    // Category (c): a missing/drifted audit schema is an operational error,
    // not a reason to panic the request that is reading observability data.
    let values: Vec<f64> = match conn.prepare(
        "SELECT ttfua_seconds FROM friction_workflows WHERE session_id = ?1 AND ttfua_seconds IS NOT NULL ORDER BY ttfua_seconds",
    ) {
        Ok(mut stmt) => match stmt.query_map(params![session_id], |r| r.get(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => return 0.0,
        },
        Err(_) => return 0.0,
    };
    if values.is_empty() { return 0.0; }
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) { (values[mid-1] + values[mid]) / 2.0 } else { values[mid] }
}

/// Composite friction score: higher = more friction.
///
/// ## Weights (provisional — calibrated via synthetic analysis Jul 2026)
/// | Event type           | Weight | Rationale |
/// |----------------------|--------|-----------|
/// | manual_intervention  | 5.0    | Direct human cost — agent failed autonomously, worst signal |
/// | routing_error        | 3.0    | Wrong guild selected, wastes round-trip; medium-high severity |
/// | timeout              | 2.0    | Timeout == slow response + likely retry; pairs with retry at same weight |
/// | retry                | 2.0    | Wasted work + latency; pairs with timeout at same weight |
/// | guild_error          | 1.0    | Guild-level failure but may resolve internally; minor |
/// | routing_ambiguous    | 1.0    | Ambiguity is normal in routing; minor unless persistent |
/// | coloquio_roundtrip   | 0.5    | Coordination overhead; lowest severity, part of normal workflow |
///
/// **Status:** PROVISIONAL. Synthetic analysis (80 sessions, 6 profiles) shows
/// all 7 weights are FRAGILE under ±50% perturbation (~11-13 mean rank shift)
/// because event types are highly correlated — sessions with many manual_interventions
/// also have routing_errors, retries, etc. The weights are ADEQUATE for binary
/// separation (high-friction score ~108 vs smooth ~0) but granular ranking within
/// the middle band is unreliable. Re-calibrate when >50 real sessions with events exist.
/// Consider simplifying to 3 tiers: Critical=5, Significant=2, Minor=1.
fn compute_friction_score(conn: &rusqlite::Connection, session_id: i64) -> f64 {
    let weights: Vec<(&str, f64)> = vec![
        ("manual_intervention", 5.0),
        ("routing_error", 3.0),
        ("timeout", 2.0),
        ("retry", 2.0),
        ("guild_error", 1.0),
        ("routing_ambiguous", 1.0),
        ("coloquio_roundtrip", 0.5),
    ];
    let total: f64 = weights.iter().map(|(et, w)| {
        count_events(conn, session_id, et) as f64 * w
    }).sum();
    (total * 10.0).round() / 10.0
}

/// Global friction stats across all sessions (for dashboard).
#[derive(Debug, Clone, serde::Serialize)]
pub struct GlobalFrictionStats {
    pub total_sessions: i64,
    pub total_workflows: i64,
    pub total_events: i64,
    pub manual_interventions: i64,
    pub routing_errors: i64,
    pub routing_ambiguous: i64,
    pub coloquio_roundtrips: i64,
    pub timeouts: i64,
    pub retries: i64,
    pub guild_errors: i64,
    pub avg_round_trips_per_workflow: f64,
    pub total_friction_score: f64,
    pub avg_ttfua_seconds: f64,
}

pub fn get_global_friction_stats() -> GlobalFrictionStats {
    let store = match open_friction_db() {
        Ok(s) => s,
        Err(_) => return GlobalFrictionStats {
            total_sessions: 0, total_workflows: 0, total_events: 0,
            manual_interventions: 0, routing_errors: 0, routing_ambiguous: 0,
            coloquio_roundtrips: 0, timeouts: 0, retries: 0, guild_errors: 0,
            avg_round_trips_per_workflow: 0.0, total_friction_score: 0.0,
            avg_ttfua_seconds: 0.0,
        },
    };
    let conn = store.conn();

    let total_sessions: i64 = conn.query_row("SELECT COUNT(*) FROM friction_sessions", [], |r| r.get(0)).unwrap_or(0);
    let total_workflows: i64 = conn.query_row("SELECT COUNT(*) FROM friction_workflows", [], |r| r.get(0)).unwrap_or(0);
    let total_events: i64 = conn.query_row("SELECT COUNT(*) FROM friction_events", [], |r| r.get(0)).unwrap_or(0);

    let avg_rt: f64 = conn.query_row(
        "SELECT COALESCE(AVG(round_trips), 0.0) FROM friction_workflows", [], |r| r.get(0)
    ).unwrap_or(0.0);

    // Sum friction score across all sessions
    // Category (c): statistics remain available with zero score if the
    // optional audit schema cannot be queried, rather than panicking.
    let rows: Vec<i64> = match conn.prepare("SELECT id FROM friction_sessions") {
        Ok(mut stmt) => match stmt.query_map([], |r| r.get(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    };

    let total_score: f64 = rows.iter().map(|sid| compute_friction_score(conn, *sid)).sum();

    GlobalFrictionStats {
        total_sessions,
        total_workflows,
        total_events,
        manual_interventions: count_event_type_global(conn, "manual_intervention"),
        routing_errors: count_event_type_global(conn, "routing_error"),
        routing_ambiguous: count_event_type_global(conn, "routing_ambiguous"),
        coloquio_roundtrips: count_event_type_global(conn, "coloquio_roundtrip"),
        timeouts: count_event_type_global(conn, "timeout"),
        retries: count_event_type_global(conn, "retry"),
        guild_errors: count_event_type_global(conn, "guild_error"),
        avg_round_trips_per_workflow: avg_rt,
        total_friction_score: (total_score * 10.0).round() / 10.0,
        avg_ttfua_seconds: conn.query_row(
            "SELECT COALESCE(AVG(ttfua_seconds), 0.0) FROM friction_workflows WHERE ttfua_seconds IS NOT NULL",
            [], |r| r.get(0),
        ).unwrap_or(0.0),
    }
}

fn count_event_type_global(conn: &rusqlite::Connection, event_type: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM friction_events WHERE event_type = ?1",
        params![event_type], |r| r.get(0),
    ).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);
    use super::TEST_DB_MUTEX as TEST_MUTEX;

    fn unique_agent() -> String {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("test-friction-agent-{n}")
    }

    /// Point every friction call in THIS test at a dedicated temp DB (one per
    /// test, unique within the process). Production keeps `./data/audit.db`;
    /// tests never touch it, so the live kernel can hold it without flaking us.
    fn unique_test_db() {
        set_unique_test_db();
    }

    #[test]
    fn test_full_friction_lifecycle() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();
        let agent = unique_agent();

        // Start session
        let sid = start_session(&agent).expect("start_session failed");
        assert!(sid > 0);

        // Start workflow
        let wid = start_workflow(sid, "fix bug in routing", "code", "code_analyze")
            .expect("start_workflow failed");
        assert!(wid > 0);

        // Log events
        let e1 = log_friction_event(wid, "routing_error", "intent was routed to wrong guild")
            .expect("log_event failed");
        assert!(e1 > 0);

        let e2 = log_friction_event(wid, "manual_intervention", "agent specified guild=bash manually")
            .expect("log_event failed");
        assert!(e2 > 0);

        let e3 = log_friction_event(wid, "retry", "retried with correct guild")
            .expect("log_event failed");
        assert!(e3 > 0);

        // Resolve one event
        resolve_friction_event(e1, "added verb trigger to matcher.rs").expect("resolve failed");

        // End workflow with 3 round-trips
        end_workflow(wid, "completed", 3).expect("end_workflow failed");

        // End session
        end_session(sid).expect("end_session failed");

        // Get stats
        let stats = get_session_friction(sid).expect("get_session_friction failed");
        assert_eq!(stats.total_workflows, 1);
        assert_eq!(stats.completed_workflows, 1);
        assert_eq!(stats.total_events, 3);
        assert_eq!(stats.resolved_events, 1);
        assert_eq!(stats.routing_errors, 1);
        assert_eq!(stats.manual_interventions, 1);
        assert_eq!(stats.retries, 1);
        assert_eq!(stats.avg_round_trips, 3.0);
        assert!(stats.total_friction_score > 0.0);
    }

    #[test]
    fn test_empty_session_has_zero_friction() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();
        let agent = unique_agent();
        let sid = start_session(&agent).expect("start_session failed");
        end_session(sid).expect("end_session failed");
        let stats = get_session_friction(sid).expect("get_session_friction failed");
        assert_eq!(stats.total_workflows, 0);
        assert_eq!(stats.total_events, 0);
        assert_eq!(stats.total_friction_score, 0.0);
    }

    #[test]
    fn test_multiple_workflows() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();
        let agent = unique_agent();
        let sid = start_session(&agent).expect("start_session failed");

        for i in 0..3 {
            let wid = start_workflow(sid, &format!("task {i}"), "bash", "bash_execute")
                .expect("start_workflow failed");
            if i == 1 {
                log_friction_event(wid, "timeout", "command timed out").expect("log failed");
            }
            end_workflow(wid, "completed", 0).expect("end_workflow failed");
        }
        end_session(sid).expect("end_session failed");

        let stats = get_session_friction(sid).expect("get_session_friction failed");
        assert_eq!(stats.total_workflows, 3);
        assert_eq!(stats.completed_workflows, 3);
        assert_eq!(stats.timeouts, 1);
    }

    #[test]
    fn test_ttfua_computed_on_record_result() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();
        let agent = unique_agent();
        let sid = start_session(&agent).expect("start_session failed");
        let wid = start_workflow(sid, "slow task", "bash", "bash_execute")
            .expect("start_workflow failed");

        // Simulate a delay between workflow start and first useful result.
        std::thread::sleep(std::time::Duration::from_millis(50));
        record_workflow_result(wid).expect("record_workflow_result failed");
        end_workflow(wid, "completed", 0).expect("end_workflow failed");
        end_session(sid).expect("end_session failed");

        let stats = get_session_friction(sid).expect("get_session_friction failed");
        assert!(stats.avg_ttfua_seconds > 0.0, "TTFUA should be positive after a real delay");
        assert!(stats.avg_ttfua_seconds < 5.0, "TTFUA should be small for a 50ms test delay, got {}", stats.avg_ttfua_seconds);
        assert_eq!(stats.median_ttfua_seconds, stats.avg_ttfua_seconds, "single-sample median must equal the average");
    }

    #[test]
    fn test_ttfua_null_without_recorded_result() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();
        let agent = unique_agent();
        let sid = start_session(&agent).expect("start_session failed");
        let wid = start_workflow(sid, "no result recorded", "bash", "bash_execute")
            .expect("start_workflow failed");
        end_workflow(wid, "completed", 0).expect("end_workflow failed");
        end_session(sid).expect("end_session failed");

        let stats = get_session_friction(sid).expect("get_session_friction failed");
        assert_eq!(stats.avg_ttfua_seconds, 0.0, "no TTFUA samples should average to the COALESCE default");
    }

    /// (2026-10-03, flake de security::llm_examples) Un hilo que NUNCA entro
    /// al protocolo de test-DB (codigo de produccion ejercitado por otro test:
    /// friction de handler_do/routing, tiebreak del matcher) JAMAS debe
    /// aterrizar su escritura en la DB unica de OTRO test. La implementacion
    /// anterior redirigia via un Mutex<Option<PathBuf>> GLOBAL: cualquier
    /// escritura no sincronizada resolvia a la DB del ultimo test participante
    /// y corrompia sus asserts (stats.total == 40, agreement 1/3).
    /// Determinista: join() ordena la escritura ajena estrictamente entre el
    /// setup de la DB unica y el conteo de filas.
    #[test]
    fn test_foreign_thread_write_never_reaches_unique_test_db() {
        use std::thread;

        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        unique_test_db();

        // Semilla: crea el fichero + schema de la DB unica de ESTE test.
        log_friction_event_standalone("isolation_seed", "owner thread write")
            .expect("seed write");

        let unique_path = friction_db_path();
        assert!(
            unique_path.to_string_lossy().contains("tylluan_friction_test_"),
            "expected this test's unique DB, got {}",
            unique_path.display()
        );

        // Escritor ajeno estilo produccion (sin set_unique_test_db en su hilo).
        let probe = thread::spawn(|| {
            let foreign_path = friction_db_path();
            let _ = log_friction_event_standalone("isolation_probe", "foreign thread write");
            foreign_path
        });
        let foreign_path = probe.join().expect("probe thread panicked");

        assert_ne!(
            foreign_path, unique_path,
            "a thread that never called set_unique_test_db() must not resolve to this test's unique DB"
        );
        assert!(
            foreign_path.to_string_lossy().contains("tylluan_friction_scratch_"),
            "foreign thread must fall back to the per-process scratch DB, got {}",
            foreign_path.display()
        );

        let count: i64 = rusqlite::Connection::open(&unique_path)
            .expect("open unique db")
            .query_row("SELECT COUNT(*) FROM friction_events", [], |r| r.get(0))
            .expect("count events");
        assert_eq!(
            count, 1,
            "a foreign-thread friction write landed in this test's unique DB — the security::llm_examples flake is back"
        );

        // Control positivo: la escritura del PROPIO hilo sigue en su DB unica.
        log_friction_event_standalone("isolation_probe_main", "owner thread write again")
            .expect("owner write #2");
        let count: i64 = rusqlite::Connection::open(&unique_path)
            .expect("reopen unique db")
            .query_row("SELECT COUNT(*) FROM friction_events", [], |r| r.get(0))
            .expect("count events #2");
        assert_eq!(count, 2, "the owning thread's writes must land in its unique DB");
    }

    /// (2026-10-15) El scratch DB de los builds de test se resolvia SOLO por
    /// `process::id()` y nunca se borraba: un proceso posterior que reutilizara
    /// ese PID heredaba el fichero -- y sus filas -- del anterior. %TEMP% ya
    /// acumulaba 299 scratch + 3566 unicos el 2026-10-15, y toda escritura o
    /// lectura que resuelve ahi (cualquier hilo que no opted al protocolo:
    /// tareas `tokio::spawn`, `spawn_blocking`, escritores de produccion en
    /// hilos ajenos) podia ver filas de OTRO proceso: el sintoma "esperaba N
    /// filas de telemetria y vio M" de esta familia.
    ///
    /// Determinista: planta el fichero heredado exacto que el esquema antiguo
    /// habria reutilizado y exige que el escritor ajeno parta de cero.
    #[test]
    fn scratch_db_never_inherits_a_previous_process_file() {
        use std::thread;

        let legacy = std::env::temp_dir().join(format!(
            "tylluan_friction_scratch_{}.db",
            std::process::id()
        ));
        // "Un proceso anterior con este mismo PID dejo 6 eventos aqui".
        {
            let conn = rusqlite::Connection::open(&legacy).expect("open legacy scratch db");
            ensure_schema(&conn).expect("legacy schema");
            for i in 0..6 {
                conn.execute(
                    "INSERT INTO friction_events (workflow_id, event_type, timestamp, description, resolved)
                     VALUES (0, ?1, '2026-10-01T00:00:00Z', 'inherited from an earlier process', 0)",
                    params![format!("stale_event_{i}")],
                )
                .expect("plant inherited row");
            }
        }

        // Hilo ajeno: nunca llamo a set_unique_test_db(), asi que resuelve al
        // scratch DB de ESTE proceso. Escribe una sola vez.
        let (resolved, stale_rows) = thread::spawn(|| {
            log_friction_event_standalone("probe_after_pid_reuse", "this process's own write")
                .expect("foreign write");
            let path = friction_db_path();
            let conn = rusqlite::Connection::open(&path).expect("open resolved scratch db");
            let stale: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM friction_events WHERE event_type LIKE 'stale_event%'",
                    [],
                    |r| r.get(0),
                )
                .expect("count inherited events");
            (path, stale)
        })
        .join()
        .expect("probe thread panicked");

        assert_ne!(
            resolved, legacy,
            "the test-build scratch DB is keyed on process::id() alone, so a later process \
             with this reused PID inherits the previous process's rows ({})",
            legacy.display()
        );
        assert_eq!(
            stale_rows, 0,
            "a foreign-thread write must land in this process's OWN fresh scratch DB, \
             not in a file inherited from an earlier process (saw {stale_rows} inherited \
             rows at {})",
            resolved.display()
        );

        // Solo se limpia el fichero plantado: el scratch resuelto es el que usan
        // los demas tests del proceso y lo gestiona la politica de %TEMP%.
        let _ = std::fs::remove_file(&legacy);
    }

    // -----------------------------------------------------------------------
    // FrictionStore isolation test — two stores, two paths, no shared mutex
    // -----------------------------------------------------------------------

    #[test]
    fn test_two_stores_concurrent_no_shared_mutex() {
        use std::thread;

        // Create two fully independent temp directories — no TEST_DB_PATH,
        // no TEST_DB_MUTEX needed. Each thread owns its own FrictionStore.
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let path_a = dir_a.path().join("friction_a.db");
        let path_b = dir_b.path().join("friction_b.db");
        let verify_path_a = path_a.clone();

        let handle_a = thread::spawn(move || {
            let store = FrictionStore::open(&path_a).expect("open store A");
            let conn = store.conn();
            conn.execute(
                "INSERT INTO friction_sessions (agent_id, started_at, status) VALUES ('agent_a', '2026-01-01', 'active')",
                [],
            )
            .unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM friction_sessions", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1, "store A should have exactly 1 session");
        });

        let handle_b = thread::spawn(move || {
            let store = FrictionStore::open(&path_b).expect("open store B");
            let conn = store.conn();
            // Insert 3 sessions — store B has more data than store A
            for i in 0..3 {
                conn.execute(
                    "INSERT INTO friction_sessions (agent_id, started_at, status) VALUES (?1, '2026-01-01', 'active')",
                    params![format!("agent_b_{i}")],
                )
                .unwrap();
            }
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM friction_sessions", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 3, "store B should have exactly 3 sessions");
        });

        handle_a.join().expect("thread A panicked");
        handle_b.join().expect("thread B panicked");

        // Verify store A was not contaminated by store B
        let verify = FrictionStore::open(&verify_path_a).unwrap();
        let count_a: i64 = verify
            .conn()
            .query_row("SELECT COUNT(*) FROM friction_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count_a, 1, "store A still has exactly 1 session after both threads ran");
    }

    /// T-DSH-77: el rate limit del warn de fricción es 1/minuto y cuenta los
    /// fallos suprimidos. Instancia local para no tocar el estado global.
    #[test]
    fn friction_warn_limiter_warns_once_per_minute_and_counts_suppressed() {
        use super::{FrictionWarnLimiter, FRICTION_WARN_INTERVAL_SECS};
        let limiter = FrictionWarnLimiter::new();
        assert_eq!(limiter.on_failure(100), Some(0));
        assert_eq!(limiter.on_failure(101), None);
        assert_eq!(limiter.on_failure(100 + FRICTION_WARN_INTERVAL_SECS - 1), None);
        assert_eq!(limiter.on_failure(100 + FRICTION_WARN_INTERVAL_SECS), Some(2));
    }

    /// T-DSH-77: si la escritura del evento falla, el helper avisa y los
    /// call-sites conservan su retorno `()`. Fuerza el fallo apuntando el path
    /// thread-local de la DB de fricción a un directorio.
    #[test]
    fn friction_or_warn_warns_on_failure_and_keeps_unit_return() {
        use super::{friction_or_warn, log_routing_mismatch, TEST_DB_MUTEX, TEST_DB_PATH};
        let _guard = TEST_DB_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = std::env::temp_dir().join(format!("friction_or_warn_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear directorio temporal");
        TEST_DB_PATH.with(|cell| *cell.borrow_mut() = Some(dir.clone()));

        let captured = crate::test_support::capture_warns(|| {
            // Un directorio no es una DB válida: `open_friction_db` falla.
            let () = friction_or_warn("test_event", "descripcion");
            // Los helpers públicos mantienen su retorno `()`.
            log_routing_mismatch("intent", "guild", "tool", "err");
        });

        TEST_DB_PATH.with(|cell| *cell.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            captured.contains("friction event write failed"),
            "el fallo debe avisar, got: {captured}"
        );
    }
}
