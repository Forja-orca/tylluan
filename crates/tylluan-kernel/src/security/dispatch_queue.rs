//! # PendingDispatch — HITL dispatch queue with cryptographic binding and CAS
//!
//! BWC-1 of `docs/architecture/coloquio_dispatcher_spec.md` (fb069dd).
//! Assigned to Buffy by arbitration (T567, Coloquio).
//!
//! **DESIGN CREDIT (ADR-013 provenance):** the architecture and a first
//! implementation were written by Deep (claim T564, uncommitted WIP — read
//! and adversarially reviewed line-by-line by Buffy before Deep withdrew it
//! after the arbitration). This file preserves Deep's design decisions:
//! the SHA-256 is computed at `enqueue` and never accepted from the caller
//! (the queue trusts nobody), CAS is `UPDATE ... WHERE state='Pending'`
//! (first writer wins), argv is persisted as JSON with no shell involved,
//! and his test suite — including the concurrent double-approval test that
//! is this contract's acceptance criterion and the durability-across-reopen
//! test — is kept. On top of it, this file applies the three findings from
//! that review:
//!
//! 1. `ApprovalOutcome::NotFound` distinguishes "never existed" from
//!    "already resolved" so the HTTP layer (BWC-2) can answer 404 vs 409
//!    honestly.
//! 2. The single-writer invariant is documented on the struct itself.
//! 3. Corrupt rows fail LOUDLY (`FromSqlConversionFailure`) instead of
//!    silently degrading to an empty command / `Expired` state — a security
//!    queue must never launder garbage into plausible behavior.
//!
//! No HTTP endpoints here (BWC-2); no broadcast subscriber (BWC-3); no
//! process spawning here either — the executor is `dispatch_executor.rs`
//! (BWC-4), which claims through [`DispatchQueue::claim_approved`]. This
//! file owns the type, the persistence, and every state transition,
//! including the executor's `Approved → Executed` CAS claim.
//!
//! BWC-4 additions: `DispatchState::Executed`, the executor's claim CAS,
//! `list_approved` (the executor's work queue) and `enqueue_once`
//! (exactly-once enqueue per Coloquio message, broadcast-replay-proof).
//! Audit finding #10 adds `DispatchState::ExecutionFailed` and the
//! executor-only `mark_execution_failed` CAS (`Executed → ExecutionFailed`)
//! so a failed spawn no longer masquerades as a successful one (the
//! T684/T685 incident documented in WORK_PROTOCOL §7).

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

/// Resolve the dispatch queue path — THE single owner of path resolution
/// for `./data/pending_dispatches.db`. Same seam pattern proven in
/// `confusion_db_path` / `audit_db_path` (the seam-unification pass):
/// `TYLLUAN_DISPATCH_DB` is checked in exactly one place; unset →
/// byte-identical default; set → writer and reader land on the same file.
/// Wired into the kernel's boot in BWC-3.
pub fn dispatch_db_path() -> std::path::PathBuf {
    std::env::var("TYLLUAN_DISPATCH_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| crate::config::data_file("pending_dispatches.db"))
}

/// Lifecycle of a queued dispatch. Transitions: `Pending →
/// Approved/Rejected/Expired` (human decision, BWC-2), `Approved →
/// Executed` (executor claim, BWC-4) and `Executed → ExecutionFailed`
/// (executor marks a spawn failure, audit finding #10 — a failed spawn
/// must be distinguishable from a successful one in the persisted state).
/// Nothing else transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DispatchState {
    Pending,
    Approved,
    Rejected,
    Expired,
    Executed,
    /// The claim won but the fixed argv could not be spawned (or argv was
    /// empty). Persisted so "failed to even start" is queryable without
    /// grepping kernel.log; retry stays a human decision.
    ExecutionFailed,
}

impl DispatchState {
    pub fn as_str(&self) -> &'static str {
        match self {
            DispatchState::Pending => "Pending",
            DispatchState::Approved => "Approved",
            DispatchState::Rejected => "Rejected",
            DispatchState::Expired => "Expired",
            DispatchState::Executed => "Executed",
            DispatchState::ExecutionFailed => "ExecutionFailed",
        }
    }

    fn from_str(s: &str) -> Option<DispatchState> {
        match s {
            "Pending" => Some(DispatchState::Pending),
            "Approved" => Some(DispatchState::Approved),
            "Rejected" => Some(DispatchState::Rejected),
            "Expired" => Some(DispatchState::Expired),
            "Executed" => Some(DispatchState::Executed),
            "ExecutionFailed" => Some(DispatchState::ExecutionFailed),
            _ => None,
        }
    }
}

/// A queued agent wake-up, awaiting human approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDispatch {
    pub id: String,
    pub agent_id: String,
    pub author_id: String,
    pub channel: String,
    pub turn: i64,
    /// Exactly what the human reviewer will see.
    pub content_snapshot: String,
    /// SHA-256 of `content_snapshot` — what the approval binds to.
    pub content_hash: String,
    /// Fixed argv from WakeConfig — never built from the message.
    pub command: Vec<String>,
    pub state: DispatchState,
    pub queued_at: i64,
}

/// Error returned when the expected hash does not match the stored one.
#[derive(Debug, thiserror::Error)]
#[error("hash mismatch: approval was bound to a different content snapshot")]
pub struct HashMismatch;

/// Outcome of an approval/rejection/spawn-failure-mark attempt: either this
/// writer won the CAS, the dispatch was already resolved (by a concurrent
/// approval or another transition), or the id never existed. Exactly one
/// writer ever sees `Transitioned`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Transitioned,
    AlreadyResolved(DispatchState),
    /// The id does not exist at all — distinct from `AlreadyResolved` so the
    /// HTTP layer (BWC-2) can answer 404 instead of 409.
    NotFound,
}

/// Outcome of the executor's claim on an `Approved` dispatch (BWC-4):
/// either this caller got the row (exactly-once, CAS), the dispatch is in
/// some other state, or the id never existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed(PendingDispatch),
    AlreadyResolved(DispatchState),
    NotFound,
}

/// The dispatch queue: SQLite-backed, CAS on every transition.
///
/// INVARIANT (single writer): every state transition flows through
/// [`approve`](Self::approve), [`reject`](Self::reject), [`expire`](Self::expire),
/// [`claim_approved`](Self::claim_approved) or
/// [`mark_execution_failed`](Self::mark_execution_failed) — all serialized by
/// the one `Mutex<Connection>`, and each uses `UPDATE ... WHERE state=...` as
/// its CAS. Nothing else in this module writes `state`; keep it that way as
/// BWC-2/3 grow read-only consumers around this queue.
pub struct DispatchQueue {
    conn: Mutex<Connection>,
}

impl DispatchQueue {
    /// Open (or create) the queue DB and ensure the schema.
    pub fn open(db_path: &str) -> Result<Self> {
        if let Some(parent) = Path::new(db_path).parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            // T-DSH-77: la causa raíz (no poder crear el directorio) deja de
            // descartarse; el `open` de abajo fallará igualmente con contexto.
            tracing::warn!(
                error = %error,
                path = db_path,
                "dispatch queue: could not create parent dir for the queue DB"
            );
        }
        let conn = crate::config::open_db(Path::new(db_path))
            .with_context(|| format!("Failed to open dispatch queue DB: {db_path}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_dispatches (
                id              TEXT PRIMARY KEY,
                agent_id        TEXT NOT NULL,
                author_id       TEXT NOT NULL,
                channel         TEXT NOT NULL,
                turn            INTEGER NOT NULL,
                content_snapshot TEXT NOT NULL,
                content_hash    TEXT NOT NULL,
                command_json    TEXT NOT NULL,
                state           TEXT NOT NULL DEFAULT 'Pending',
                queued_at       INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_pending_state ON pending_dispatches(state);
            CREATE INDEX IF NOT EXISTS idx_pending_agent ON pending_dispatches(agent_id);
            -- Exactly-once enqueue per Coloquio message (BWC-4): a broadcast
            -- replay can never double-queue the same (message, agent) pair.
            CREATE UNIQUE INDEX IF NOT EXISTS idx_pending_unique_msg
                ON pending_dispatches(channel, turn, agent_id);",
        )?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// In-memory queue for tests.
    pub fn in_memory() -> Result<Self> {
        Self::open(":memory:")
    }

    /// C-06 (pentest DOS): cuota de la cola de dispatch — snapshot y
    /// argv acotados, pendientes acotados. El snapshot se trunca (el
    /// hash se calcula sobre lo truncado, que es lo que el revisor ve).
    fn bounded_snapshot(content_snapshot: &str) -> String {
        crate::security::limits::truncate_bytes(content_snapshot, 64 * 1024).to_string()
    }

    fn check_dispatch_quota(conn: &rusqlite::Connection, command: &[String]) -> Result<()> {
        if command.len() > 64 || command.iter().map(|a| a.len()).sum::<usize>() > 16 * 1024 {
            anyhow::bail!("dispatch command too large");
        }
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pending_dispatches WHERE state IN ('Pending','Approved')",
            [], |r| r.get(0),
        )?;
        if pending >= 10_000 {
            anyhow::bail!("dispatch queue full (10000 pending/approved)");
        }
        Ok(())
    }

    /// SHA-256 hex of a snapshot — the binding between reviewer and approval.
    pub fn hash_of(content: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Enqueue a dispatch. `content_hash` is computed here from the snapshot —
    /// the queue never trusts a caller-supplied hash.
    pub fn enqueue(
        &self,
        agent_id: &str,
        author_id: &str,
        channel: &str,
        turn: i64,
        content_snapshot: &str,
        command: Vec<String>,
    ) -> Result<PendingDispatch> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let content_snapshot = &Self::bounded_snapshot(content_snapshot);
        let content_hash = Self::hash_of(content_snapshot);
        let command_json = serde_json::to_string(&command)?;
        let queued_at = chrono::Utc::now().timestamp();
        let dispatch = PendingDispatch {
            id,
            agent_id: agent_id.to_string(),
            author_id: author_id.to_string(),
            channel: channel.to_string(),
            turn,
            content_snapshot: content_snapshot.to_string(),
            content_hash,
            command: command.clone(),
            state: DispatchState::Pending,
            queued_at,
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Self::check_dispatch_quota(&conn, &command)?;
        conn.execute(
            "INSERT INTO pending_dispatches
             (id, agent_id, author_id, channel, turn, content_snapshot, content_hash, command_json, state, queued_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                dispatch.id,
                dispatch.agent_id,
                dispatch.author_id,
                dispatch.channel,
                dispatch.turn,
                dispatch.content_snapshot,
                dispatch.content_hash,
                command_json,
                dispatch.state.as_str(),
                dispatch.queued_at,
            ],
        )?;
        Ok(dispatch)
    }

    /// Enqueue with exactly-once semantics per Coloquio message: idempotent
    /// on `(channel, turn, agent_id)` via a UNIQUE index, so a broadcast
    /// replay can never double-queue a wake-up. Returns `Ok(true)` when THIS
    /// call inserted the row, `Ok(false)` when an identical dispatch was
    /// already queued (or — practically impossible with uuid ids — the
    /// primary key collided; both cases are a no-op).
    pub fn enqueue_once(
        &self,
        agent_id: &str,
        author_id: &str,
        channel: &str,
        turn: i64,
        content_snapshot: &str,
        command: Vec<String>,
    ) -> Result<bool> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let content_snapshot = &Self::bounded_snapshot(content_snapshot);
        let content_hash = Self::hash_of(content_snapshot);
        let command_json = serde_json::to_string(&command)?;
        let queued_at = chrono::Utc::now().timestamp();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Self::check_dispatch_quota(&conn, &command)?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO pending_dispatches
             (id, agent_id, author_id, channel, turn, content_snapshot, content_hash, command_json, state, queued_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                agent_id,
                author_id,
                channel,
                turn,
                content_snapshot,
                content_hash,
                command_json,
                DispatchState::Pending.as_str(),
                queued_at,
            ],
        )?;
        Ok(inserted == 1)
    }

    /// Same exactly-once semantics as [`enqueue_once`](Self::enqueue_once),
    /// but inserts directly into `Approved` instead of `Pending` — for
    /// `[wake].auto_approve = true` agents only (Jose, 2026-09-21: the
    /// human hash-bound click was the one piece of friction a real
    /// always-on connector shouldn't need; the executor's poll loop, the
    /// trusted_authors allowlist, the fixed/generic command, and the
    /// per-agent rate limit in `dispatch_executor.rs` are what replace it).
    /// The content hash is still computed and stored for audit — this
    /// skips WHO approves, never WHAT gets recorded.
    pub fn enqueue_once_auto_approved(
        &self,
        agent_id: &str,
        author_id: &str,
        channel: &str,
        turn: i64,
        content_snapshot: &str,
        command: Vec<String>,
    ) -> Result<bool> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let content_snapshot = &Self::bounded_snapshot(content_snapshot);
        let content_hash = Self::hash_of(content_snapshot);
        let command_json = serde_json::to_string(&command)?;
        let queued_at = chrono::Utc::now().timestamp();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Self::check_dispatch_quota(&conn, &command)?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO pending_dispatches
             (id, agent_id, author_id, channel, turn, content_snapshot, content_hash, command_json, state, queued_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                agent_id,
                author_id,
                channel,
                turn,
                content_snapshot,
                content_hash,
                command_json,
                DispatchState::Approved.as_str(),
                queued_at,
            ],
        )?;
        Ok(inserted == 1)
    }

    /// Fetch a dispatch by id (any state).
    pub fn get(&self, id: &str) -> Result<Option<PendingDispatch>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        read_one(&conn, id)
    }

    /// All dispatches in `Pending` state.
    ///
    /// NOTE (honest limitation, pinned by test): the `state='Pending'` filter
    /// is SQL-side, so a row with a CORRUPT state string is excluded from
    /// this listing exactly like any legitimate non-Pending row — it cannot
    /// be surfaced here without dropping the index-backed filter. Corruption
    /// still fails LOUDLY on direct access via [`get`](Self::get), and BWC-2
    /// may add a total-row sanity count if the fleet wants listing-time
    /// detection too.
    pub fn list_pending(&self) -> Result<Vec<PendingDispatch>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, author_id, channel, turn, content_snapshot, content_hash,
                    command_json, state, queued_at
             FROM pending_dispatches WHERE state = 'Pending' ORDER BY queued_at ASC",
        )?;
        let rows = stmt.query_map([], dispatch_from_row)?;
        // Collect through the Result: a corrupt row must surface as an error,
        // not be silently skipped (review finding 3).
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// All dispatches in `Approved` state — the executor's work queue.
    /// Same SQL-side filter caveat as [`list_pending`](Self::list_pending):
    /// a corrupt-state row is invisible here and fails loudly via
    /// [`get`](Self::get).
    pub fn list_approved(&self) -> Result<Vec<PendingDispatch>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, author_id, channel, turn, content_snapshot, content_hash,
                    command_json, state, queued_at
             FROM pending_dispatches WHERE state = 'Approved' ORDER BY queued_at ASC",
        )?;
        let rows = stmt.query_map([], dispatch_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// CAS approval: the first writer whose `expected_hash` matches wins;
    /// everyone else sees `AlreadyResolved`. A hash mismatch is a hard error
    /// and never transitions. A nonexistent id is `NotFound`.
    pub fn approve(&self, id: &str, expected_hash: &str) -> Result<ApprovalOutcome> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let current: Option<String> = conn
            .query_row(
                "SELECT state FROM pending_dispatches WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_state) = current else {
            // Review finding 1: "never existed" ≠ "already resolved".
            return Ok(ApprovalOutcome::NotFound);
        };
        let current = DispatchState::from_str(&current_state)
            .ok_or_else(|| anyhow!("corrupt state '{current_state}' for dispatch {id}"))?;
        if current != DispatchState::Pending {
            return Ok(ApprovalOutcome::AlreadyResolved(current));
        }
        let stored_hash: String = conn.query_row(
            "SELECT content_hash FROM pending_dispatches WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        if stored_hash != expected_hash {
            return Err(anyhow!(HashMismatch));
        }
        let affected = conn.execute(
            "UPDATE pending_dispatches SET state = 'Approved' WHERE id = ?1 AND state = 'Pending'",
            params![id],
        )?;
        if affected == 1 {
            Ok(ApprovalOutcome::Transitioned)
        } else {
            // Lost the race: someone else transitioned between our read and
            // our update. Report the current state.
            let now: String = conn.query_row(
                "SELECT state FROM pending_dispatches WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            Ok(ApprovalOutcome::AlreadyResolved(
                DispatchState::from_str(&now)
                    .ok_or_else(|| anyhow!("corrupt state '{now}' for dispatch {id}"))?,
            ))
        }
    }

    /// CAS rejection (human says no).
    pub fn reject(&self, id: &str) -> Result<ApprovalOutcome> {
        self.transition(id, DispatchState::Rejected)
    }

    /// CAS expiry — called by the kernel when a Pending dispatch outlives its
    /// human-decides window.
    pub fn expire(&self, id: &str) -> Result<ApprovalOutcome> {
        self.transition(id, DispatchState::Expired)
    }

    fn transition(&self, id: &str, target: DispatchState) -> Result<ApprovalOutcome> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let affected = conn.execute(
            "UPDATE pending_dispatches SET state = ?1 WHERE id = ?2 AND state = 'Pending'",
            params![target.as_str(), id],
        )?;
        if affected == 1 {
            return Ok(ApprovalOutcome::Transitioned);
        }
        let now: Option<String> = conn
            .query_row("SELECT state FROM pending_dispatches WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        Ok(match now {
            Some(s) => ApprovalOutcome::AlreadyResolved(
                DispatchState::from_str(&s)
                    .ok_or_else(|| anyhow!("corrupt state '{s}' for dispatch {id}"))?,
            ),
            None => ApprovalOutcome::NotFound,
        })
    }

    /// CAS claim for the executor (BWC-4): `Approved → Executed`, returning
    /// the dispatch row to the single winner. The transition lands BEFORE
    /// the process spawns: on spawn failure the executor then moves the row
    /// to `ExecutionFailed` via [`mark_execution_failed`](Self::mark_execution_failed)
    /// (audit finding #10) — retry is a human decision, not an automatic
    /// loop hammering the store every poll interval.
    pub fn claim_approved(&self, id: &str) -> Result<ClaimOutcome> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let current: Option<String> = conn
            .query_row(
                "SELECT state FROM pending_dispatches WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_state) = current else {
            return Ok(ClaimOutcome::NotFound);
        };
        let current = DispatchState::from_str(&current_state)
            .ok_or_else(|| anyhow!("corrupt state '{current_state}' for dispatch {id}"))?;
        if current != DispatchState::Approved {
            return Ok(ClaimOutcome::AlreadyResolved(current));
        }
        let affected = conn.execute(
            "UPDATE pending_dispatches SET state = 'Executed' WHERE id = ?1 AND state = 'Approved'",
            params![id],
        )?;
        if affected == 1 {
            return Ok(ClaimOutcome::Claimed(
                read_one(&conn, id)?.ok_or_else(|| anyhow!("dispatch {id} vanished mid-claim"))?,
            ));
        }
        let now: String = conn.query_row(
            "SELECT state FROM pending_dispatches WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(ClaimOutcome::AlreadyResolved(
            DispatchState::from_str(&now)
                .ok_or_else(|| anyhow!("corrupt state '{now}' for dispatch {id}"))?,
        ))
    }

    /// CAS spawn-failure mark (audit finding #10): `Executed →
    /// ExecutionFailed`, called by the executor ONLY when the fixed argv it
    /// just claimed failed to spawn. Without it a failed spawn and a
    /// successful one both persisted as `Executed` and only kernel.log
    /// told them apart (T684/T685 incident).
    ///
    /// The guard `AND state='Executed'` keeps it CAS-style like every other
    /// transition here, and `claim_approved`'s exactly-once semantics are
    /// untouched: this runs strictly AFTER a winning claim, never as part
    /// of it, so a second claim still sees `AlreadyResolved`. A crash
    /// between claim and mark degrades to `Executed` (the pre-fix
    /// behavior) — never to an automatic retry.
    pub fn mark_execution_failed(&self, id: &str) -> Result<ApprovalOutcome> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let affected = conn.execute(
            "UPDATE pending_dispatches SET state = 'ExecutionFailed' WHERE id = ?1 AND state = 'Executed'",
            params![id],
        )?;
        if affected == 1 {
            return Ok(ApprovalOutcome::Transitioned);
        }
        let now: Option<String> = conn
            .query_row("SELECT state FROM pending_dispatches WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        Ok(match now {
            Some(s) => ApprovalOutcome::AlreadyResolved(
                DispatchState::from_str(&s)
                    .ok_or_else(|| anyhow!("corrupt state '{s}' for dispatch {id}"))?,
            ),
            None => ApprovalOutcome::NotFound,
        })
    }
}

fn read_one(conn: &Connection, id: &str) -> Result<Option<PendingDispatch>> {
    let mut stmt = conn.prepare(
        "SELECT id, agent_id, author_id, channel, turn, content_snapshot, content_hash,
                command_json, state, queued_at
         FROM pending_dispatches WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id])?;
    Ok(rows.next()?.map(dispatch_from_row).transpose()?)
}

fn dispatch_from_row(row: &rusqlite::Row) -> rusqlite::Result<PendingDispatch> {
    let command_json: String = row.get(7)?;
    let state_str: String = row.get(8)?;
    // Corruption fails LOUDLY (review finding 3): a security queue must never
    // silently turn garbage into an empty command or an `Expired` state.
    let command: Vec<String> = serde_json::from_str(&command_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let state = DispatchState::from_str(&state_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            8,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("corrupt dispatch state '{state_str}'"),
            )),
        )
    })?;
    Ok(PendingDispatch {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        author_id: row.get(2)?,
        channel: row.get(3)?,
        turn: row.get(4)?,
        content_snapshot: row.get(5)?,
        content_hash: row.get(6)?,
        command,
        state,
        queued_at: row.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn queue() -> Arc<DispatchQueue> {
        Arc::new(DispatchQueue::in_memory().unwrap())
    }

    #[test]
    fn enqueue_binds_hash_to_snapshot() {
        let q = queue();
        let d = q
            .enqueue("deep", "claude-code", "general", 42, "wake up deep: review the PR", vec!["opencode".into(), "run".into()])
            .unwrap();
        assert_eq!(d.state, DispatchState::Pending);
        assert_eq!(d.content_hash, DispatchQueue::hash_of(&d.content_snapshot));
        assert_eq!(q.get(&d.id).unwrap().unwrap().agent_id, "deep");
    }

    #[test]
    fn approve_with_correct_hash_transitions() {
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 1, "snapshot", vec!["cmd".into()]).unwrap();
        match q.approve(&d.id, &d.content_hash).unwrap() {
            ApprovalOutcome::Transitioned => {}
            other => panic!("expected Transitioned, got {other:?}"),
        }
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Approved);
    }

    #[test]
    fn approve_with_wrong_hash_is_rejected_without_transition() {
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 2, "snapshot", vec!["cmd".into()]).unwrap();
        let err = q.approve(&d.id, "0000000000000000000000000000000000000000000000000000000000000000").unwrap_err();
        assert!(err.to_string().contains("hash mismatch"), "got: {err}");
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Pending);
    }

    #[test]
    fn concurrent_double_approval_runs_exactly_once() {
        // The BWC-1 acceptance test: two concurrent approvals of the same id
        // must yield exactly ONE Transitioned outcome — the CAS winner.
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 3, "snapshot", vec!["cmd".into()]).unwrap();
        let q1 = Arc::clone(&q);
        let q2 = Arc::clone(&q);
        let id1 = d.id.clone();
        let hash1 = d.content_hash.clone();
        let id2 = d.id.clone();
        let hash2 = d.content_hash.clone();

        let t1 = std::thread::spawn(move || q1.approve(&id1, &hash1).unwrap());
        let t2 = std::thread::spawn(move || q2.approve(&id2, &hash2).unwrap());
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();

        let transitions = [&r1, &r2]
            .iter()
            .filter(|o| matches!(o, ApprovalOutcome::Transitioned))
            .count();
        assert_eq!(transitions, 1, "exactly one approval must win the CAS: {r1:?} {r2:?}");
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Approved);
    }

    #[test]
    fn reject_and_expire_only_transition_from_pending() {
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 4, "snapshot", vec!["cmd".into()]).unwrap();
        assert_eq!(q.reject(&d.id).unwrap(), ApprovalOutcome::Transitioned);
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Rejected);
        // A second transition from Rejected must not work.
        assert_eq!(q.approve(&d.id, &d.content_hash).unwrap(), ApprovalOutcome::AlreadyResolved(DispatchState::Rejected));

        let e = q.enqueue("deep", "claude-code", "general", 5, "snapshot2", vec!["cmd".into()]).unwrap();
        assert_eq!(q.expire(&e.id).unwrap(), ApprovalOutcome::Transitioned);
        assert_eq!(q.get(&e.id).unwrap().unwrap().state, DispatchState::Expired);
        assert_eq!(q.reject(&e.id).unwrap(), ApprovalOutcome::AlreadyResolved(DispatchState::Expired));
    }

    #[test]
    fn approve_nonexistent_id_is_not_found() {
        // Review finding 1: "never existed" must be distinguishable from
        // "already resolved" so the HTTP layer (BWC-2) can answer 404 vs 409.
        let q = queue();
        assert_eq!(q.approve("no-such-id", "deadbeef").unwrap(), ApprovalOutcome::NotFound);
        assert_eq!(q.reject("no-such-id").unwrap(), ApprovalOutcome::NotFound);
        assert_eq!(q.expire("no-such-id").unwrap(), ApprovalOutcome::NotFound);
        assert!(q.get("no-such-id").unwrap().is_none());
    }

    #[test]
    fn corrupt_row_fails_loudly() {
        // Review finding 3: garbage in the store must surface as an error,
        // not silently degrade to empty command / Expired state.
        let q = queue();
        {
            let conn = q.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "INSERT INTO pending_dispatches
                 (id, agent_id, author_id, channel, turn, content_snapshot, content_hash, command_json, state, queued_at)
                 VALUES ('corrupt', 'x', 'y', 'general', 1, 's', 'h', 'NOT-JSON', 'BogusState', 0)",
                [],
            )
            .unwrap();
        }
        assert!(q.get("corrupt").is_err(), "corrupt command_json must error, not default");
        // SQL-side filter: the corrupt row is not "silently converted" — it
        // is simply not a Pending row as far as this query can tell. It is
        // invisible here but fails loudly on direct access (assertion above).
        assert_eq!(q.list_pending().unwrap().len(), 0, "corrupt state must NOT be laundered into the pending listing");
    }

    #[test]
    fn list_pending_returns_only_pending() {
        let q = queue();
        let a = q.enqueue("deep", "claude-code", "general", 6, "s1", vec!["cmd".into()]).unwrap();
        let b = q.enqueue("buffy", "claude-code", "general", 7, "s2", vec!["cmd".into()]).unwrap();
        q.approve(&a.id, &a.content_hash).unwrap();
        let pending = q.list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, b.id);
    }

    #[test]
    fn queue_survives_reopen() {
        // Durability requirement: the queue must survive a kernel restart.
        let path = std::env::temp_dir().join(format!("dispatch_test_{}.db", uuid::Uuid::new_v4().simple()));
        {
            let q = DispatchQueue::open(path.to_str().unwrap()).unwrap();
            q.enqueue("deep", "claude-code", "general", 8, "durable", vec!["cmd".into()]).unwrap();
        }
        let q = DispatchQueue::open(path.to_str().unwrap()).unwrap();
        assert_eq!(q.list_pending().unwrap().len(), 1);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn enqueue_once_dedups_identical_message() {
        // BWC-4: a broadcast replay must never double-queue a wake-up.
        let q = queue();
        assert!(q.enqueue_once("deep", "claude-code", "general", 10, "snap", vec!["cmd".into()]).unwrap());
        assert!(!q.enqueue_once("deep", "claude-code", "general", 10, "snap", vec!["cmd".into()]).unwrap());
        // A different agent on the same message is a distinct dispatch.
        assert!(q.enqueue_once("buffy", "claude-code", "general", 10, "snap", vec!["cmd".into()]).unwrap());
        // Same agent on a different message is a distinct dispatch.
        assert!(q.enqueue_once("deep", "jose", "general", 11, "snap2", vec!["cmd".into()]).unwrap());
        assert_eq!(q.list_pending().unwrap().len(), 3);
    }

    #[test]
    fn claim_approved_runs_exactly_once() {
        // BWC-4 acceptance test: two concurrent executor claims on the same
        // dispatch must yield exactly ONE Claimed — the process spawns once.
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 12, "snap", vec!["opencode".into(), "run".into()]).unwrap();
        q.approve(&d.id, &d.content_hash).unwrap();
        let q1 = Arc::clone(&q);
        let q2 = Arc::clone(&q);
        let id1 = d.id.clone();
        let id2 = d.id.clone();

        let t1 = std::thread::spawn(move || q1.claim_approved(&id1).unwrap());
        let t2 = std::thread::spawn(move || q2.claim_approved(&id2).unwrap());
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();

        let claims = [&r1, &r2]
            .iter()
            .filter(|o| matches!(o, ClaimOutcome::Claimed(_)))
            .count();
        assert_eq!(claims, 1, "exactly one executor must win the claim CAS: {r1:?} {r2:?}");
        let winner = match (r1, r2) {
            (ClaimOutcome::Claimed(d), _) | (_, ClaimOutcome::Claimed(d)) => d,
            other => panic!("no Claimed outcome: {other:?}"),
        };
        assert_eq!(winner.command, vec!["opencode".to_string(), "run".to_string()]);
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Executed);
    }

    #[test]
    fn claim_only_from_approved() {
        let q = queue();
        // Pending: not claimable.
        let p = q.enqueue("deep", "claude-code", "general", 13, "s", vec!["c".into()]).unwrap();
        assert_eq!(q.claim_approved(&p.id).unwrap(), ClaimOutcome::AlreadyResolved(DispatchState::Pending));
        // Rejected: not claimable.
        let r = q.enqueue("deep", "claude-code", "general", 14, "s", vec!["c".into()]).unwrap();
        q.reject(&r.id).unwrap();
        assert_eq!(q.claim_approved(&r.id).unwrap(), ClaimOutcome::AlreadyResolved(DispatchState::Rejected));
        // Already executed: second claim is a no-op.
        assert_eq!(q.claim_approved(&r.id).unwrap(), ClaimOutcome::AlreadyResolved(DispatchState::Rejected));
        // Nonexistent.
        assert_eq!(q.claim_approved("no-such-id").unwrap(), ClaimOutcome::NotFound);
    }

    #[test]
    fn full_lifecycle_enqueue_to_executed() {
        // The complete BWC-4 state machine: enqueue → approve (human, hash)
        // → claim (executor CAS) → Executed. Also verifies list_approved
        // shrinks after the claim.
        let q = queue();
        let d = q.enqueue("deep", "claude-code", "general", 15, "full cycle", vec!["cmd".into()]).unwrap();
        assert_eq!(q.list_approved().unwrap().len(), 0);
        q.approve(&d.id, &d.content_hash).unwrap();
        assert_eq!(q.list_approved().unwrap().len(), 1);
        let claimed = match q.claim_approved(&d.id).unwrap() {
            ClaimOutcome::Claimed(d) => d,
            other => panic!("expected Claimed, got {other:?}"),
        };
        assert_eq!(claimed.id, d.id);
        assert_eq!(q.list_approved().unwrap().len(), 0);
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Executed);
    }

    #[test]
    fn mark_execution_failed_transitions_only_from_executed() {
        // Audit finding #10: only the executor, only after its own winning
        // claim, can land a row in ExecutionFailed — and once there, neither
        // a re-claim nor a re-mark can touch it again (claim idempotency).
        let q = queue();
        let d = q
            .enqueue("deep", "claude-code", "general", 16, "spawn me", vec!["c".into()])
            .unwrap();

        // Pending: CAS refuses, reports the real state.
        assert_eq!(
            q.mark_execution_failed(&d.id).unwrap(),
            ApprovalOutcome::AlreadyResolved(DispatchState::Pending)
        );
        // Approved but unclaimed: still refused — the executor marks only
        // the row IT just claimed.
        q.approve(&d.id, &d.content_hash).unwrap();
        assert_eq!(
            q.mark_execution_failed(&d.id).unwrap(),
            ApprovalOutcome::AlreadyResolved(DispatchState::Approved)
        );
        // Claimed, spawn failed → the mark wins exactly once.
        assert!(matches!(
            q.claim_approved(&d.id).unwrap(),
            ClaimOutcome::Claimed(_)
        ));
        assert_eq!(
            q.mark_execution_failed(&d.id).unwrap(),
            ApprovalOutcome::Transitioned
        );
        assert_eq!(
            q.get(&d.id).unwrap().unwrap().state,
            DispatchState::ExecutionFailed
        );
        // Idempotent in both directions: re-mark and re-claim are no-ops.
        assert_eq!(
            q.mark_execution_failed(&d.id).unwrap(),
            ApprovalOutcome::AlreadyResolved(DispatchState::ExecutionFailed)
        );
        assert_eq!(
            q.claim_approved(&d.id).unwrap(),
            ClaimOutcome::AlreadyResolved(DispatchState::ExecutionFailed)
        );
        // The failed row never reappears as executor work.
        assert!(q.list_approved().unwrap().iter().all(|x| x.id != d.id));
        // Nonexistent id.
        assert_eq!(
            q.mark_execution_failed("no-such-id").unwrap(),
            ApprovalOutcome::NotFound
        );
    }

    #[test]
    fn dispatch_db_path_seam_unset_is_default_and_set_is_honored() {
        // D5029 (`TEST-ENV-LOCK-SISTEMICO`): cerradura GLOBAL de entorno del crate. La
        // cerradura privada de este modulo (o la ausencia de ella) no excluye a los demas
        // usuarios del seam de entorno: confusion, outputs, audit/task-context/dispatch db.
        let _cerradura_global = crate::test_env::serial();
        // Seam contract pinned in both directions (audit/confusion
        // precedent): unset → historical default; set → the env path wins.
        // Env is process-global — a static guard panics in development if a
        // second test in this binary ever races it.
        // SAFETY (set_var/remove_var): edition-2024 unsafe ops, guarded
        // single-user section.
        use std::sync::atomic::{AtomicBool, Ordering};
        static SEAM_TEST_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        assert!(
            !SEAM_TEST_IN_FLIGHT.swap(true, Ordering::SeqCst),
            "a second test in this binary is using TYLLUAN_DISPATCH_DB concurrently — env is process-global"
        );
        unsafe { std::env::remove_var("TYLLUAN_DISPATCH_DB") };
        assert_eq!(
            dispatch_db_path(),
            std::path::PathBuf::from("./data/pending_dispatches.db")
        );
        unsafe { std::env::set_var("TYLLUAN_DISPATCH_DB", "./elsewhere/dispatch.db") };
        assert_eq!(
            dispatch_db_path(),
            std::path::PathBuf::from("./elsewhere/dispatch.db")
        );
        unsafe { std::env::remove_var("TYLLUAN_DISPATCH_DB") };
        SEAM_TEST_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}
