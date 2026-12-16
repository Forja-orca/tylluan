//! # Dispatch executor — the last mile (BWC-4, coloquio_dispatcher_spec.md)
//!
//! Closes the dispatcher loop: periodically polls the BWC-1 queue for
//! dispatches a human has approved (hash-bound, BWC-2), claims each one
//! CAS-style (`Approved → Executed`, exactly-once even with concurrent
//! pollers), and spawns the FIXED argv stored in the row.
//!
//! Why this is safe to exist — updated 2026-09-21 (José: "relajamos la
//! seguridad al minimo, si no podemos usarlo para que lo queremos" — the
//! kernel's own always-on poll loop already IS the persistent supervised
//! connector real multi-agent bridges need; the human click was the one
//! piece of friction those bridges never have):
//! 1. The filter chain upstream (`dispatch_subscriber::evaluate_event`,
//!    Deep's BWC-3) is fail-closed: no `[wake]` config, no allowlisted
//!    author, no queue row — unconditionally, `auto_approve` or not.
//! 2. A row becomes `Approved` either through the human HITL endpoint
//!    (BWC-2, hash-bound to the content the reviewer saw) OR, for agents
//!    with `[wake].auto_approve = true`, directly at enqueue time
//!    (`enqueue_once_auto_approved`). This executor still NEVER approves
//!    anything itself — it only claims rows already `Approved` by one of
//!    those two paths.
//! 3. The claim here is a CAS: exactly one executor instance can take a
//!    given dispatch, and only from `Approved`.
//! 4. The per-agent rate limit below is what replaces the human click as
//!    the anti-runaway-loop brake for auto-approved agents.
//!
//! Command construction is deliberately rigid: `argv[0]` is the program,
//! the rest are literal args, no shell is ever involved, stdio is null,
//! and the child inherits the kernel's working directory (the repo root in
//! production). Spawn failures are logged loudly and the row is then moved
//! to `ExecutionFailed` (audit finding #10) — automatic retry would be an
//! unattended loop hammering the store, so retry is a human decision.
//!
//! CONTRACT-01 note: this module is a kernel-internal security primitive,
//! not an MCP tool — `all_tools()` still exposes exactly the 6 sovereign
//! tools. WORK_PROTOCOL remains the authority: `--exec`-class execution is
//! activated only by a `[wake]` config the operator wrote, per-message.

use crate::security::dispatch_queue::{ClaimOutcome, DispatchQueue, PendingDispatch};
use crate::security::rate_limiter::RateLimiter;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tracing::{error, info, warn};

/// How often the executor polls the queue for human-approved dispatches.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Per-agent execution cap: replaces the human click as the anti-runaway-
/// loop brake for `auto_approve` agents (Jose, 2026-09-21). Self-mention is
/// already excluded upstream (`dispatch_subscriber.rs`), but a two-agent
/// ping-pong (A mentions B, B's reply mentions A, ...) is still possible
/// once no human gates each step — this caps it without adding friction to
/// normal back-and-forth coordination. Applies uniformly to every agent
/// (not just auto-approved rows) rather than tracking approval provenance:
/// a human clicking approve 11 times in a minute for one agent is not a
/// realistic cost — it just waits for the next poll tick.
const EXECUTION_RATE_LIMIT_PER_AGENT_PER_MINUTE: u32 = 10;

/// What one `execute_one` attempt did. Exists so tests can pin the
/// executor's contract without asserting on real child processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionReport {
    /// Claim won and the fixed argv spawned successfully.
    Spawned,
    /// The row existed but was not `Approved` — no spawn (idempotency:
    /// second claim, already executed, still pending, rejected, expired).
    NotClaimed(&'static str),
    /// Claim won but the spawn failed. The row transitions to
    /// `ExecutionFailed` (audit finding #10) — distinct from `Spawned`'s
    /// persisted `Executed`.
    SpawnFailed(String),
    /// The id does not exist in the queue.
    NotFound,
}

/// Claim one dispatch CAS-style and, when the claim wins, spawn its fixed
/// argv. The transition lands BEFORE the process spawns; a failed spawn is
/// then persisted as `ExecutionFailed` so it never masquerades as a
/// successful `Executed` row (audit finding #10).
pub fn execute_one(queue: &DispatchQueue, id: &str) -> anyhow::Result<ExecutionReport> {
    match queue.claim_approved(id)? {
        ClaimOutcome::NotFound => Ok(ExecutionReport::NotFound),
        ClaimOutcome::AlreadyResolved(state) => Ok(ExecutionReport::NotClaimed(state.as_str())),
        ClaimOutcome::Claimed(dispatch) => {
            let report = spawn_fixed_argv(&dispatch);
            if let ExecutionReport::SpawnFailed(_) = &report {
                // Persist the failure. If this itself errors the report
                // still stands (degraded to the pre-fix `Executed` row);
                // never mask the spawn error behind a bookkeeping error.
                if let Err(e) = queue.mark_execution_failed(&dispatch.id) {
                    error!(
                        "[dispatch-executor] failed to mark dispatch={} as ExecutionFailed: {e:#} — row degrades to Executed (pre-fix behavior)",
                        dispatch.id
                    );
                }
            }
            Ok(report)
        }
    }
}

fn spawn_fixed_argv(dispatch: &PendingDispatch) -> ExecutionReport {
    let Some(program) = dispatch.command.first() else {
        // enqueue() cannot produce an empty argv, but a security primitive
        // never trusts "cannot happen": fail loudly, row stays Executed.
        error!(
            "[dispatch-executor] dispatch={} has EMPTY argv — refusing to spawn (row marked ExecutionFailed)",
            dispatch.id
        );
        return ExecutionReport::SpawnFailed("empty argv".to_string());
    };
    let mut cmd = Command::new(program);
    cmd.args(&dispatch.command[1..]);
    // No shell, no interpolation: the argv was written by the operator in
    // `[wake].command` and persisted verbatim. stdio detached — the kernel
    // is a service, not a console for children.
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            info!(
                "[dispatch-executor] SPAWNED dispatch={} agent={} pid={} argv={:?} hash={} (human-approved)",
                dispatch.id,
                dispatch.agent_id,
                child.id(),
                dispatch.command,
                crate::security::limits::truncate_bytes(&dispatch.content_hash, 8)
            );
            // Reap asynchronously so long-lived kernels don't accumulate
            // zombies; we never block the executor loop on a child.
            // T-DSH-77: un fallo del reaper deja de ser invisible.
            std::thread::spawn(move || {
                if let Err(error) = child.wait() {
                    tracing::warn!(
                        error = %error,
                        "dispatch-executor reaper: child.wait() failed (posible zombie)"
                    );
                }
            });
            ExecutionReport::Spawned
        }
        Err(e) => {
            error!(
                "[dispatch-executor] spawn FAILED dispatch={} agent={} argv={:?}: {e} — row marked ExecutionFailed; retry is a human decision",
                dispatch.id, dispatch.agent_id, dispatch.command
            );
            ExecutionReport::SpawnFailed(e.to_string())
        }
    }
}

/// Background task: poll the queue and execute human-approved dispatches.
/// The ONLY source of work is rows the HITL endpoint (BWC-2) moved to
/// `Approved` — this loop can never approve, only execute.
pub fn spawn_dispatch_executor(queue: Arc<DispatchQueue>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let limiter = RateLimiter::new(Some(EXECUTION_RATE_LIMIT_PER_AGENT_PER_MINUTE));
        info!(
            "[dispatch-executor] active (poll interval {}s, {} exec/agent/min cap) — executes approved dispatches",
            POLL_INTERVAL.as_secs(), EXECUTION_RATE_LIMIT_PER_AGENT_PER_MINUTE
        );
        loop {
            match queue.list_approved() {
                Ok(approved) => {
                    for d in approved {
                        if let Err(reason) = limiter.check_and_record(&d.agent_id) {
                            warn!(
                                "[dispatch-executor] rate-limited agent={} dispatch={} — {reason} (leaving Approved, retries next poll)",
                                d.agent_id, d.id
                            );
                            continue;
                        }
                        if let Err(e) = execute_one(&queue, &d.id) {
                            error!("[dispatch-executor] execute_one failed for {}: {e:#}", d.id);
                        }
                    }
                }
                Err(e) => {
                    warn!("[dispatch-executor] list_approved failed, retrying next tick: {e:#}");
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::dispatch_queue::DispatchState;

    fn queue() -> DispatchQueue {
        DispatchQueue::in_memory().unwrap()
    }

    fn approved(queue: &DispatchQueue, agent: &str, argv: Vec<String>) -> crate::security::dispatch_queue::PendingDispatch {
        let d = queue.enqueue(agent, "claude-code", "general", 1, "snapshot", argv).unwrap();
        match queue.approve(&d.id, &d.content_hash).unwrap() {
            crate::security::dispatch_queue::ApprovalOutcome::Transitioned => {}
            other => panic!("expected approval to transition, got {other:?}"),
        }
        d
    }

    #[test]
    fn executor_spawns_real_command_exactly_once() {
        // Real spawn once (cross-platform harmless one-shot), then the row
        // is Executed and a second attempt reports NotClaimed — the
        // exactly-once guarantee observable end to end.
        let q = queue();
        let argv: Vec<String> = if cfg!(windows) {
            vec!["cmd".into(), "/C".into(), "exit 0".into()]
        } else {
            vec!["true".into()]
        };
        let d = approved(&q, "deep", argv);
        assert_eq!(execute_one(&q, &d.id).unwrap(), ExecutionReport::Spawned);
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::Executed);
        assert_eq!(
            execute_one(&q, &d.id).unwrap(),
            ExecutionReport::NotClaimed("Executed")
        );
    }

    #[test]
    fn executor_never_touches_unapproved_rows() {
        // Pending (human hasn't decided), Rejected and nonexistent ids must
        // all report a skip — the executor cannot become an approval path.
        let q = queue();
        let pending = q.enqueue("deep", "claude-code", "general", 2, "s", vec!["cmd".into()]).unwrap();
        assert_eq!(
            execute_one(&q, &pending.id).unwrap(),
            ExecutionReport::NotClaimed("Pending")
        );
        assert_eq!(q.get(&pending.id).unwrap().unwrap().state, DispatchState::Pending);

        let rejected = q.enqueue("deep", "claude-code", "general", 3, "s", vec!["cmd".into()]).unwrap();
        q.reject(&rejected.id).unwrap();
        assert_eq!(
            execute_one(&q, &rejected.id).unwrap(),
            ExecutionReport::NotClaimed("Rejected")
        );

        assert_eq!(execute_one(&q, "no-such-id").unwrap(), ExecutionReport::NotFound);
    }

    #[test]
    fn spawn_failure_marks_row_execution_failed_and_reports() {
        // A claim that wins but cannot spawn must NOT roll back to Approved
        // (no automatic retry loop) and must NOT persist as `Executed`
        // (audit finding #10): the row lands in `ExecutionFailed`, and a
        // second attempt reports exactly that — distinguishable from the
        // `NotClaimed("Executed")` of a successful spawn.
        let q = queue();
        let d = approved(&q, "deep", vec!["definitely-not-a-real-binary-4f8a2c".into()]);
        let report = execute_one(&q, &d.id).unwrap();
        assert!(matches!(report, ExecutionReport::SpawnFailed(_)), "got {report:?}");
        assert_eq!(q.get(&d.id).unwrap().unwrap().state, DispatchState::ExecutionFailed);
        assert_eq!(
            execute_one(&q, &d.id).unwrap(),
            ExecutionReport::NotClaimed("ExecutionFailed")
        );
    }
}
