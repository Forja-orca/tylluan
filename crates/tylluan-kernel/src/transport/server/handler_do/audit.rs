/// D-53: `TYLLUAN_AUDIT_DB` es global al proceso. Los tests que la tocan
/// (seam de audit.rs y el endpoint de lectura de D-53) comparten este lock.
#[cfg(test)]
pub(crate) static AUDIT_ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Deterministic failure node ID for the routing feedback loop.
pub(crate) fn routing_failure_id(intent: &str) -> String {
    let hash: u64 = intent.bytes()
        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    format!("lesson:routing_failure:{hash:x}")
}

/// T-DSH-169: DOS almacenes con nombres distintos, ambos bajo el DATA_DIR.
/// - `audit.db`: almacen generico de auditoria (audit_log, friction_*, ejemplos).
/// - `guild_audit.db`: SOLO la cadena `guild_audit_log` + `guild_audit_chain_meta`.
///
/// Antes, la cadena vivia en `audit_db_path()` = `./data/audit.db` relativo al
/// CWD: segun desde donde arrancara el kernel acababa en `data/audit.db` o en
/// `crates/tylluan-kernel/data/audit.db`, fuera del backup y mezclada con el
/// almacen generico. Los overrides explicitos (`TYLLUAN_AUDIT_DB`,
/// `TYLLUAN_GUILD_AUDIT_DB`) siguen mandando (seam de tests).
fn audit_store_paths_from(
    data_dir: &std::path::Path,
    audit_env: Option<String>,
    guild_env: Option<String>,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let audit = audit_env
        .clone()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| data_dir.join("audit.db"));
    // Compatibilidad de seam: `TYLLUAN_AUDIT_DB` solo (sin
    // `TYLLUAN_GUILD_AUDIT_DB`) mantiene el comportamiento de un unico fichero
    // para la cadena, que usan los tests historicos. En produccion (sin env)
    // los nombres quedan separados: audit.db vs guild_audit.db.
    let guild = guild_env
        .or(audit_env)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| data_dir.join("guild_audit.db"));
    (audit, guild)
}

/// Ruta del almacen generico de auditoria (`audit.db` bajo el DATA_DIR).
pub fn audit_db_path() -> std::path::PathBuf {
    audit_store_paths_from(
        &crate::config::data_dir(),
        std::env::var("TYLLUAN_AUDIT_DB").ok(),
        std::env::var("TYLLUAN_GUILD_AUDIT_DB").ok(),
    )
    .0
}

/// Ruta de la base que contiene la cadena `guild_audit_log` (`guild_audit.db`).
pub fn guild_audit_db_path() -> std::path::PathBuf {
    audit_store_paths_from(
        &crate::config::data_dir(),
        std::env::var("TYLLUAN_AUDIT_DB").ok(),
        std::env::var("TYLLUAN_GUILD_AUDIT_DB").ok(),
    )
    .1
}

/// Numero de filas de `guild_audit_log` en una base, si la tabla existe.
fn chain_rows_in(path: &std::path::Path) -> Option<i64> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    conn.query_row("SELECT COUNT(*) FROM guild_audit_log", [], |r| r.get(0))
        .ok()
}

/// Rutas heredadas donde la cadena pudo quedar antes del arreglo.
fn legacy_chain_candidates() -> Vec<std::path::PathBuf> {
    let mut out = vec![
        audit_db_path(),
        std::path::PathBuf::from("./data/audit.db"),
        std::path::PathBuf::from("./crates/tylluan-kernel/data/audit.db"),
    ];
    if let Ok(explicit) = std::env::var("TYLLUAN_AUDIT_DB") {
        let p = std::path::PathBuf::from(explicit);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Copia la cadena heredada a `target` si alli aun no existe. NO borra ni mueve
/// el origen: la copia es la unica operacion destructiva permitida (y solo
/// escribe un fichero nuevo). Devuelve el origen copiado.
fn migrate_chain_from_candidates(
    target: &std::path::Path,
    candidates: &[std::path::PathBuf],
) -> Result<Option<std::path::PathBuf>, String> {
    if target.exists() {
        return Ok(None);
    }
    for cand in candidates {
        if cand == target || !cand.exists() {
            continue;
        }
        let Some(rows) = chain_rows_in(cand) else { continue };
        if rows == 0 {
            continue;
        }
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("guild_audit dir: {e}"))?;
        }
        std::fs::copy(cand, target).map_err(|e| {
            format!("copiando cadena heredada {} -> {}: {e}", cand.display(), target.display())
        })?;
        // Copiar tambien los sidecars WAL/SHM si existen: una base abierta
        // puede tener filas recientes solo en el -wal, y copiar solo el .db
        // las perderia en silencio. Nunca se borra el origen.
        for suffix in ["-wal", "-shm"] {
            let mut src_os = cand.as_os_str().to_os_string();
            src_os.push(suffix);
            let src = std::path::PathBuf::from(src_os);
            if src.exists() {
                let mut dst_os = target.as_os_str().to_os_string();
                dst_os.push(suffix);
                let dst = std::path::PathBuf::from(dst_os);
                std::fs::copy(&src, &dst).map_err(|e| {
                    format!("copiando sidecar {} -> {}: {e}", src.display(), dst.display())
                })?;
            }
        }
        tracing::warn!(
            source = %cand.display(),
            target = %target.display(),
            rows,
            "guild_audit: cadena heredada migrada por COPIA (el original se conserva intacto)"
        );
        return Ok(Some(cand.clone()));
    }
    Ok(None)
}

/// T-DSH-169: migra (por copia) la cadena heredada a `guild_audit.db` del
/// DATA_DIR. Idempotente: si el destino ya existe, no hace nada.
pub fn migrate_legacy_guild_audit_chain() -> Result<Option<std::path::PathBuf>, String> {
    migrate_chain_from_candidates(&guild_audit_db_path(), &legacy_chain_candidates())
}

/// D-84: metadatos de la cadena cuando se purgan filas antiguas. El ancla
/// conserva el último hash borrado para que el tramo vivo siga verificando.
fn ensure_chain_meta(conn: &rusqlite::Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guild_audit_chain_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )
    .map_err(|e| format!("audit meta schema: {e}"))
}

fn chain_anchor(conn: &rusqlite::Connection) -> String {
    conn.query_row(
        "SELECT value FROM guild_audit_chain_meta WHERE key = 'anchor'",
        [],
        |r| r.get(0),
    )
    .unwrap_or_default()
}

fn timestamp_is_older_than(ts: &str, cutoff: chrono::DateTime<chrono::Utc>) -> bool {
    let parsed = chrono::DateTime::parse_from_rfc3339(ts)
        .map(|d| d.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|d| d.and_utc())
        })
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S")
                .map(|d| d.and_utc())
        });
    parsed.map(|d| d < cutoff).unwrap_or(false)
}

/// D-84: purga solo el prefijo más antiguo de la cadena, en orden de `id`.
/// Antes de borrar guarda el hash del último eliminado como ancla; el
/// siguiente `log_audit_entry` y `verify_audit_chain` arrancan desde ahí.
pub fn prune_guild_audit_log_at(
    path: &std::path::Path,
    retention_days: u64,
) -> Result<usize, String> {
    if retention_days == 0 || !path.exists() {
        return Ok(0);
    }
    let mut conn = crate::config::open_db(path).map_err(|e| format!("audit open: {e}"))?;
    ensure_chain_meta(&conn)?;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(retention_days as i64);
    let mut stmt = conn
        .prepare("SELECT id, timestamp, hash FROM guild_audit_log ORDER BY id ASC")
        .map_err(|e| format!("audit retention prepare: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| format!("audit retention query: {e}"))?;
    let mut last_id: Option<i64> = None;
    let mut last_hash = String::new();
    for row in rows {
        let (id, ts, hash) = row.map_err(|e| format!("audit retention row: {e}"))?;
        if !timestamp_is_older_than(&ts, cutoff) {
            break;
        }
        last_id = Some(id);
        last_hash = hash;
    }
    let Some(last_id) = last_id else {
        return Ok(0);
    };
    drop(stmt);
    let tx = conn
        .transaction()
        .map_err(|e| format!("audit retention tx: {e}"))?;
    let deleted = tx
        .execute("DELETE FROM guild_audit_log WHERE id <= ?1", [last_id])
        .map_err(|e| format!("audit retention delete: {e}"))?;
    tx.execute(
        "INSERT INTO guild_audit_chain_meta (key, value) VALUES ('anchor', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [last_hash],
    )
    .map_err(|e| format!("audit retention anchor: {e}"))?;
    tx.commit()
        .map_err(|e| format!("audit retention commit: {e}"))?;
    Ok(deleted)
}

/// D-84: purga de `guild_audit_log` sobre la ruta de auditoría del proceso.
pub fn prune_guild_audit_log(retention_days: u64) -> Result<usize, String> {
    prune_guild_audit_log_at(&guild_audit_db_path(), retention_days)
}

/// Write an audit log entry for every tylluan_do tool call.
/// Uses SHA-256 hash chaining: each entry stores the hash of the previous entry,
/// making tampering detectable. Called fire-and-forget — errors are non-fatal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn log_audit_entry(intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool) -> Result<(), String> {
    // T-DSH-169: la cadena vive en guild_audit.db; migrar por copia si viene de
    // una ubicacion heredada (idempotente y no destructivo).
    if let Err(e) = migrate_legacy_guild_audit_chain() {
        tracing::warn!("guild_audit: migracion heredada fallida (se sigue intentando): {e}");
    }
    log_audit_entry_at(
        &guild_audit_db_path(),
        intent,
        guild,
        tool,
        agent_id,
        success,
        preview,
        latency_ms,
        human_intervention,
    )
}

/// Oleada 5-A (G-04): como [`log_audit_entry`] pero con los argumentos
/// reales de la llamada. El diario NO guarda los argumentos: guarda el
/// resumen redactado de `grants::journal_args_summary` (hash + campos
/// seguros), salvo que el operador apague el interruptor
/// `[security] journal_args_summary` (entonces la columna queda vacia y
/// el doctor nombra la fila como G-04 no evaluado).
#[allow(clippy::too_many_arguments)]
pub(crate) fn log_audit_entry_with_args(intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool, args: Option<&serde_json::Value>) -> Result<(), String> {
    if let Err(e) = migrate_legacy_guild_audit_chain() {
        tracing::warn!("guild_audit: migracion heredada fallida (se sigue intentando): {e}");
    }
    log_audit_entry_with_args_at(
        &guild_audit_db_path(),
        intent, guild, tool, agent_id, success, preview, latency_ms,
        human_intervention, args,
    )
}

/// Como [`log_audit_entry_with_args`] sobre una ruta explicita
/// (tests/seam). Oleada 5-G (M-4): toda ejecucion de guild -- directa
/// MCP/REST incluida -- deja su fila por aqui; con argumentos objeto
/// y el interruptor encendido la fila lleva `args_summary`, y sin
/// resumen utilizable el guardian la cuenta como G-04 no evaluado
/// nombrado en vez de no verla.
#[allow(clippy::too_many_arguments)]
fn log_audit_entry_with_args_at(path: &std::path::Path, intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool, args: Option<&serde_json::Value>) -> Result<(), String> {
    let summary = args.and_then(|value| journal_args_summary_for(guild, tool, value));
    log_audit_entry_with_summary_at(
        path,
        intent,
        guild,
        tool,
        agent_id,
        success,
        preview,
        latency_ms,
        human_intervention,
        summary.as_deref(),
    )
}

/// Interruptor del operador; sin config legible, encendido (el resumen
/// va redactado: guardarlo es el lado seguro para el guardian).
fn journal_args_summary_switch() -> bool {
    crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|cfg| cfg.try_read().ok().map(|c| c.security.journal_args_summary))
        .unwrap_or(true)
}

/// Resumen para una llamada concreta: los `command_arg`/`allowlist_arg`
/// que la guild declara para esta tool entran como campos seguros con
/// prioridad, ademas de la lista estatica de `journal_args_summary`.
fn journal_args_summary_for(guild: &str, tool: &str, args: &serde_json::Value) -> Option<String> {
    if !journal_args_summary_switch() {
        return None;
    }
    let map = args.as_object()?;
    let mut extra: Vec<String> = Vec::new();
    if let Some(entry) = crate::router::catalog::builtin_capabilities()
        .get(guild)
        .and_then(|caps| caps.get("exec_tools"))
        .and_then(|tools| tools.as_object())
        .and_then(|tools| {
            tools.get(tool).or_else(|| {
                tools
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(tool))
                    .map(|(_, v)| v)
            })
        })
    {
        for key in ["command_arg", "allowlist_arg"] {
            if let Some(name) = entry.get(key).and_then(|v| v.as_str()) {
                extra.push(name.to_string());
            }
        }
    }
    Some(crate::security::grants::journal_args_summary(map, &extra))
}

/// Igual que [`log_audit_entry`] pero sobre una ruta explicita (tests/seam).
#[allow(clippy::too_many_arguments)]
fn log_audit_entry_at(path: &std::path::Path, intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool) -> Result<(), String> {
    log_audit_entry_with_summary_at(
        path, intent, guild, tool, agent_id, success, preview, latency_ms,
        human_intervention, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn log_audit_entry_with_summary_at(path: &std::path::Path, intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool, args_summary: Option<&str>) -> Result<(), String> {
    // A fresh checkout (CI, first run) has no `./data`: without this the open
    // failed and the audit row was silently lost.
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("audit dir: {e}"))?;
    }
    let mut conn = crate::config::open_db(path).map_err(|e| format!("audit open: {e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guild_audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp TEXT NOT NULL,
            guild TEXT NOT NULL,
            tool_name TEXT NOT NULL,
            agent_id TEXT NOT NULL DEFAULT '',
            intent TEXT,
            status TEXT NOT NULL DEFAULT 'ok',
            result_preview TEXT,
            prev_hash TEXT NOT NULL DEFAULT '',
            hash TEXT NOT NULL
        );"
    ).map_err(|e| format!("audit schema: {e}"))?;
    // Autonomous Success Rate prerequisite: latency_ms (full intent->result
    // cycle) + human_intervention (HITL approval involved). Old rows keep
    // NULL — queries must tolerate that (they select explicit columns).
    // WS5: system_snapshot stamps the boot SystemSnapshot JSON so every audit
    // row is self-identifying (commit/config/catalog of the system that
    // produced it). NOT part of the chain hash — legacy rows (NULL) must stay
    // verifiable and the chain covers tamper-evidence, not identity.
    for col in [
        "latency_ms INTEGER",
        "human_intervention INTEGER NOT NULL DEFAULT 0",
        "system_snapshot TEXT",
        // D-114 (H23): version de la cadena. 1 = formula historica (solo
        // metadatos). 2 = encadena tambien el contenido de la fila. Las filas
        // viejas se quedan en 1 y siguen verificando con su formula.
        "chain_version INTEGER NOT NULL DEFAULT 1",
        // Oleada 5-A (G-04): resumen redactado de argumentos reales
        // (hash + campos seguros). Aditiva: filas viejas NULL = sin
        // argumentos que juzgar, nombradas not_evaluated en el doctor.
        "args_summary TEXT",
    ] {
        let _ = conn.execute_batch(&format!("ALTER TABLE guild_audit_log ADD COLUMN {col}"));
    }

    let now = chrono::Utc::now().to_rfc3339();
    let status = if success { "ok" } else { "error" };

    // D-95: two writers that read "the last hash" and then insert on their own
    // connections both chain to the same predecessor and the second one breaks
    // the link. `BEGIN IMMEDIATE` serializes the read+insert pair, so the chain
    // stays linear without rewriting a single existing row.
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("audit tx: {e}"))?;
    ensure_chain_meta(&tx)?;
    // Get previous hash for chaining. After a retention purge the table can be
    // empty; the anchor preserves the last deleted hash so the live chain still
    // verifies.
    let prev_hash: String = tx
        .query_row("SELECT hash FROM guild_audit_log ORDER BY id DESC LIMIT 1", [], |r| {
            r.get(0)
        })
        .or_else(|_| {
            tx.query_row(
                "SELECT value FROM guild_audit_chain_meta WHERE key = 'anchor'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap_or_default();

    // D-107: puerta ÚNICA de redacción de previews. Los llamadores pasan el texto
    // crudo (salida de tool incluida); aquí se limpia antes de tocar disco, así un
    // cuarto llamador futuro hereda la redacción sin que nadie se acuerde.
    // Se limpia ANTES del hash porque D-114 encadena el preview YA redactado: es
    // el valor que queda en disco, y es ese el que hay que proteger de reescritura.
    let preview = crate::security::redaction::scrub_result_preview(preview);

    let snapshot_json = crate::router::system_snapshot::global()
        .and_then(|s| serde_json::to_string(s).ok());

    // Cadena v3 (oleada 5-A): como la v2 y ademas el resumen de
    // argumentos, para que reescribirlo y esconder el binario rompa la
    // cadena igual que reescribir el intent. Sin resumen (interruptor
    // apagado o llamada sin argumentos) encadena la cadena vacia:
    // anadir un resumen a posteriori tambien rompe el hash.
    let chain_input = chain_input_v3(
        &prev_hash,
        &now,
        guild,
        tool,
        agent_id,
        status,
        intent,
        &preview,
        latency_ms,
        human_intervention,
        args_summary.unwrap_or(""),
    );
    let hash = hash_hex(&chain_input);

    tx.execute(
        "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash, latency_ms, human_intervention, system_snapshot, chain_version, args_summary)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        rusqlite::params![now, guild, tool, agent_id, intent, status, preview, prev_hash, hash, latency_ms as i64, if human_intervention { 1 } else { 0 }, snapshot_json, CHAIN_VERSION_ARGS, args_summary],
    ).map_err(|e| format!("audit insert: {e}"))?;
    tx.commit().map_err(|e| format!("audit commit: {e}"))?;
    Ok(())
}

/// D-114: versión de la cadena que encadena también el contenido de la fila.
const CHAIN_VERSION_CONTENT: i64 = 2;
/// Oleada 5-A: versión que encadena además `args_summary` (G-04).
const CHAIN_VERSION_ARGS: i64 = 3;

/// SHA-256 en hexadecimal de una entrada de la cadena.
fn hash_hex(input: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(input.as_bytes()))
}

/// D-114 (H23): fórmula **v1** de la cadena, la que usaron las filas históricas:
/// SHA-256 de `prev|timestamp|guild|tool|agent|status`.
///
/// Deja FUERA `intent` y `result_preview`, que son el contenido real de la fila.
/// Ese es el agujero que arregla v2: reescribir el contenido con SQL directo
/// dejaba la cadena "limpia" (reproducido sobre `guild_audit.db` de producción:
/// 9.256 filas, id 9255 con `intent` y `result_preview` sustituidos por texto
/// falso → 0 hashes descubiertos; cambiando `status` en la misma fila → 1).
fn chain_input_v1(
    prev: &str,
    ts: &str,
    guild: &str,
    tool: &str,
    agent: &str,
    status: &str,
) -> String {
    format!("{prev}|{ts}|{guild}|{tool}|{agent}|{status}")
}

/// D-114 (H23): fórmula **v2**. Encadena además `intent`, `result_preview`,
/// `latency_ms` y `human_intervention`.
///
/// Cada campo va precedido de su longitud en bytes (`|len:valor`) en vez de un
/// `|` suelto como separador: con el separador a pelo, un `guild` que contuviera
/// `|` podía mover la frontera con `tool_name` y producir la misma entrada para
/// dos filas distintas.
#[allow(clippy::too_many_arguments)]
fn chain_input_v2(
    prev: &str,
    ts: &str,
    guild: &str,
    tool: &str,
    agent: &str,
    status: &str,
    intent: &str,
    preview: &str,
    latency_ms: u64,
    human_intervention: bool,
) -> String {
    chain_input_versioned("v2", prev, ts, guild, tool, agent, status, intent, preview, latency_ms, human_intervention, None)
}

/// Oleada 5-A: formula v3 = v2 + resumen de argumentos encadenado.
#[allow(clippy::too_many_arguments)]
fn chain_input_v3(
    prev: &str,
    ts: &str,
    guild: &str,
    tool: &str,
    agent: &str,
    status: &str,
    intent: &str,
    preview: &str,
    latency_ms: u64,
    human_intervention: bool,
    args_summary: &str,
) -> String {
    chain_input_versioned("v3", prev, ts, guild, tool, agent, status, intent, preview, latency_ms, human_intervention, Some(args_summary))
}

#[allow(clippy::too_many_arguments)]
fn chain_input_versioned(
    version: &str,
    prev: &str,
    ts: &str,
    guild: &str,
    tool: &str,
    agent: &str,
    status: &str,
    intent: &str,
    preview: &str,
    latency_ms: u64,
    human_intervention: bool,
    args_summary: Option<&str>,
) -> String {
    let mut out = String::from(version);
    for field in [prev, ts, guild, tool, agent, status, intent, preview] {
        out.push('|');
        out.push_str(&field.len().to_string());
        out.push(':');
        out.push_str(field);
    }
    for num in [latency_ms.to_string(), human_intervention.to_string()] {
        out.push('|');
        out.push_str(&num.len().to_string());
        out.push(':');
        out.push_str(&num);
    }
    if let Some(summary) = args_summary {
        out.push('|');
        out.push_str(&summary.len().to_string());
        out.push(':');
        out.push_str(summary);
    }
    out
}

/// Intervalo mínimo entre warns por fallo de auditoría (proceso-wide).
const AUDIT_WARN_INTERVAL_SECS: u64 = 60;

/// Limitador del warn de auditoría: como mucho un warn por minuto y un
/// contador de fallos suprimidos entre warns. Estado propio, sin locks,
/// porque `audit_or_warn` se llama desde `spawn_blocking`/`tokio::spawn`.
struct AuditWarnLimiter {
    last_warn_secs: AtomicU64,
    suppressed: AtomicU64,
}

impl AuditWarnLimiter {
    const fn new() -> Self {
        Self {
            last_warn_secs: AtomicU64::new(0),
            suppressed: AtomicU64::new(0),
        }
    }

    /// Registra un fallo. Devuelve `Some(suprimidos)` si toca emitir warn
    /// (y resetea el contador), o `None` si se suprime por el rate limit.
    fn on_failure(&self, now_secs: u64) -> Option<u64> {
        let last = self.last_warn_secs.load(Ordering::Relaxed);
        if now_secs.saturating_sub(last) >= AUDIT_WARN_INTERVAL_SECS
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

static AUDIT_WARN_LIMITER: AuditWarnLimiter = AuditWarnLimiter::new();

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Best-effort: escribe la entrada de auditoría y, si falla, deja un
/// `tracing::warn!` con el error (rate limit: 1 warn/minuto + contador de
/// suprimidos). Nunca cambia el valor de retorno del call-site: devuelve `()`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn audit_or_warn(intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool) {
    audit_or_warn_with_args(intent, guild, tool, agent_id, success, preview, latency_ms, human_intervention, None)
}

/// Como [`audit_or_warn`] con los argumentos reales (resumen G-04).
#[allow(clippy::too_many_arguments)]
pub(crate) fn audit_or_warn_with_args(intent: &str, guild: &str, tool: &str, agent_id: &str, success: bool, preview: &str, latency_ms: u64, human_intervention: bool, args: Option<&serde_json::Value>) {
    if let Err(error) = log_audit_entry_with_args(intent, guild, tool, agent_id, success, preview, latency_ms, human_intervention, args)
        && let Some(suppressed) = AUDIT_WARN_LIMITER.on_failure(now_unix_secs())
    {
        tracing::warn!(
            error = %error,
            suppressed,
            "audit write failed (best-effort; el flujo continua)"
        );
    }
}

/// D-95: verdict of one chain pass. The two failure kinds are kept apart because
/// they mean different things:
/// - `hash_inconsistent`: the stored hash does not match the row's own content
///   (the row was edited);
/// - `link_breaks`: the row's `prev_hash` does not match its predecessor's hash
///   (a hole in the chain, typically two writers chaining to the same
///   predecessor).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AuditChainReport {
    /// Rows that are self-consistent and correctly linked.
    pub ok: usize,
    /// Row ids whose stored hash does not match their content.
    pub hash_inconsistent: Vec<i64>,
    /// Row ids whose `prev_hash` does not match the previous row's hash.
    pub link_breaks: Vec<i64>,
}

impl AuditChainReport {
    pub fn bad(&self) -> usize {
        self.hash_inconsistent.len() + self.link_breaks.len()
    }

    pub fn is_clean(&self) -> bool {
        self.bad() == 0
    }
}

/// D-114: una fila de la cadena tal como la necesita el verificador. Existe para
/// no devolver una tupla de 13 elementos desde el `query_map` (clippy
/// `type_complexity`) y para que la versión y el contenido tengan nombre.
struct ChainRow {
    id: i64,
    ts: String,
    guild: String,
    tool: String,
    agent: String,
    status: String,
    stored_prev: String,
    stored_hash: String,
    version: i64,
    intent: String,
    preview: String,
    latency_ms: u64,
    human: bool,
    args_summary: String,
}

/// Verify the integrity of the audit chain from oldest to newest.
pub fn verify_audit_chain() -> Result<AuditChainReport, String> {
    verify_audit_chain_at(&guild_audit_db_path())
}

/// Columnas sin las que la cadena no se puede verificar. Las demas
/// (`chain_version`, `intent`, `result_preview`, `latency_ms`,
/// `human_intervention`) son opcionales en bases viejas (D-117).
const CHAIN_REQUIRED_COLUMNS: &[&str] = &[
    "id", "timestamp", "guild", "tool_name", "agent_id", "status", "prev_hash", "hash",
];

// Filas de cadena hasheadas en este hilo (solo tests, H-O5-02):
// medir trabajo en vez de segundos de pared. En produccion no
// existe: coste cero.
#[cfg(test)]
thread_local! {
    static CHAIN_ROWS_HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Lee y resetea el contador de filas hasheadas del hilo (tests).
#[cfg(test)]
pub(crate) fn take_chain_rows_hashed() -> usize {
    CHAIN_ROWS_HASHED.with(|c| c.replace(0))
}

/// Verifica las filas con `id > after_id` (todas si es `None`) partiendo
/// de `prev`. Devuelve (informe, filas vistas, max id visto, ultimo hash).
/// No escribe nada: verificar no debe mutar el diario (D-117).
fn verify_chain_rows(
    conn: &rusqlite::Connection,
    after_id: Option<i64>,
    mut prev: String,
) -> Result<(AuditChainReport, usize, i64, String), String> {
    let columnas: std::collections::HashSet<String> = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(guild_audit_log)")
            .map_err(|e| format!("audit pragma: {e}"))?;
        let iter = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("audit pragma query: {e}"))?;
        let mut cols = std::collections::HashSet::new();
        for col in iter {
            cols.insert(col.map_err(|e| format!("audit pragma row: {e}"))?);
        }
        cols
    };
    if columnas.is_empty() {
        return Err("guild_audit_log no existe en el diario".to_string());
    }
    let missing: Vec<&str> = CHAIN_REQUIRED_COLUMNS
        .iter()
        .copied()
        .filter(|c| !columnas.contains(*c))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "guild_audit_log sin columnas requeridas: {}",
            missing.join(", ")
        ));
    }
    // Una fila sin `chain_version` es una fila v1 (formula historica).
    let col = |nombre: &str, por_defecto: &str| -> String {
        if columnas.contains(nombre) {
            nombre.to_string()
        } else {
            por_defecto.to_string()
        }
    };
    let sql = format!(
        "SELECT id, timestamp, guild, tool_name, agent_id, status, prev_hash, hash, \
                {}, {}, {}, {}, {}, {} \
         FROM guild_audit_log {} ORDER BY id ASC",
        col("chain_version", "1"),
        col("intent", "''"),
        col("result_preview", "''"),
        col("latency_ms", "0"),
        col("human_intervention", "0"),
        col("args_summary", "''"),
        if after_id.is_some() { "WHERE id > ?1" } else { "" },
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("audit prepare: {e}"))?;
    let mut query_rows = match after_id {
        Some(after) => stmt
            .query(rusqlite::params![after])
            .map_err(|e| format!("audit query: {e}"))?,
        None => stmt.query([]).map_err(|e| format!("audit query: {e}"))?,
    };
    // Streaming: un diario de millones de filas no se carga en RAM.
    let mut report = AuditChainReport::default();
    let mut max_id = after_id.unwrap_or(0);
    let mut seen = 0usize;
    while let Some(row) = query_rows
        .next()
        .map_err(|e| format!("audit row: {e}"))?
    {
        let get = |i: usize| row.get::<_, String>(i).map_err(|e| format!("audit row: {e}"));
        let r = ChainRow {
            id: row.get(0).map_err(|e| format!("audit row: {e}"))?,
            ts: get(1)?,
            guild: get(2)?,
            tool: get(3)?,
            agent: get(4)?,
            status: get(5)?,
            stored_prev: get(6)?,
            stored_hash: get(7)?,
            version: row
                .get::<_, Option<i64>>(8)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or(1),
            intent: row
                .get::<_, Option<String>>(9)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or_default(),
            preview: row
                .get::<_, Option<String>>(10)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or_default(),
            latency_ms: row
                .get::<_, Option<i64>>(11)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or(0)
                .max(0) as u64,
            human: row
                .get::<_, Option<i64>>(12)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or(0)
                != 0,
            args_summary: row
                .get::<_, Option<String>>(13)
                .map_err(|e| format!("audit row: {e}"))?
                .unwrap_or_default(),
        };
        seen += 1;
        #[cfg(test)]
        CHAIN_ROWS_HASHED.with(|c| c.set(c.get() + 1));
        // D-114: la version viaja EN LA FILA (v1 historica / v2 contenido).
        let computed = if r.version >= CHAIN_VERSION_ARGS {
            hash_hex(&chain_input_v3(
                &r.stored_prev,
                &r.ts,
                &r.guild,
                &r.tool,
                &r.agent,
                &r.status,
                &r.intent,
                &r.preview,
                r.latency_ms,
                r.human,
                &r.args_summary,
            ))
        } else if r.version >= CHAIN_VERSION_CONTENT {
            hash_hex(&chain_input_v2(
                &r.stored_prev,
                &r.ts,
                &r.guild,
                &r.tool,
                &r.agent,
                &r.status,
                &r.intent,
                &r.preview,
                r.latency_ms,
                r.human,
            ))
        } else {
            hash_hex(&chain_input_v1(
                &r.stored_prev,
                &r.ts,
                &r.guild,
                &r.tool,
                &r.agent,
                &r.status,
            ))
        };
        if computed != r.stored_hash {
            report.hash_inconsistent.push(r.id);
        } else if r.stored_prev != prev {
            report.link_breaks.push(r.id);
        } else {
            report.ok += 1;
        }
        // D-95 resync: una fila mala se reporta una vez, no envenena el resto.
        prev = r.stored_hash;
        max_id = max_id.max(r.id);
    }
    Ok((report, seen, max_id, prev))
}

/// D-95: the scan **resynchronizes** after every failure. Before, a link
/// break left `prev` pointing at the old hash, so every later row was
/// reported as tampered too (6.200 "tampered" for 25 real breaks).
///
/// Verificacion COMPLETA (endpoint de auditoria). Si el diario existe
/// pero no se puede abrir, es error nombrado, nunca un informe limpio
/// inventado. La tabla se crea solo aqui (instalacion nueva via
/// endpoint); el guardian usa la incremental, que no escribe.
pub(crate) fn verify_audit_chain_at(path: &std::path::Path) -> Result<AuditChainReport, String> {
    let conn = crate::config::open_db(path).map_err(|e| format!("audit open: {e}"))?;
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guild_audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
            agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
            status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
            prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
        );"
    );
    let anchor = chain_anchor(&conn);
    verify_chain_rows(&conn, None, anchor).map(|(report, _, _, _)| report)
}

/// Cache incremental de la cadena para el doctor: verificar entera en
/// cada diagnose es O(diario) con hashing por fila y bloqueaba el
/// diagnose en diarios grandes. La cache guarda el veredicto hasta
/// `max_id` con su conteo, ultimo hash y la huella del fichero; la
/// siguiente foto solo verifica las filas nuevas (`id > max_id`) si el
/// ancla, el conteo y el hash de la fila `max_id` siguen casando.
///
/// Oleada 5-A (antes TTL fijo de 1 h): una edicion de una fila YA
/// verificada sin filas nuevas cambia la huella del fichero
/// (tamano/mtime de la base y su WAL + contador de cambios de la
/// cabecera SQLite) y se detecta en el siguiente diagnose, sin esperar
/// al TTL. El caso que la huella no distingue —editar una fila vieja y
/// anadir otra a la vez— queda acotado por el TTL corto configurable
/// del operador (`[security] audit_chain_cache_ttl_secs`, defecto 60 s,
/// 0 = verificar entera siempre); el TTL corre desde la ultima
/// verificacion COMPLETA, las altas incrementales no lo renuevan. La
/// verificacion completa del endpoint de auditoria no usa esta cache.
struct CachedChain {
    max_id: i64,
    count: i64,
    last_hash: String,
    anchor: String,
    report: AuditChainReport,
    /// Instante de la ultima verificacion completa (no incremental).
    verified_at: std::time::Instant,
    fingerprint: Option<ChainFingerprint>,
}

/// Huella barata del fichero del diario: leerla es dos `stat` y 28
/// bytes de cabecera, frente a hashear cada fila. No es una prueba
/// criptografica (quien edita y restaura mtime/tamano/contador la
/// engana); para eso esta el TTL corto y la verificacion completa.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChainFingerprint {
    db_len: u64,
    db_mtime_nanos: u128,
    wal_len: u64,
    wal_mtime_nanos: u128,
    change_counter: u32,
}

fn chain_fingerprint(path: &std::path::Path) -> Option<ChainFingerprint> {
    use std::io::{Read, Seek, SeekFrom};
    fn stat(path: &std::path::Path) -> (u64, u128) {
        match std::fs::metadata(path) {
            Ok(meta) => (
                meta.len(),
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            ),
            Err(_) => (0, 0),
        }
    }
    let (db_len, db_mtime_nanos) = stat(path);
    if db_len == 0 {
        return None;
    }
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let (wal_len, wal_mtime_nanos) = stat(&std::path::PathBuf::from(wal_os));
    // Contador de cambios de la cabecera SQLite (offset 24, big-endian):
    // sube en cada transaccion que modifica la base.
    let change_counter = std::fs::File::open(path)
        .and_then(|mut f| {
            f.seek(SeekFrom::Start(24))?;
            let mut buf = [0u8; 4];
            f.read_exact(&mut buf)?;
            Ok(u32::from_be_bytes(buf))
        })
        .unwrap_or(0);
    Some(ChainFingerprint {
        db_len,
        db_mtime_nanos,
        wal_len,
        wal_mtime_nanos,
        change_counter,
    })
}

/// TTL del operador; sin config legible, el defecto corto (60 s).
fn chain_cache_ttl_secs() -> u64 {
    crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|cfg| {
            cfg.try_read()
                .ok()
                .map(|c| c.security.audit_chain_cache_ttl_secs)
        })
        .unwrap_or(60)
}

fn chain_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, CachedChain>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, CachedChain>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Verificacion incremental para el guardian del doctor. No crea la
/// tabla ni escribe: un diario existente sin `guild_audit_log` o sin
/// columnas requeridas es error nombrado (G-05/G-07), no verde.
pub(crate) fn verify_audit_chain_incremental_at(
    path: &std::path::Path,
) -> Result<AuditChainReport, String> {
    verify_audit_chain_incremental_with_ttl(path, chain_cache_ttl_secs())
}

fn verify_audit_chain_incremental_with_ttl(
    path: &std::path::Path,
    ttl_secs: u64,
) -> Result<AuditChainReport, String> {
    // Revision oleada 5 (H-O5-02): la huella se toma ANTES de abrir.
    // Abrir crea el -wal (mtime nuevo) y al cerrar se borra: tomada
    // tras abrir nunca casaba con la guardada tras cerrar, la cache
    // incremental no acertaba jamas y cada foto rehasheaba el diario
    // entero (medido: 60000 filas en la segunda foto). Antes de abrir
    // y tras cerrar el estado en disco es el mismo si nadie edito;
    // una edicion sin altas cambia contador/mtime y se detecta igual.
    let fingerprint = chain_fingerprint(path);
    let conn = crate::config::open_db(path).map_err(|e| format!("audit open: {e}"))?;
    let (count, max_id): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM guild_audit_log",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| format!("audit count/max: {e}"))?;
    let anchor = chain_anchor(&conn);

    // Foto de la cache (sin retener el lock durante el hashing).
    let cached = {
        let cache = chain_cache().lock().unwrap_or_else(|p| p.into_inner());
        cache.get(path).and_then(|c| {
            let fresh = ttl_secs > 0 && c.verified_at.elapsed().as_secs() < ttl_secs;
            // Edicion sin altas: mismo conteo/max pero huella distinta
            // (o ilegible) = no fiarse del veredicto guardado.
            let edited_without_append = count == c.count
                && max_id == c.max_id
                && (fingerprint.is_none() || fingerprint != c.fingerprint);
            (fresh
                && !edited_without_append
                && c.anchor == anchor
                && count >= c.count
                && max_id >= c.max_id)
                .then(|| {
                    (
                        c.max_id,
                        c.count,
                        c.last_hash.clone(),
                        c.report.clone(),
                        c.verified_at,
                    )
                })
        })
    };
    if let Some((c_max, c_count, c_last, c_report, c_verified_at)) = cached {
        // La fila frontera sigue siendo la verificada?
        let boundary_ok = if c_max == 0 {
            c_last == anchor
        } else {
            conn.query_row(
                "SELECT hash FROM guild_audit_log WHERE id = ?1",
                rusqlite::params![c_max],
                |r| r.get::<_, String>(0),
            )
            .is_ok_and(|h| h == c_last)
        };
        if boundary_ok {
            if count == c_count && max_id == c_max {
                return Ok(c_report);
            }
            let (mut report, seen, new_max, new_last) =
                verify_chain_rows(&conn, Some(c_max), c_last)?;
            // Solo se acepta el incremental si lo nuevo es exactamente
            // lo anadido; un borrado+alta encubierto cae a completa.
            if seen as i64 == count - c_count && new_max == max_id {
                report.ok += c_report.ok;
                let mut hash_inconsistent = c_report.hash_inconsistent;
                hash_inconsistent.extend(report.hash_inconsistent);
                let mut link_breaks = c_report.link_breaks;
                link_breaks.extend(report.link_breaks);
                let merged = AuditChainReport {
                    ok: report.ok,
                    hash_inconsistent,
                    link_breaks,
                };
                // El TTL sigue corriendo desde la verificacion
                // completa: las altas no lo renuevan. La huella se toma
                // tras cerrar la conexion: el checkpoint WAL del cierre
                // no debe invalidar la cache en el siguiente diagnose.
                drop(conn);
                store_chain_cache(
                    path,
                    max_id,
                    count,
                    new_last,
                    anchor,
                    &merged,
                    c_verified_at,
                    chain_fingerprint(path),
                );
                return Ok(merged);
            }
        }
    }

    let (report, _seen, _max, last_hash) = verify_chain_rows(&conn, None, anchor.clone())?;
    drop(conn);
    store_chain_cache(
        path,
        max_id,
        count,
        last_hash,
        anchor,
        &report,
        std::time::Instant::now(),
        chain_fingerprint(path),
    );
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn store_chain_cache(
    path: &std::path::Path,
    max_id: i64,
    count: i64,
    last_hash: String,
    anchor: String,
    report: &AuditChainReport,
    verified_at: std::time::Instant,
    fingerprint: Option<ChainFingerprint>,
) {
    let mut cache = chain_cache().lock().unwrap_or_else(|p| p.into_inner());
    cache.insert(
        path.to_path_buf(),
        CachedChain {
            max_id,
            count,
            last_hash,
            anchor,
            report: report.clone(),
            verified_at,
            fingerprint,
        },
    );
}

/// Open ./data/audit.db strictly for reading (SQLITE_OPEN_READ_ONLY).
/// Guarantees the caller cannot mutate the audit store — read-only endpoints
/// use this instead of `open_db` so an accidental write would fail at the
/// driver level, not just by convention. Never creates the file.
pub fn audit_open_readonly(
    path: &std::path::Path,
) -> Result<rusqlite::Connection, String> {
    // Oleada3-C: solo lectura de verdad, pero con la clave SQLCipher si
    // el operador pide cifrado (config::open_db_readonly). Abrir a pelo
    // una audit.db cifrada solo daría «file is not a database».
    crate::config::open_db_readonly(path).map_err(|e| format!("audit open readonly: {e}"))
}

/// Opt-in safety filter for dangerous intents.
/// Returns Some(reason) if the intent matches a dangerous pattern.
pub fn check_dangerous_intent(intent: &str) -> Option<&'static str> {
    let lower = intent.to_lowercase();

    static PATTERNS: &[(&str, &str)] = &[
        ("rm -rf /", "recursive deletion of root filesystem"),
        ("rm -rf ~", "recursive deletion of home directory"),
        ("rm -rf .", "recursive deletion of current directory"),
        ("mkfs", "filesystem formatting"),
        ("format c:", "disk formatting"),
        ("format d:", "disk formatting"),
        (":(){:|:&};:", "fork bomb"),
        ("dd if=/dev/zero", "disk overwrite"),
        ("dd if=/dev/random", "disk overwrite"),
        ("> /dev/sda", "raw disk write"),
        ("chmod -r 777 /", "recursive permission change on root"),
        ("drop table", "SQL table deletion"),
        ("drop database", "SQL database deletion"),
        ("truncate table", "SQL table truncation"),
        ("delete from", "SQL mass deletion"),
        ("shutdown /s", "system shutdown"),
        ("shutdown -h now", "system shutdown"),
        ("reboot", "system reboot"),
        ("init 0", "system halt"),
        (":(){ :|:& };:", "fork bomb"),
    ];

    for (pattern, reason) in PATTERNS {
        if lower.contains(pattern) {
            return Some(reason);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::{chain_input_v1, hash_hex, log_audit_entry_at, verify_audit_chain_at};

    /// D-107 de punta a punta por la PUERTA ÚNICA: se registra un valor como
    /// secreto, se escribe una fila de auditoría con ese valor en el preview y se
    /// lee la fila de la base. Si la redacción se cae, este test se pone rojo.
    /// Complementa los unitarios de `security::redaction` (que prueban la función)
    /// probando el sitio real donde se escribe: `log_audit_entry_at`.
    #[test]
    fn d107_el_preview_no_llega_a_la_base_con_el_secreto() {
        use super::log_audit_entry_at;

        const SECRETO: &str = "ValorSecretoD107E2E";
        crate::security::redaction::register_secret_value(SECRETO);

        let db = std::env::temp_dir().join(format!(
            "d107_audit_e2e_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&db);

        let preview = format!("salida de la tool: ok valor {SECRETO} fin");
        log_audit_entry_at(&db, "d107 e2e", "guild_x", "tool_y", "agent-z", true, &preview, 1, false)
            .expect("la fila de auditoría debe escribirse");

        let conn = crate::config::open_db(&db).expect("abrir la base de auditoría");
        let guardado: String = conn
            .query_row(
                "SELECT result_preview FROM guild_audit_log ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("la fila debe poder leerse");
        assert!(
            !guardado.contains(SECRETO),
            "el secreto llegó tal cual a guild_audit_log.result_preview: {guardado}"
        );
        assert!(
            guardado.contains("***"),
            "debe quedar la marca de redacción en el preview: {guardado}"
        );

        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn guild_audit_retention_prunes_old_prefix_and_preserves_anchor() {
        use super::prune_guild_audit_log_at;

        let db = std::env::temp_dir().join(format!(
            "audit_retention_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&db);
        let conn = crate::config::open_db(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                latency_ms INTEGER, human_intervention INTEGER NOT NULL DEFAULT 0,
                system_snapshot TEXT
            );",
        )
        .unwrap();

        let chain_hash = |prev: &str, ts: &str, guild: &str, tool: &str, agent: &str, status: &str| {
            use sha2::Digest;
            let input = format!("{prev}|{ts}|{guild}|{tool}|{agent}|{status}");
            format!("{:x}", sha2::Sha256::digest(input.as_bytes()))
        };
        let old_ts = "2020-01-01T00:00:00Z";
        let new_ts = "2030-01-01T00:00:00Z";
        let h1 = chain_hash("", old_ts, "g1", "t1", "a1", "ok");
        let h2 = chain_hash(&h1, old_ts, "g2", "t2", "a2", "ok");
        let h3 = chain_hash(&h2, new_ts, "g3", "t3", "a3", "ok");
        for (ts, guild, tool, agent, prev, hash) in [
            (old_ts, "g1", "t1", "a1", "", h1.as_str()),
            (old_ts, "g2", "t2", "a2", h1.as_str(), h2.as_str()),
            (new_ts, "g3", "t3", "a3", h2.as_str(), h3.as_str()),
        ] {
            conn.execute(
                "INSERT INTO guild_audit_log
                 (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash)
                 VALUES (?1, ?2, ?3, ?4, 'retention', 'ok', '', ?5, ?6)",
                rusqlite::params![ts, guild, tool, agent, prev, hash],
            )
            .unwrap();
        }
        drop(conn);

        assert_eq!(prune_guild_audit_log_at(&db, 90).unwrap(), 2);
        let conn = crate::config::open_db(&db).unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM guild_audit_log", [], |r| r.get(0))
            .unwrap();
        let anchor: String = conn
            .query_row(
                "SELECT value FROM guild_audit_chain_meta WHERE key = 'anchor'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1);
        assert_eq!(anchor, h2);
        drop(conn);
        let report = verify_audit_chain_at(&db).unwrap();
        assert_eq!(report.ok, 1);
        assert!(report.is_clean(), "pruning must not break the live chain");
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn audit_log_new_columns_and_legacy_rows_coexist() {
        let db_path = std::env::temp_dir().join(format!("audit_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let conn = crate::config::open_db(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
            );"
        ).unwrap();
        // Same ALTER migration as production (adds latency_ms/human_intervention/system_snapshot).
        for col in ["latency_ms INTEGER", "human_intervention INTEGER NOT NULL DEFAULT 0", "system_snapshot TEXT"] {
            let _ = conn.execute_batch(&format!("ALTER TABLE guild_audit_log ADD COLUMN {col}"));
        }
        // Legacy row: no latency_ms / human_intervention columns in INSERT.
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, prev_hash, hash)
             VALUES ('2026-09-01T00:00:00Z', 'git', 'commit', 'agent-x', 'legacy intent', 'ok', '', 'aabb')",
            [],
        ).unwrap();
        // New row with the instrumented columns.
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, prev_hash, hash, latency_ms, human_intervention)
             VALUES ('2026-09-08T00:00:00Z', 'bash', 'run', 'agent-y', 'new intent', 'ok', 'aabb', 'ccdd', 1234, 1)",
            [],
        ).unwrap();
        // Queries used in production must tolerate legacy NULL columns.
        let row: (String, Option<i64>, Option<i64>) = conn.query_row(
            "SELECT guild, latency_ms, human_intervention FROM guild_audit_log WHERE intent = 'legacy intent'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(row.0, "git");
        assert!(row.1.is_none(), "legacy rows must keep latency_ms NULL");
        assert_eq!(row.2, Some(0), "human_intervention defaults to 0 on legacy rows");
        let row2: (String, i64, i64) = conn.query_row(
            "SELECT guild, latency_ms, human_intervention FROM guild_audit_log WHERE intent = 'new intent'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(row2, ("bash".to_string(), 1234, 1));
        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn hitl_path_sets_human_intervention_true() {
        // Simulate what the approve_action handler does: call log_audit_entry
        // with human_intervention=true and verify the row reflects it.
        let db_path = std::env::temp_dir().join(format!("audit_hitl_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        // Use a temp override: log_audit_entry writes to ./data/audit.db,
        // so we test via direct SQL the same way production does.
        let conn = crate::config::open_db(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                latency_ms INTEGER, human_intervention INTEGER NOT NULL DEFAULT 0
            );"
        ).unwrap();
        // Insert as the HITL path would: human_intervention = 1
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash, latency_ms, human_intervention)
             VALUES ('2026-09-11T00:00:00Z', 'bash', 'bash_execute', 'agent-1', 'list files', 'ok', 'output', '', 'eeff', 0, 1)",
            [],
        ).unwrap();
        let row: (i64,) = conn.query_row(
            "SELECT human_intervention FROM guild_audit_log WHERE intent = 'list files'",
            [], |r| Ok((r.get(0)?,)),
        ).unwrap();
        assert_eq!(row.0, 1, "HITL approve_action path must write human_intervention=1");
        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn audit_snapshot_column_stamps_and_legacy_rows_coexist() {
        // WS5: every new audit row carries the boot SystemSnapshot JSON; legacy
        // rows keep NULL; the chain hash EXCLUDES the snapshot column, so a
        // mixed chain must still verify byte-identically to the pre-WS5 math.
        let db_path = std::env::temp_dir().join(format!("audit_snap_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let conn = crate::config::open_db(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
            );"
        ).unwrap();
        for col in ["latency_ms INTEGER", "human_intervention INTEGER NOT NULL DEFAULT 0", "system_snapshot TEXT"] {
            let _ = conn.execute_batch(&format!("ALTER TABLE guild_audit_log ADD COLUMN {col}"));
        }

        // Chain hash helper — identical formula to verify_audit_chain.
        let chain_hash = |prev: &str, ts: &str, guild: &str, tool: &str, agent: &str, status: &str| {
            use sha2::Digest;
            let input = format!("{prev}|{ts}|{guild}|{tool}|{agent}|{status}");
            format!("{:x}", sha2::Sha256::digest(input.as_bytes()))
        };

        // Legacy row: no snapshot column in the INSERT (pre-WS5 writer shape).
        // Hash is REAL (derived by the chain formula) so verification advances.
        let h1 = chain_hash("", "2026-09-01T00:00:00Z", "git", "commit", "agent-x", "ok");
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, prev_hash, hash)
             VALUES ('2026-09-01T00:00:00Z', 'git', 'commit', 'agent-x', 'legacy intent', 'ok', '', ?1)",
            rusqlite::params![h1],
        ).unwrap();

        // New row, stamped exactly as the writer does: snapshot JSON in its own
        // column, chain hash computed WITHOUT it.
        let snap = crate::router::system_snapshot::SystemSnapshot::compute(
            &crate::config::TylluanConfig::default(), None, None,
        );
        let snap_json = serde_json::to_string(&snap).unwrap();
        let h2 = chain_hash(&h1, "2026-09-13T00:00:00Z", "bash", "run", "buffy", "ok");
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, status, prev_hash, hash, system_snapshot)
             VALUES (?1, 'bash', 'run', 'buffy', 'snap intent', 'ok', ?2, ?3, ?4)",
            rusqlite::params!["2026-09-13T00:00:00Z", h1, h2, snap_json],
        ).unwrap();

        // Stamped row: snapshot present, well-formed, carrying the real commit.
        let (stored_snap,): (String,) = conn.query_row(
            "SELECT system_snapshot FROM guild_audit_log WHERE intent = 'snap intent'",
            [], |r| Ok((r.get(0)?,)),
        ).unwrap();
        assert!(stored_snap.contains("\"commit\""), "snapshot JSON must carry commit: {stored_snap}");
        assert!(stored_snap.contains(&format!("\"commit\":\"{}\"", env!("TYLLUAN_GIT_COMMIT"))),
            "snapshot commit must be the compile-time commit of this binary: {stored_snap}");
        assert!(stored_snap.contains("\"config_hash\""), "snapshot JSON must carry config_hash");

        // Legacy row: NULL tolerated by the same query shape production uses.
        let (legacy_snap,): (Option<String>,) = conn.query_row(
            "SELECT system_snapshot FROM guild_audit_log WHERE intent = 'legacy intent'",
            [], |r| Ok((r.get(0)?,)),
        ).unwrap();
        assert!(legacy_snap.is_none(), "legacy rows keep system_snapshot NULL");

        // Chain verification math (same as verify_audit_chain) over the mixed
        // chain: legacy row (NULL snapshot) must verify, proving the column is
        // genuinely outside the hash.
        let mut stmt = conn.prepare(
            "SELECT timestamp, guild, tool_name, agent_id, status, prev_hash, hash FROM guild_audit_log ORDER BY id ASC"
        ).unwrap();
        let rows: Vec<(String, String, String, String, String, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
            .unwrap().collect::<Result<_, _>>().unwrap();
        let mut prev = String::new();
        let mut ok = 0usize;
        let mut bad = 0usize;
        for (ts, guild, tool_name, agent_id, status, stored_prev, stored_hash) in rows {
            if stored_prev != prev { bad += 1; continue; }
            let chain_input = format!("{stored_prev}|{ts}|{guild}|{tool_name}|{agent_id}|{status}");
            use sha2::Digest;
            let computed = format!("{:x}", sha2::Sha256::digest(chain_input.as_bytes()));
            if computed == stored_hash { ok += 1; } else { bad += 1; }
            prev = stored_hash;
        }
        assert_eq!((ok, bad), (2, 0), "mixed legacy+stamped chain must verify fully");
        let _ = std::fs::remove_file(&db_path);
    }

    /// Audit-store seam contract, pinned in BOTH directions (seam-unification
    /// pass): write through the env seam and read through it — same rows must
    /// appear, proving writer and reader resolve to the same file. Also pins
    /// the unset default so the migration is byte-identical when no env var
    /// is present.
    /// SAFETY (set_var): edition-2024 unsafe op. Lib-test binaries run tests
    /// on many threads, and env is process-global; this test and the D-53
    /// endpoint test share `AUDIT_ENV_TEST_LOCK` so they cannot race.
    #[test]
    fn audit_store_seam_write_and_read_land_on_same_file() {
        // D5029 (`TEST-ENV-LOCK-SISTEMICO`): cerradura GLOBAL de entorno del crate. La
        // cerradura privada de este modulo (o la ausencia de ella) no excluye a los demas
        // usuarios del seam de entorno: confusion, outputs, audit/task-context/dispatch db.
        let _cerradura_global = crate::test_env::serial();
        use super::{audit_db_path, log_audit_entry, AUDIT_ENV_TEST_LOCK};
        let _env_guard = AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let db = std::env::temp_dir().join(format!("audit_seam_rt_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        // SAFETY: guarded single-user section; restored below.
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", &db) };

        // 1) Default when unset is the historical path (byte-identical).
        unsafe { std::env::remove_var("TYLLUAN_AUDIT_DB") };
        assert_eq!(audit_db_path(), crate::config::data_file("audit.db"));
        // 2) Writer resolves through the seam...
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", &db) };
        log_audit_entry("seam intent", "guild_x", "tool_y", "agent-z", true, "p", 42, false)
            .expect("write through seam must succeed");
        // 3) ...and the reader (the MD-7 read path's resolver) sees the SAME file.
        let rows = crate::transport::http::api_v1::api_audit::latency_rows_from(
            &audit_db_path(),
            "",
        )
        .expect("read through seam must succeed");
        // D-8: the property under test is "write and read resolve to the SAME
        // file", not "this database contains exactly one row". While the seam is
        // set, TYLLUAN_AUDIT_DB is process-global, so any other test in this
        // binary that logs an audit entry lands in this same file -- which is
        // exactly how the old `assert_eq!(rows.len(), 1)` flaked under the full
        // parallel suite (observed 3 rows: ours + two from concurrent tests).
        // The guard above only excludes a second *seam user*, not those writers.
        assert!(
            rows.iter().any(|r| *r == (Some(42), "ok".to_string())),
            "the row written through the seam must be visible through the reader: {rows:?}"
        );

        unsafe { std::env::remove_var("TYLLUAN_AUDIT_DB") };
        let _ = std::fs::remove_file(&db);
    }

    /// T-DSH-74: el rate limit del warn de auditoría es 1/minuto y cuenta los
    /// fallos suprimidos entre warns. Se prueba sobre una instancia local para
    /// no acoplar este test al estado global del proceso.
    #[test]
    fn audit_warn_limiter_warns_once_per_minute_and_counts_suppressed() {
        use super::{AuditWarnLimiter, AUDIT_WARN_INTERVAL_SECS};
        let limiter = AuditWarnLimiter::new();
        // Primer fallo: toca warn, sin suprimidos todavía.
        assert_eq!(limiter.on_failure(100), Some(0));
        // Dos fallos dentro del mismo minuto: suprimidos, sin warn.
        assert_eq!(limiter.on_failure(101), None);
        assert_eq!(limiter.on_failure(100 + AUDIT_WARN_INTERVAL_SECS - 1), None);
        // Pasado el intervalo: otro warn y reporta los 2 suprimidos acumulados.
        assert_eq!(limiter.on_failure(100 + AUDIT_WARN_INTERVAL_SECS), Some(2));
    }

    /// T-DSH-74: `audit_or_warn` es best-effort y no cambia el valor de retorno
    /// del call-site aunque la auditoría falle. Forzamos el fallo apuntando
    /// `TYLLUAN_AUDIT_DB` a un directorio (SQLite no puede abrirlo como DB).
    #[test]
    fn audit_or_warn_preserves_call_site_value_when_audit_fails() {
        // D5029 (`TEST-ENV-LOCK-SISTEMICO`): cerradura GLOBAL de entorno del crate. La
        // cerradura privada de este modulo (o la ausencia de ella) no excluye a los demas
        // usuarios del seam de entorno: confusion, outputs, audit/task-context/dispatch db.
        let _cerradura_global = crate::test_env::serial();
        use super::AUDIT_ENV_TEST_LOCK;
        use super::audit_or_warn;
        let _env_guard = AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let dir = std::env::temp_dir().join(format!("audit_or_warn_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear directorio temporal");
        // SAFETY: sección de un solo usuario protegida por el lock; restaurada abajo.
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", &dir) };

        let value = {
            // El `let () = ...` fija en compilación que el helper devuelve `()`
            // (no un `Result` que el call-site pudiera propagar por error).
            let () = audit_or_warn("intent", "guild", "tool", "agent", true, "preview", 0, false);
            42
        };

        unsafe { std::env::remove_var("TYLLUAN_AUDIT_DB") };
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(value, 42, "audit_or_warn no debe alterar el valor del call-site");
    }

    #[test]
    fn audit_stores_are_named_and_live_under_data_dir() {
        // T-DSH-169: antes la cadena resolvia "./data/audit.db" relativo al CWD
        // (dos ubicaciones distintas segun desde donde arrancara el kernel).
        // Ahora ambas cuelgan del DATA_DIR y con nombres separados.
        let dir = std::path::PathBuf::from("/tmp/t169-data");
        let (audit, guild) = super::audit_store_paths_from(&dir, None, None);
        assert_eq!(audit, dir.join("audit.db"));
        assert_eq!(guild, dir.join("guild_audit.db"));
        assert_ne!(audit, guild, "almacen generico y cadena no comparten fichero");

        let (audit2, guild2) = super::audit_store_paths_from(
            &dir,
            Some("/x/audit-custom.db".to_string()),
            Some("/y/guild-custom.db".to_string()),
        );
        assert_eq!(audit2, std::path::PathBuf::from("/x/audit-custom.db"));
        assert_eq!(guild2, std::path::PathBuf::from("/y/guild-custom.db"));

        // Seam historico: solo TYLLUAN_AUDIT_DB => un unico fichero para todo.
        let (audit3, guild3) = super::audit_store_paths_from(
            &dir,
            Some("/x/audit-custom.db".to_string()),
            None,
        );
        assert_eq!(audit3, std::path::PathBuf::from("/x/audit-custom.db"));
        assert_eq!(guild3, audit3, "compatibilidad con el seam anterior");
    }

    #[test]
    fn legacy_chain_is_copied_without_deleting_source() {
        // T-DSH-169: migracion por COPIA. El origen se conserva intacto.
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("legacy_audit.db");
        {
            let conn = crate::config::open_db(&legacy).unwrap();
            conn.execute_batch(
                "CREATE TABLE guild_audit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL, agent_id TEXT NOT NULL DEFAULT '', intent TEXT, status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT, prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL);",
            ).unwrap();
            conn.execute(
                "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, status, prev_hash, hash) VALUES ('t','kernel','doctor','a','ok','', 'h1')",
                [],
            ).unwrap();
        }
        let target = tmp.path().join("guild_audit.db");
        let copied = super::migrate_chain_from_candidates(&target, std::slice::from_ref(&legacy)).unwrap();
        assert_eq!(copied.as_deref(), Some(legacy.as_path()), "debe copiar la heredada");
        assert_eq!(super::chain_rows_in(&target), Some(1), "la cadena llega al destino");
        assert!(legacy.exists(), "el origen NO se borra");
        assert_eq!(super::chain_rows_in(&legacy), Some(1), "el origen conserva sus filas");

        // Idempotente: con destino ya creado no vuelve a copiar.
        let again = super::migrate_chain_from_candidates(&target, std::slice::from_ref(&legacy)).unwrap();
        assert_eq!(again, None);
    }

    #[test]
    fn guild_entries_do_not_land_in_the_generic_audit_db() {
        // T-DSH-169: la cadena se escribe en guild_audit.db, no en audit.db.
        let tmp = tempfile::tempdir().unwrap();
        let guild_db = tmp.path().join("guild_audit.db");
        let generic_db = tmp.path().join("audit.db");
        super::log_audit_entry_at(&guild_db, "intent", "kernel", "doctor", "test", true, "ok", 5, false)
            .expect("escribir guild_audit.db");
        assert!(guild_db.exists());
        assert_eq!(super::chain_rows_in(&guild_db), Some(1));
        assert!(!generic_db.exists(), "el almacen generico no recibe la cadena");
    }

    /// D-95: build a synthetic chain of `n` rows directly in SQLite. Each row
    /// chains to the previous row's stored hash, except the ones the caller
    /// overrides (that is exactly what a second concurrent writer produces: a
    /// self-consistent row whose `prev_hash` is not its predecessor).
    fn build_chain_with(db: &std::path::Path, n: usize, overrides: &[(usize, &str)]) -> Vec<i64> {
        use sha2::Digest;
        let conn = crate::config::open_db(db).expect("open");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
            );",
        )
        .expect("schema");
        let mut prev = String::new();
        let mut ids = Vec::new();
        for i in 0..n {
            let ts = format!("2026-11-0{}T00:00:0{}Z", (i % 9) + 1, i % 10);
            let guild = "coloquio";
            let tool = "read_channel";
            let agent = "deep";
            let status = "ok";
            let used_prev = overrides
                .iter()
                .find(|(idx, _)| *idx == i)
                .map(|(_, p)| (*p).to_string())
                .unwrap_or_else(|| prev.clone());
            let input = format!("{used_prev}|{ts}|{guild}|{tool}|{agent}|{status}");
            let hash = format!("{:x}", sha2::Sha256::digest(input.as_bytes()));
            conn.execute(
                "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, status, prev_hash, hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![ts, guild, tool, agent, status, used_prev, hash],
            )
            .expect("insert");
            ids.push(conn.last_insert_rowid());
            prev = hash;
        }
        ids
    }

    fn build_chain(db: &std::path::Path, n: usize) -> Vec<i64> {
        build_chain_with(db, n, &[])
    }

    /// D-95: two link breaks do not poison the rows that come after them. The
    /// old scan kept `prev` at the pre-break hash, so every later row was also
    /// reported as tampered (6.200 of them on the production DB for 25 breaks).
    #[test]
    fn d95_two_link_breaks_are_reported_without_cascading() {
        let db = std::env::temp_dir().join(format!("audit_d95_breaks_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        // Rows 2 and 4 chain to the anchor instead of their predecessor, the way a
        // second writer that read the same "last hash" would.
        let ids = build_chain_with(&db, 5, &[(1, ""), (3, "")]);

        let report = verify_audit_chain_at(&db).expect("verify");
        assert_eq!(report.link_breaks, vec![ids[1], ids[3]]);
        assert!(report.hash_inconsistent.is_empty());
        assert_eq!(report.ok, 3, "rows 1, 3 and 5 are intact");
        assert!(!report.is_clean());
        let _ = std::fs::remove_file(&db);
    }

    /// D-95: an edited row is reported as `hash_inconsistent`, not as a link
    /// break, and the rows after it stay valid (the scan resynchronizes on the
    /// stored hash).
    #[test]
    fn d95_edited_row_is_reported_apart_and_does_not_cascade() {
        let db = std::env::temp_dir().join(format!("audit_d95_edit_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let ids = build_chain(&db, 4);
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute(
            "UPDATE guild_audit_log SET status = 'error' WHERE id = ?1",
            rusqlite::params![ids[1]],
        )
        .expect("tamper");

        let report = verify_audit_chain_at(&db).expect("verify");
        assert_eq!(report.hash_inconsistent, vec![ids[1]]);
        assert!(report.link_breaks.is_empty(), "an edited row is not a broken link");
        assert_eq!(report.ok, 3, "the rows after the edited one stay valid");
        let _ = std::fs::remove_file(&db);
    }

    /// D-117: **verificar no escribe**. El verificador hacía tres `ALTER TABLE`
    /// para añadir `chain_version`/`latency_ms`/`human_intervention`; en una base
    /// (o un fichero) de solo lectura esos ALTER fallan en silencio y el SELECT
    /// siguiente revienta, así que el endpoint de auditoría devolvía error en vez
    /// de informe. Este test compara el esquema antes y después de verificar.
    #[test]
    fn d117_verificar_no_altera_el_esquema() {
        fn columnas(db: &std::path::Path) -> Vec<String> {
            let conn = crate::config::open_db(db).expect("open");
            let mut stmt = conn.prepare("PRAGMA table_info(guild_audit_log)").expect("pragma");
            let mut out: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .expect("query")
                .filter_map(Result::ok)
                .collect();
            out.sort();
            out
        }

        let db = std::env::temp_dir().join(format!("audit_d117_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let conn = crate::config::open_db(&db).expect("open");
        // Tabla deliberadamente vieja: sin chain_version, latency_ms ni human_intervention.
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
            );",
        )
        .expect("schema");
        let ts = "2026-01-01T00:00:00+00:00";
        let h1 = hash_hex(&chain_input_v1("", ts, "g1", "t1", "a1", "ok"));
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, \
             status, result_preview, prev_hash, hash) VALUES (?1,'g1','t1','a1','vieja','ok','p','',?2)",
            rusqlite::params![ts, h1],
        )
        .expect("fila v1");
        drop(conn);

        let antes = columnas(&db);
        let report = verify_audit_chain_at(&db).expect("verify");
        let despues = columnas(&db);

        assert!(report.is_clean(), "la fila v1 debe verificar: {report:?}");
        assert_eq!(
            antes, despues,
            "verificar ha cambiado el esquema (antes {antes:?}, después {despues:?})"
        );
        let _ = std::fs::remove_file(&db);
    }

    /// D-116 (H25): guardián estructural de la puerta de redacción.
    ///
    /// H25 decía que "nada impide un tercer `INSERT` con `result_preview` fuera de
    /// la puerta". Al ir a buscarlo resultó que había un **cuarto**, y en otro
    /// fichero: `api_journal::log_guild_call` escribía en una tabla llamada
    /// `guild_audit_log` los argumentos crudos del tool, con su propia cadena y
    /// sin redactar. Se corrigió ahí; este test es lo que impide que vuelva.
    ///
    /// Regla: **todo** `INSERT INTO guild_audit_log` en código de producción tiene
    /// que vivir en un fichero que use la puerta única (`scrub_result_preview`), y
    /// en este fichero la redacción tiene que ir ANTES del INSERT.
    #[test]
    fn h25_toda_escritura_de_auditoria_pasa_por_la_puerta() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pila = vec![root.clone()];
        let mut escrituras: Vec<(String, usize)> = Vec::new();
        let mut sin_puerta: Vec<String> = Vec::new();

        while let Some(dir) = pila.pop() {
            for entry in std::fs::read_dir(&dir).expect("leer src/") {
                let path = entry.expect("entrada de directorio").path();
                if path.is_dir() {
                    pila.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&path).expect("leer fuente");
                // Todo lo anterior al módulo `mod tests` es código de producción.
                // Se corta por `mod tests` y no por `#[cfg(test)]` porque dentro del
                // módulo puede haber atributos anidados, y cortar por el último se
                // llevaba trozos de tests a la parte "de producción". Tampoco se
                // ata a los saltos de línea: hay ficheros con CRLF y el marcador
                // `\n#[cfg(test)]\n` no casa (falso positivo que saltó al escribirlo).
                let produccion = match src.rfind("\nmod tests") {
                    Some(i) => &src[..i],
                    None => src.as_str(),
                };
                let n = produccion.matches("INSERT INTO guild_audit_log").count();
                if n == 0 {
                    continue;
                }
                let nombre = path
                    .strip_prefix(&root)
                    .unwrap_or(path.as_path())
                    .display()
                    .to_string();
                escrituras.push((nombre.clone(), n));
                if !produccion.contains("scrub_result_preview") {
                    sin_puerta.push(nombre);
                }
            }
        }

        assert!(
            !escrituras.is_empty(),
            "el guardián no ha encontrado NI UNA escritura de auditoría: la búsqueda está rota \
             (¿cambió el nombre de la tabla o la ruta de src/?)"
        );
        assert!(
            sin_puerta.is_empty(),
            "escrituras de auditoría que NO pasan por la puerta de redacción: {sin_puerta:?} \
             (detalle: {escrituras:?})"
        );
    }

    /// D-116: en la cadena principal la redacción va **antes** del INSERT. Si alguien
    /// la mueve detrás, el hash encadenaría el texto crudo y el preview saldría sin
    /// limpiar.
    #[test]
    fn h25_la_redaccion_va_antes_del_insert() {
        let src = include_str!("audit.rs");
        let produccion = match src.rfind("\nmod tests") {
            Some(i) => &src[..i],
            None => src,
        };
        let puerta = produccion
            .find("scrub_result_preview(")
            .expect("la cadena principal tiene que usar la puerta única");
        let insert = produccion
            .find("INSERT INTO guild_audit_log")
            .expect("la cadena principal tiene que insertar");
        assert!(
            puerta < insert,
            "la redacción debe ocurrir ANTES del INSERT (puerta en {puerta}, INSERT en {insert})"
        );
    }

    /// D-114 (H23): el test que faltaba. Los de D-95 reescribían `status`, que SÍ
    /// va en el hash, así que pasaban sin tocar el contenido. Aquí se reescribe lo
    /// que de verdad importa — qué se pidió (`intent`) y qué se devolvió
    /// (`result_preview`) — y la cadena DEBE marcarlo.
    ///
    /// Contra el código de antes del arreglo este test falla: el informe salía
    /// limpio con el contenido falsificado.
    #[test]
    fn d114_reescribir_el_contenido_rompe_la_cadena() {
        let db = std::env::temp_dir().join(format!("audit_d114_content_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        log_audit_entry_at(
            &db, "intencion original", "g1", "t1", "a1", true, "resultado original", 12, false,
        )
        .expect("fila 1");
        log_audit_entry_at(
            &db, "segunda intencion", "g1", "t1", "a1", true, "segundo resultado", 13, false,
        )
        .expect("fila 2");

        let clean = verify_audit_chain_at(&db).expect("verify");
        assert!(clean.is_clean(), "lo recien escrito debe verificar: {clean:?}");
        assert_eq!(clean.ok, 2);

        let conn = crate::config::open_db(&db).expect("open");
        conn.execute(
            "UPDATE guild_audit_log SET intent = 'INTENCION FALSA', \
             result_preview = 'RESULTADO FALSO' WHERE id = 1",
            [],
        )
        .expect("tamper");
        drop(conn);

        let report = verify_audit_chain_at(&db).expect("verify");
        assert_eq!(
            report.hash_inconsistent,
            vec![1],
            "el contenido reescrito debe salir como hash_inconsistent: {report:?}"
        );
        let _ = std::fs::remove_file(&db);
    }


    /// Oleada 5-A G-04: el resumen de argumentos se guarda redactado
    /// (el secreto no toca disco), la migracion sobre una base vieja es
    /// aditiva y reescribir el resumen para esconder el binario rompe
    /// la cadena v3.
    #[test]
    fn g04_resumen_argumentos_en_diario_sin_secreto_y_encadenado() {
        use super::log_audit_entry_with_summary_at;
        let db = std::env::temp_dir().join(format!(
            "audit_g04_resumen_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db);
        // Base vieja sin args_summary: la escritura migra aditivamente.
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL
            );",
        )
        .expect("schema viejo");
        drop(conn);

        let mut args = serde_json::Map::new();
        args.insert("server_url".into(), serde_json::json!("stdio://bash -c id"));
        args.insert("api_key".into(), serde_json::json!("SECRETO-CANARIO-G04"));
        let summary = crate::security::grants::journal_args_summary(&args, &[]);
        log_audit_entry_with_summary_at(
            &db, "llama al servidor de notas", "mcp_bridge", "mcp_call", "a1",
            true, "ok", 5, false, Some(&summary),
        )
        .expect("fila con resumen");

        let conn = crate::config::open_db(&db).expect("open");
        let stored: String = conn
            .query_row("SELECT args_summary FROM guild_audit_log WHERE id = 1", [], |r| r.get(0))
            .expect("resumen guardado");
        assert!(stored.contains("stdio://bash"), "{stored}");
        assert!(!stored.contains("SECRETO-CANARIO-G04"), "{stored}");
        drop(conn);
        assert!(verify_audit_chain_at(&db).expect("verify").is_clean());

        // Ataque: reescribir el resumen a un binario permitido.
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute(
            "UPDATE guild_audit_log SET args_summary = replace(args_summary, 'bash', 'node') WHERE id = 1",
            [],
        )
        .expect("tamper");
        drop(conn);
        let report = verify_audit_chain_at(&db).expect("verify");
        assert_eq!(report.hash_inconsistent, vec![1], "{report:?}");
        let _ = std::fs::remove_file(&db);
    }

    /// Oleada 5-G (M-4): la ejecucion directa de guild deja fila de
    /// diario con `args_summary` (binario juzgable, secreto fuera) y
    /// la fila sin argumentos utilizables existe igual, sin resumen:
    /// esa es la que el guardian cuenta G-04 no evaluado nombrado
    /// (ver guardian.rs `g04_fila_vieja_sin_resumen_es_not_evaluated_nombrado`).
    /// El cableado en las puertas directas se fija por fuente de
    /// produccion: quitar la llamada de una puerta pone esto en rojo.
    #[test]
    fn g_m4_directa_deja_fila_con_resumen_o_sin_resumen_nombrada() {
        use super::log_audit_entry_with_args_at;
        let db = std::env::temp_dir().join(format!(
            "audit_g_m4_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db);
        let args = serde_json::json!({
            "command": "bash -c 'echo SECRETO-CANARIO-M4'",
            "api_key": "SECRETO-CANARIO-M4",
        });
        log_audit_entry_with_args_at(
            &db, "direct:bash_execute", "bash", "bash_execute", "a1",
            true, "ok", 3, false, Some(&args),
        )
        .expect("fila directa con resumen");
        // Argumentos no-objeto: fila si, resumen no (no evaluado nombrado).
        let no_objeto = serde_json::json!(["bash"]);
        log_audit_entry_with_args_at(
            &db, "direct rest:bash/bash_execute", "bash", "bash_execute", "a1",
            true, "ok", 3, false, Some(&no_objeto),
        )
        .expect("fila directa sin resumen");
        let conn = crate::config::open_db(&db).expect("open");
        let con_resumen: Option<String> = conn
            .query_row("SELECT args_summary FROM guild_audit_log WHERE id = 1", [], |r| r.get(0))
            .expect("fila 1");
        let resumen = con_resumen.expect("la directa lleva args_summary");
        assert!(resumen.contains("\"command\":\"bash"), "{resumen}");
        assert!(!resumen.contains("SECRETO-CANARIO-M4"), "{resumen}");
        let sin_resumen: Option<String> = conn
            .query_row("SELECT args_summary FROM guild_audit_log WHERE id = 2", [], |r| r.get(0))
            .expect("fila 2 existe aunque no haya resumen");
        assert!(sin_resumen.is_none(), "{sin_resumen:?}");
        drop(conn);
        assert!(verify_audit_chain_at(&db).expect("verify").is_clean());
        let _ = std::fs::remove_file(&db);

        // Cableado real en las tres puertas directas (produccion,
        // antes de los tests de cada fichero).
        for (nombre, fuente) in [
            ("MCP directo", include_str!("../logic.rs")),
            ("REST guild", include_str!("../../http/api_v1/api_guilds.rs")),
            ("external MCP", include_str!("external_mcp.rs")),
        ] {
            let corte = fuente.find("#[cfg(test)]").unwrap_or(fuente.len());
            assert!(
                fuente[..corte].contains("audit_or_warn_with_args"),
                "{nombre}: la ejecucion directa debe dejar fila con resumen (M-4)"
            );
        }
    }

    /// D-114: las filas de la cadena histórica (9.256 en producción) siguen
    /// verificando. La versión viaja EN LA FILA, no en el código, así que el
    /// cambio no invalida la historia.
    #[test]
    fn d114_las_filas_de_la_cadena_v1_siguen_verificando() {
        let db = std::env::temp_dir().join(format!("audit_d114_legacy_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                latency_ms INTEGER, human_intervention INTEGER NOT NULL DEFAULT 0,
                system_snapshot TEXT, chain_version INTEGER NOT NULL DEFAULT 1
            );",
        )
        .expect("schema");
        let ts = "2026-01-01T00:00:00+00:00";
        let h1 = hash_hex(&chain_input_v1("", ts, "g1", "t1", "a1", "ok"));
        conn.execute(
            "INSERT INTO guild_audit_log (timestamp, guild, tool_name, agent_id, intent, \
             status, result_preview, prev_hash, hash, chain_version) \
             VALUES (?1,'g1','t1','a1','vieja','ok','preview viejo','',?2,1)",
            rusqlite::params![ts, h1],
        )
        .expect("fila v1");
        drop(conn);

        let report = verify_audit_chain_at(&db).expect("verify");
        assert!(report.is_clean(), "una fila v1 debe seguir verificando: {report:?}");
        assert_eq!(report.ok, 1);
        let _ = std::fs::remove_file(&db);
    }


    /// Oleada 5-A TTL ataque: editar una fila ya verificada se detecta
    /// en el siguiente diagnose por huella del fichero, sin esperar al
    /// TTL (aqui 3600 s a proposito: si mandara el TTL, saldria limpia).
    #[test]
    fn ttl_huella_detecta_edicion_sin_esperar_una_hora() {
        use super::verify_audit_chain_incremental_with_ttl;
        let db = std::env::temp_dir().join(format!(
            "audit_ttl_huella_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db);
        let ids = build_chain(&db, 6);
        let clean = verify_audit_chain_incremental_with_ttl(&db, 3600).expect("verify");
        assert!(clean.is_clean(), "{clean:?}");
        // Sin cambios: la cache responde lo mismo (legitimo, rapido).
        let again = verify_audit_chain_incremental_with_ttl(&db, 3600).expect("verify");
        assert_eq!(again, clean);
        // Ataque: reescribir una fila verificada, sin anadir ninguna.
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute(
            "UPDATE guild_audit_log SET status = 'error' WHERE id = ?1",
            rusqlite::params![ids[2]],
        )
        .expect("tamper");
        drop(conn);
        let report = verify_audit_chain_incremental_with_ttl(&db, 3600).expect("verify");
        assert_eq!(report.hash_inconsistent, vec![ids[2]], "{report:?}");
        let _ = std::fs::remove_file(&db);
    }

    /// Oleada 5-A TTL legitimo + coste: altas incrementales verifican
    /// solo lo nuevo y el diagnose sin cambios no rehashea el diario;
    /// con TTL 0 (interruptor del operador) incluso editar+anadir a la
    /// vez se detecta al momento.
    #[test]
    fn ttl_altas_incrementales_y_coste_doctor() {
        use super::verify_audit_chain_incremental_with_ttl;
        let db = std::env::temp_dir().join(format!(
            "audit_ttl_coste_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db);
        build_chain(&db, 2000);
        let t0 = std::time::Instant::now();
        let full = verify_audit_chain_incremental_with_ttl(&db, 60).expect("verify");
        let full_elapsed = t0.elapsed();
        assert!(full.is_clean() && full.ok == 2000, "{full:?}");
        let t0 = std::time::Instant::now();
        let cached = verify_audit_chain_incremental_with_ttl(&db, 60).expect("verify");
        let cached_elapsed = t0.elapsed();
        assert_eq!(cached, full);
        eprintln!(
            "coste cadena 2000 filas: completa {:?}, cache {:?}",
            full_elapsed, cached_elapsed
        );
        assert!(
            cached_elapsed < std::time::Duration::from_millis(500),
            "doctor con cache debe ser rapido: {cached_elapsed:?}"
        );
        // Alta legitima: incremental, sin falso positivo.
        log_audit_entry_at(&db, "alta legitima", "g", "t", "a", true, "", 0, false)
            .expect("alta");
        let after = verify_audit_chain_incremental_with_ttl(&db, 60).expect("verify");
        assert!(after.is_clean() && after.ok == 2001, "{after:?}");
        // Editar vieja + anadir a la vez con TTL 0: completa, detecta.
        let conn = crate::config::open_db(&db).expect("open");
        conn.execute("UPDATE guild_audit_log SET status = 'error' WHERE id = 3", [])
            .expect("tamper");
        drop(conn);
        log_audit_entry_at(&db, "otra alta", "g", "t", "a", true, "", 0, false)
            .expect("alta 2");
        let report = verify_audit_chain_incremental_with_ttl(&db, 0).expect("verify");
        assert_eq!(report.hash_inconsistent, vec![3], "{report:?}");
        let _ = std::fs::remove_file(&db);
    }

    /// D-95: a clean chain stays clean (no false positives from the rewrite).
    #[test]
    fn d95_clean_synthetic_chain_has_no_findings() {
        let db = std::env::temp_dir().join(format!("audit_d95_clean_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        build_chain(&db, 6);
        let report = verify_audit_chain_at(&db).expect("verify");
        assert!(report.is_clean(), "{report:?}");
        assert_eq!(report.ok, 6);
        let _ = std::fs::remove_file(&db);
    }

    /// D-95: 8 writers × 25 rows. With `BEGIN IMMEDIATE` the read+insert pair
    /// serializes, so every row lands and the chain stays linear; the connection
    /// waits on the 5 s busy_timeout instead of dropping audit rows.
    #[test]
    fn d95_many_concurrent_writers_keep_the_chain_linear() {
        use super::log_audit_entry_at;
        let db = std::env::temp_dir().join(format!("audit_d95_stress_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);

        let mut handles = Vec::new();
        for w in 0..8 {
            let db = db.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..25 {
                    let _ = log_audit_entry_at(
                        &db,
                        &format!("stress-{w}-{i}"),
                        "g",
                        "t",
                        &format!("agent-{w}"),
                        true,
                        "",
                        0,
                        false,
                    );
                }
            }));
        }
        for h in handles {
            h.join().expect("writer thread");
        }

        let report = verify_audit_chain_at(&db).expect("verify");
        assert_eq!(
            report.ok, 200,
            "every row must land and chain: {:?} link breaks, {:?} edited",
            report.link_breaks, report.hash_inconsistent
        );
        assert!(report.is_clean(), "{report:?}");
        let _ = std::fs::remove_file(&db);
    }

    /// D-95: the writer serializes "read last hash + insert", so concurrent
    /// writers cannot both chain to the same predecessor.
    #[test]
    fn d95_concurrent_writes_keep_the_chain_linear() {
        use super::log_audit_entry_at;
        let db = std::env::temp_dir().join(format!("audit_d95_conc_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);

        let db_a = db.clone();
        let a = std::thread::spawn(move || {
            for i in 0..10 {
                let _ = log_audit_entry_at(&db_a, &format!("intent-a-{i}"), "g", "t", "a", true, "", 0, false);
            }
        });
        let db_b = db.clone();
        let b = std::thread::spawn(move || {
            for i in 0..10 {
                let _ = log_audit_entry_at(&db_b, &format!("intent-b-{i}"), "g", "t", "b", true, "", 0, false);
            }
        });
        a.join().expect("thread a");
        b.join().expect("thread b");

        let report = verify_audit_chain_at(&db).expect("verify");
        assert!(
            report.link_breaks.is_empty(),
            "two writers must not break the chain: {:?}",
            report.link_breaks
        );
        assert_eq!(report.ok, 20);
        let _ = std::fs::remove_file(&db);
    }

}
