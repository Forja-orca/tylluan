//! Single-flight guild start that does not need the registry lock.
//!
//! The spawn and MCP handshake run in their own task on a staged copy of the
//! guild. Whoever holds the registry afterwards publishes the result, so a
//! caller that keeps the write lock across the wait cannot deadlock it.

use super::{GuildProcess, GuildRegistry};
use anyhow::{bail, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::{watch, RwLock};
use tracing::warn;

/// Identifies one life of a guild slot: it changes on every `kill()` and on
/// every re-registration.
pub(super) fn next_incarnation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The staged guild and its spawn error, until somebody publishes them.
type Staged = Arc<Mutex<Option<(GuildProcess, Option<String>)>>>;

pub(crate) struct PendingStart {
    incarnation: u64,
    done: watch::Receiver<bool>,
    staged: Staged,
    outcome: OnceLock<Result<(), String>>,
}

impl PendingStart {
    async fn wait(&self) {
        // An error means the start task died; `finish_start` reports it.
        let _ = self.done.clone().wait_for(|d| *d).await;
    }
}

enum Start {
    Ready,
    Wait(Arc<PendingStart>),
    /// A start from an earlier life of the guild is still running. It has to
    /// end first: two spawns of one name kill each other's process by name.
    Obsolete(Arc<PendingStart>),
}

impl GuildProcess {
    fn staging_copy(&self) -> GuildProcess {
        let mut copy = GuildProcess::new(&self.name, self.launcher.clone(), self.always_on, None, 1);
        copy.tool_integrity = self.tool_integrity.clone();
        copy.down_reason = self.down_reason;
        copy.last_error = self.last_error.clone();
        copy
    }
}

impl GuildRegistry {
    async fn begin_start(&mut self, guild_name: &str) -> Result<Start> {
        if let Some(guild) = self.guilds.get_mut(guild_name)
            && guild.collect_dead().await
        {
            self.rebuild_tool_index();
        }
        let Some(guild) = self.guilds.get(guild_name) else {
            bail!("Unknown guild: '{guild_name}'");
        };
        if !guild.is_running() && guild.dies_in_a_loop() {
            bail!(
                "Guild '{guild_name}' keeps dying right after start. Check data/logs/guilds/{guild_name}.err; it will be retried later."
            );
        }
        if guild.is_running() {
            return Ok(Start::Ready);
        }
        if let Some(pending) = self.pending_starts.get(guild_name) {
            let pending = Arc::clone(pending);
            return Ok(if pending.incarnation == guild.incarnation {
                Start::Wait(pending)
            } else {
                Start::Obsolete(pending)
            });
        }

        // T13: Crash backoff — prevent crash-loop storms
        if guild.crash_count > 0 {
            let backoff_secs = GuildProcess::backoff_secs(guild.crash_count);
            if let Some(last_crash) = guild.last_crash_at {
                let elapsed = last_crash.elapsed().as_secs();
                if elapsed < backoff_secs {
                    bail!(
                        "Guild '{}' is in crash backoff ({}/{} failures). Retry in {}s.",
                        guild_name, guild.crash_count, 5, backoff_secs - elapsed
                    );
                }
            }
        }

        let guilds_dir = self.guilds_dir.clone();
        let timeouts = self.timeouts_for(guild_name);
        let mut copy = guild.staging_copy();
        let (done_tx, done) = watch::channel(false);
        let staged = Staged::default();
        let pending = Arc::new(PendingStart {
            incarnation: guild.incarnation,
            done,
            staged: Arc::clone(&staged),
            outcome: OnceLock::new(),
        });
        tokio::spawn(async move {
            let error = copy.spawn(&guilds_dir, &timeouts).await.err().map(|e| e.to_string());
            *staged.lock().unwrap_or_else(|e| e.into_inner()) = Some((copy, error));
            let _ = done_tx.send(true);
        });
        self.pending_starts.insert(guild_name.to_string(), Arc::clone(&pending));
        Ok(Start::Wait(pending))
    }

    /// Publish a finished start. The first caller applies it; the rest get the
    /// same outcome.
    fn finish_start(&mut self, guild_name: &str, pending: &Arc<PendingStart>) -> Result<()> {
        if pending.outcome.get().is_none() {
            let outcome = self.publish_start(guild_name, pending);
            let _ = pending.outcome.set(outcome);
            if self.pending_starts.get(guild_name).is_some_and(|p| Arc::ptr_eq(p, pending)) {
                self.pending_starts.remove(guild_name);
            }
        }
        match pending.outcome.get() {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => bail!("{e}"),
            None => bail!("Guild '{guild_name}' start was lost"),
        }
    }

    fn publish_start(&mut self, guild_name: &str, pending: &PendingStart) -> Result<(), String> {
        let taken = pending.staged.lock().unwrap_or_else(|e| e.into_inner()).take();
        // A staged process that is not published is just dropped, which kills
        // that one child. Not `shutdown()`: it kills every child of the name.
        let Some((mut staged, error)) = taken else {
            return Err(format!("Guild '{guild_name}' start was aborted"));
        };
        let Some(guild) = self.guilds.get_mut(guild_name) else {
            return Err(format!("Unknown guild: '{guild_name}'"));
        };
        if guild.is_running() {
            return Ok(());
        }
        if guild.incarnation != pending.incarnation {
            crate::security::guild_credential::revoke_guild(guild_name);
            return Err(format!("Guild '{guild_name}' was stopped while it was starting"));
        }
        guild.restarts.append(&mut staged.restarts);
        guild.down_reason = staged.down_reason;
        guild.last_error = staged.last_error.take();
        if let Some(error) = error {
            guild.crash_count += 1;
            guild.last_crash_at = Some(Instant::now());
            let backoff = GuildProcess::backoff_secs(guild.crash_count);
            warn!(
                "⚠️ Guild '{}' crash #{} — backoff {}s before next retry",
                guild_name, guild.crash_count, backoff
            );
            let _ = self.save();
            return Err(error);
        }
        guild.proxy = staged.proxy.take();
        guild.call_budget = staged.call_budget;
        guild.tools = std::mem::take(&mut staged.tools);
        // Approvals and revocations made while it was starting are kept.
        guild.tool_integrity.absorb(staged.tool_integrity);
        let revoked = &guild.tool_integrity;
        guild.tools.retain(|t| !revoked.is_revoked(&t.name));
        guild.en_sandbox = staged.en_sandbox;
        guild.last_access = Instant::now();
        guild.crash_count = 0;
        guild.last_crash_at = None;
        self.rebuild_tool_index();
        let _ = self.save();
        Ok(())
    }

    /// Spawn a guild by name (on-demand loading).
    /// Includes exponential backoff: if a guild crashed N times consecutively,
    /// it must wait 2^N seconds (max 300s) before retrying.
    ///
    /// The caller keeps the registry locked while it waits. Prefer
    /// [`ensure_guild_running_shared`].
    pub async fn ensure_guild_running(&mut self, guild_name: &str) -> Result<()> {
        loop {
            match self.begin_start(guild_name).await? {
                Start::Ready => return Ok(()),
                Start::Wait(pending) => {
                    pending.wait().await;
                    return self.finish_start(guild_name, &pending);
                }
                Start::Obsolete(pending) => {
                    pending.wait().await;
                    // Its outcome belongs to the earlier life.
                    let _ = self.finish_start(guild_name, &pending);
                }
            }
        }
    }
}

/// Like [`GuildRegistry::ensure_guild_running`], but the registry is free while
/// the guild starts. Cancelling the caller does not cancel the start.
pub async fn ensure_guild_running_shared(
    registry: &Arc<RwLock<GuildRegistry>>,
    guild_name: &str,
) -> Result<()> {
    let registry = Arc::clone(registry);
    let name = guild_name.to_string();
    tokio::spawn(async move {
        loop {
            let start = registry.write().await.begin_start(&name).await?;
            match start {
                Start::Ready => return Ok(()),
                Start::Wait(pending) => {
                    pending.wait().await;
                    return registry.write().await.finish_start(&name, &pending);
                }
                Start::Obsolete(pending) => {
                    pending.wait().await;
                    let _ = registry.write().await.finish_start(&name, &pending);
                }
            }
        }
    })
    .await?
}
