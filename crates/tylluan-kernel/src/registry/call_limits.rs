//! Cap on tool calls in flight (running or queued), global and per guild.
//!
//! Without a cap the queue in front of a slow guild grows without bound. The
//! actor and the direct MCP paths share it. The values are far above normal use.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(crate) const MAX_CALLS_TOTAL: usize = 256;
pub(crate) const MAX_CALLS_PER_GUILD: usize = 64;

#[derive(Default)]
struct InFlight {
    total: usize,
    per_guild: HashMap<String, usize>,
}

#[derive(Clone, Default)]
pub(crate) struct CallLimits(Arc<Mutex<InFlight>>);

static PROCESS: std::sync::LazyLock<CallLimits> = std::sync::LazyLock::new(CallLimits::default);

/// Held while a call is in flight.
pub(crate) struct CallSlot {
    limits: CallLimits,
    guild: String,
}

impl CallLimits {
    /// The one budget shared by the actor and the direct call paths.
    pub(crate) fn process_wide() -> CallLimits {
        PROCESS.clone()
    }

    pub(crate) fn try_admit(&self, guild: &str) -> anyhow::Result<CallSlot> {
        let mut now = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let in_guild = now.per_guild.get(guild).copied().unwrap_or(0);
        if now.total >= MAX_CALLS_TOTAL || in_guild >= MAX_CALLS_PER_GUILD {
            anyhow::bail!(
                "GUILD_BUSY|{guild}|too many calls in flight ({in_guild} for this guild, {} in total) — retry shortly",
                now.total
            );
        }
        now.total += 1;
        now.per_guild.insert(guild.to_string(), in_guild + 1);
        Ok(CallSlot { limits: self.clone(), guild: guild.to_string() })
    }
}

impl Drop for CallSlot {
    fn drop(&mut self) {
        let mut now = self.limits.0.lock().unwrap_or_else(|e| e.into_inner());
        now.total = now.total.saturating_sub(1);
        if let Some(n) = now.per_guild.get_mut(&self.guild) {
            *n -= 1;
            if *n == 0 {
                now.per_guild.remove(&self.guild);
            }
        }
    }
}
