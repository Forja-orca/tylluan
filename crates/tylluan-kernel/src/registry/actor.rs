use crate::config::ServiceConfig;
use crate::registry::service_manager::ServiceManager;
use crate::registry::call_limits::CallLimits;
use crate::registry::guild_process::{deadline_result, ensure_guild_running_shared, GuildRegistry, DEADLINE_FLOOR, GuildProcess, GuildStatus, GuildCallStats, GuardedKill};
use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio::time::{timeout, timeout_at, Instant};
use tracing::info;

/// Mensajes que el RegistryActor puede procesar
pub enum RegistryMessage {
    Register {
        name: String,
        module_path: String,
        always_on: bool,
        timeout_ms: Option<u64>,
        resp: oneshot::Sender<()>,
    },
    EnsureRunning {
        name: String,
        resp: oneshot::Sender<Result<()>>,
    },
    CallTool {
        guild_name: String,
        params: rmcp::model::CallToolRequestParams,
        requested_by: Option<String>,
        resp: oneshot::Sender<Result<rmcp::model::CallToolResult>>,
    },
    GetTools {
        resp: oneshot::Sender<rmcp::model::Tool>,
    },
    StatusAll {
        resp: oneshot::Sender<Vec<GuildStatus>>,
    },
    FindGuildForTool {
        tool_name: String,
        resp: oneshot::Sender<Option<String>>,
    },
    GetGuildStats {
        resp: oneshot::Sender<(usize, usize)>,
    },
    ListGuilds {
        query: Option<String>,
        resp: oneshot::Sender<Vec<serde_json::Value>>,
    },
    KillGuild {
        name: String,
        resp: oneshot::Sender<Result<()>>,
    },
    ReapIdle,
    ResetBackoff {
        name: String,
        resp: oneshot::Sender<Result<()>>,
    },
    Shutdown {
        resp: oneshot::Sender<()>,
    },
}

pub struct RegistryActor {
    receiver: mpsc::Receiver<RegistryMessage>,
    registry: Arc<RwLock<GuildRegistry>>,
    services: Option<Arc<ServiceManager>>,
    service_configs: std::collections::HashMap<String, ServiceConfig>,
    call_limits: CallLimits,
    /// Smallest total budget of a tool call, whatever the guild ceiling.
    deadline_floor: Duration,
    /// Serialises service starts, so a second caller waits for readiness.
    service_gate: Arc<tokio::sync::Mutex<()>>,
}

async fn ensure_service(
    services: Option<&Arc<ServiceManager>>,
    configs: &std::collections::HashMap<String, ServiceConfig>,
    gate: &tokio::sync::Mutex<()>,
    guild: &str,
) -> Result<()> {
    let Some(sm) = services else { return Ok(()) };
    if ServiceManager::service_for_guild(configs, guild).is_none() {
        return Ok(());
    }
    let _one_at_a_time = gate.lock().await;
    sm.ensure_for_guild(configs, guild).await
}

/// A transport-level failure (child process died / stdio closed) vs a business
/// error returned by the guild's tool. Only transport failures warrant killing
/// the dead proxy and respawning — the process is gone either way.
fn is_transport_failure(call_str: &str) -> bool {
    call_str.contains("Transport") || call_str.contains("disconnected")
}

/// Structured classification of one retry-loop attempt, captured where the
/// result is constructed instead of re-parsed from the serialized JSON.
/// T981: sniffing `call_str.contains("GUILD_TIMEOUT" | "disconnected")` let a
/// legitimate tool output that happened to contain those literals steer the
/// loop into killing + re-running a call that had already succeeded (double
/// side effects), or into treating a business error as a dead transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptOutcome {
    /// `Ok` result with `is_error` unset/false — the attempt is done.
    Success,
    /// Our own deadline fired (GUILD_TIMEOUT built below) — respawn + retry.
    Timeout,
    /// Proxy reported a dead transport — kill (if idle) + retry.
    TransportFailure,
    /// Business/other error — return immediately, no retry.
    TerminalError,
}

/// Classify a raw tool result BEFORE any marker string is formatted from it:
/// only `is_error` is authoritative for a result the guild actually returned.
fn classify_ok(res: &rmcp::model::CallToolResult) -> AttemptOutcome {
    if res.is_error.unwrap_or(false) {
        AttemptOutcome::TerminalError
    } else {
        AttemptOutcome::Success
    }
}

/// Classify a proxy-level error, scoped to the error text itself — the only
/// text that can legitimately describe the transport.
fn classify_err(err_text: &str) -> AttemptOutcome {
    if is_transport_failure(err_text) {
        AttemptOutcome::TransportFailure
    } else {
        AttemptOutcome::TerminalError
    }
}

/// U110 (2026-12-08): tope de la ventana de backoff T13 que el retry loop
/// espera in situ tras una muerte de transporte. La primera muerte cuenta
/// crash_count=1 -> backoff 2^1 = 2 s; a partir de la segunda (4 s+) se
/// mantiene el espaciado D-110 (el intento se quema y la recuperación queda
/// para la llamada siguiente, ventana por medio).
const U110_BACKOFF_WAIT_CAP_SECS: u64 = 2;

/// U110: ¿debe el retry loop esperar el backoff T13 que su propio kill armado
/// (D-110 cuenta la muerte de transporte) acaba de activar? Sólo para el bail
/// "crash backoff" de `ensure_guild_running` y sólo si la ventana restante cabe
/// en el tope. Devuelve los segundos a esperar, o `None` si el intento debe
/// seguir su curso (error de spawn, ventana larga, o éxito).
///
/// Prueba roja de U110 sin esta función: los 3 reintentos de la llamada que
/// detectó la muerte morían en <1 ms con "proxy or semaphore missing"
/// (HTTP 500) contra el backoff que el mismo kill acababa de armar.
pub(crate) fn u110_retry_backoff_wait(
    err: Option<&anyhow::Error>,
    backoff_remaining_secs: Option<u64>,
) -> Option<u64> {
    let is_backoff_bail = err.is_some_and(|e| e.to_string().contains("crash backoff"));
    if !is_backoff_bail {
        return None;
    }
    backoff_remaining_secs.filter(|r| *r <= U110_BACKOFF_WAIT_CAP_SECS)
}

impl RegistryActor {
    /// Create the actor + handle pair. The Arc<RwLock<GuildRegistry>> is shared:
    /// the actor serializes mutations through messages, but the same Arc can
    /// also be held by TylluanServer for legacy direct-access patterns.
    pub fn new(registry: Arc<RwLock<GuildRegistry>>) -> (Self, RegistryHandle) {
        let (sender, receiver) = mpsc::channel(100);
        let actor = Self {
            receiver,
            registry: registry.clone(),
            services: None,
            service_configs: std::collections::HashMap::new(),
            call_limits: CallLimits::process_wide(),
            deadline_floor: DEADLINE_FLOOR,
            service_gate: Arc::default(),
        };
        let handle = RegistryHandle::new(sender, registry);
        (actor, handle)
    }

    pub fn with_services(mut self, sm: Arc<ServiceManager>, configs: std::collections::HashMap<String, ServiceConfig>) -> Self {
        self.services = Some(sm);
        self.service_configs = configs;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_call_limits(mut self, limits: CallLimits) -> Self {
        self.call_limits = limits;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_deadline_floor(mut self, floor: Duration) -> Self {
        self.deadline_floor = floor;
        self
    }

    pub async fn run(mut self) {
        info!("🎭 Registry Actor started");
        while let Some(msg) = self.receiver.recv().await {
            match msg {
                RegistryMessage::Register { name, module_path, always_on, timeout_ms, resp } => {
                    self.registry.write().await.register(&name, &module_path, always_on, timeout_ms);
                    let _ = resp.send(());
                }
                RegistryMessage::EnsureRunning { name, resp } => {
                    // Off the actor loop: a slow start must not stall it.
                    let registry = Arc::clone(&self.registry);
                    let services = self.services.clone();
                    let configs = self.service_configs.clone();
                    let gate = Arc::clone(&self.service_gate);
                    tokio::spawn(async move {
                        let result = match ensure_service(services.as_ref(), &configs, &gate, &name).await {
                            Ok(()) => ensure_guild_running_shared(&registry, &name).await,
                            Err(e) => Err(anyhow::anyhow!("servicio on-demand asociado a '{name}' fallo: {e}")),
                        };
                        let _ = resp.send(result);
                    });
                }
                RegistryMessage::CallTool { guild_name, params, requested_by, resp } => {
                    let registry = Arc::clone(&self.registry);
                    let services = self.services.clone();
                    let service_configs = self.service_configs.clone();
                    let service_gate = Arc::clone(&self.service_gate);
                    let deadline_floor = self.deadline_floor;
                    let slot = match self.call_limits.try_admit(&guild_name) {
                        Ok(slot) => slot,
                        Err(e) => {
                            tracing::warn!("{e}");
                            let _ = resp.send(Err(e));
                            continue;
                        }
                    };
                    let received = Instant::now();
                    tokio::spawn(async move {
                        let _slot = slot;
                        let total = registry.read().await.call_deadline(&guild_name, deadline_floor);
                        // A budget too large for the clock means none.
                        let deadline = received
                            .checked_add(total)
                            .unwrap_or_else(|| received + Duration::from_secs(86_400 * 365));
                        let call_started_unix = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let timeouts_secs = [30, 60, 120, 180];
                        let mut attempt = 0;
                        let mut final_result = None;
                        // T-DSH-181: the proxy THIS task's last attempt used.
                        // Retries may only kill the generation that failed to
                        // them — never whatever happens to be in the slot,
                        // which a concurrent respawner (supervisor, or the
                        // sibling task of the next dashboard poll) may have
                        // just made live.
                        let mut last_attempt_proxy: Option<Arc<crate::registry::proxy::ProxyKind>> = None;

                        while attempt < timeouts_secs.len() {
                            if Instant::now() >= deadline {
                                final_result = Some(Ok(deadline_result(&guild_name, total)));
                                break;
                            }
                            let timeout_secs = timeouts_secs[attempt];
                            let timeout_dur = std::time::Duration::from_secs(timeout_secs);

                            // Step 1: Ensure guild is running — lazy guilds start on first demand
                            {
                                if !registry.read().await.guilds.contains_key(&guild_name) {
                                    let _ = resp.send(Err(anyhow::anyhow!("Guild '{guild_name}' not found")));
                                    return;
                                }
                                if attempt > 0 {
                                    let mut reg = registry.write().await;
                                    // Fresh spawn for this retry — but only when no
                                    // other caller is mid-call: kill() yanks the
                                    // proxy out from under concurrent callers (T981).
                                    // T-DSH-181: additionally, only kill the proxy
                                    // THIS task's previous attempt used. If the slot
                                    // holds another generation, a concurrent respawner
                                    // (supervisor, sibling task of the next poll)
                                    // already replaced it — killing that fresh proxy
                                    // and spawning a third is what sustained the
                                    // kill→respawn storm (measured live 2026-11-05:
                                    // the retry task of one dashboard poll killed the
                                    // supervisor's just-restored proxy 60 microseconds
                                    // after "Successfully restored").
                                    if let Some(prev) = &last_attempt_proxy {
                                        match reg.kill_guild_if_idle_matching(&guild_name, prev).await {
                                            GuardedKill::Killed => tracing::warn!(
                                                "🛑 [Retry] Killing guild '{}' for fresh spawn (my attempt's proxy)",
                                                guild_name
                                            ),
                                            GuardedKill::InFlight => tracing::warn!(
                                                "⚠️ [Retry] Guild '{}' has callers in flight — kill skipped, retrying same process",
                                                guild_name
                                            ),
                                            GuardedKill::Stale => tracing::warn!(
                                                "♻️ [Retry] Guild '{}' proxy already replaced by another task — NOT killing the fresh spawn (T-DSH-181)",
                                                guild_name
                                            ),
                                            GuardedKill::Missing => {}
                                        }
                                    }
                                }
                            }
                            // Start outside the registry lock, within the deadline.
                            match timeout_at(deadline, ensure_service(services.as_ref(), &service_configs, &service_gate, &guild_name)).await {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => tracing::warn!("servicio on-demand de '{guild_name}' no arranco: {e}"),
                                Err(_) => continue,
                            }
                            let (needs_start, ao) = registry.read().await.guilds.get(&guild_name)
                                .map(|g| (!g.is_running(), g.always_on))
                                .unwrap_or((false, false));
                            if needs_start {
                                tracing::info!("🚀 [{}] Starting guild '{}' on demand (attempt {})",
                                    if ao { "always-on" } else { "lazy" }, guild_name, attempt);
                                let Ok(ensured) = timeout_at(deadline, ensure_guild_running_shared(&registry, &guild_name)).await else {
                                    continue;
                                };
                                // U110: the guarded kill in the TransportFailure arm counts the
                                // death (D-110), which arms the T13 backoff — 2 s after the
                                // first death. Without the wait below, ensure_guild_running
                                // bails instantly with "crash backoff" and every retry burns in
                                // under 1 ms (measured live 2026-12-08: HTTP 500). Wait the
                                // short backoff out (capped: repeated deaths keep the D-110
                                // spacing).
                                let backoff_wait = u110_retry_backoff_wait(
                                    ensured.as_ref().err(),
                                    registry.read().await.guilds.get(&guild_name).and_then(|g| g.crash_backoff_remaining_secs()),
                                );
                                if let Some(wait_secs) = backoff_wait {
                                    tracing::info!(
                                        "⏳ [Retry Loop] Guild '{}' en backoff T13 ({}s restantes) — esperando a respawnear (tope {}s, U110)",
                                        guild_name, wait_secs, U110_BACKOFF_WAIT_CAP_SECS
                                    );
                                    tokio::time::sleep(Duration::from_secs(wait_secs)).await;
                                    match timeout_at(deadline, ensure_guild_running_shared(&registry, &guild_name)).await {
                                        Ok(Ok(())) => {}
                                        Ok(Err(e2)) => tracing::warn!(
                                            "🛑 [Retry Loop] ensure_guild_running falló para '{}' tras esperar el backoff: {e2}",
                                            guild_name
                                        ),
                                        Err(_) => continue,
                                    }
                                } else if let Err(e) = ensured {
                                    // Never drop the Result silently again (U110).
                                    tracing::warn!(
                                        "🛑 [Retry Loop] ensure_guild_running falló para '{}': {e}",
                                        guild_name
                                    );
                                }
                            }
                            // For lazy guilds just started, yield briefly so MCP handshake can complete
                            // The retry loop handles the case where it's still not ready
                            tokio::task::yield_now().await;

                            // Step 2: Brief read lock to clone proxy + semaphore + tool_timeout
                            let (proxy, semaphore, tool_timeout) = {
                                let reg = registry.read().await;
                                if let Some(guild) = reg.guilds.get(&guild_name) {
                                    (guild.get_proxy(), Some(guild.get_semaphore()), guild.tool_timeout)
                                } else {
                                    (None, None, None)
                                }
                            };

                            let (proxy, semaphore) = match (proxy, semaphore) {
                                (Some(p), Some(s)) => (p, s),
                                _ => {
                                    tracing::error!("❌ [Retry Loop] Guild '{}' proxy or semaphore missing", guild_name);
                                    attempt += 1;
                                    continue;
                                }
                            };
                            // T-DSH-181: remember WHICH proxy this attempt
                            // rode — the retry kill and the transport-failure
                            // cleanup below may kill exactly this generation,
                            // never whatever happens to sit in the slot.
                            last_attempt_proxy = Some(Arc::clone(&proxy));

                            if tool_timeout.is_none() {
                                tracing::info!(
                                    "🔄 [Retry Loop] Guild '{}' tool call attempt {}/{} (CPU inference, no per-attempt timeout)",
                                    guild_name, attempt + 1, timeouts_secs.len()
                                );
                             } else {
                                 tracing::info!(
                                     "🔄 [Retry Loop] Guild '{}' tool call attempt {}/{} with {}s timeout",
                                     guild_name, attempt + 1, timeouts_secs.len(), timeout_secs
                                 );
                             }

                            // Step 3: Execute tool call outside of any lock!
                            let Ok(permit) = timeout_at(deadline, semaphore.acquire()).await else {
                                continue;
                            };
                            let permit = permit
                                .map_err(|_| anyhow::anyhow!("Guild '{guild_name}' semaphore closed"));

                            let call_start = std::time::Instant::now();
                            // Outcome is assigned on EVERY arm below — the
                            // compiler enforces it, so no arm can forget to
                            // classify its own result.
                            let outcome;
                            let call_result = match permit {
                                Ok(_permit) => {
                                    let call_fut = proxy.call_tool(params.clone());
                                    // The attempt gets its own ladder step, never more
                                    // than what is left of the total budget.
                                    let left = deadline.saturating_duration_since(Instant::now());
                                    let step = tool_timeout.map(|_| timeout_dur).filter(|d| *d < left);
                                    match timeout(step.unwrap_or(left), call_fut).await {
                                        Ok(Ok(res)) => {
                                            outcome = classify_ok(&res);
                                            res
                                        }
                                        Ok(Err(e)) => {
                                            outcome = classify_err(&e.to_string());
                                            crate::registry::proxy::error_result(&format!("GUILD_ERROR|{guild_name}|{e}"))
                                        }
                                        Err(_) if step.is_some() => {
                                            outcome = AttemptOutcome::Timeout;
                                            crate::registry::proxy::error_result(&format!("GUILD_TIMEOUT|{guild_name}|{timeout_secs}s"))
                                        }
                                        Err(_) => {
                                            outcome = AttemptOutcome::TerminalError;
                                            deadline_result(&guild_name, total)
                                        }
                                    }
                                }
                                Err(e) => {
                                    outcome = AttemptOutcome::TerminalError;
                                    crate::registry::proxy::error_result(&format!("Guild '{guild_name}' semaphore error: {e}"))
                                }
                            };
                            let latency = call_start.elapsed().as_millis() as u64;
                            let success = !call_result.is_error.unwrap_or(false);

                            // Step 4: Update performance counters briefly under read lock
                            {
                                let reg = registry.read().await;
                                if let Some(guild) = reg.guilds.get(&guild_name) {
                                    guild.perf_total_calls.fetch_add(1, Ordering::Relaxed);
                                    guild.perf_total_latency_ms.fetch_add(latency, Ordering::Relaxed);
                                    guild.perf_last_call_unix.store(
                                        std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap_or_default()
                                            .as_secs(),
                                        Ordering::Relaxed,
                                    );
                                    if success {
                                        guild.perf_successful_calls.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }

                            // Step 5: Success or decide whether to retry. The
                            // decision comes from the structured `outcome`
                            // captured while building the result — never from
                            // re-parsing the result's text (T981: substring
                            // sniffing over the serialized JSON let tool output
                            // containing "GUILD_TIMEOUT"/"disconnected" fake a
                            // timeout or a dead transport and re-run a call
                            // that had already succeeded).
                            match outcome {
                                AttemptOutcome::Success => {
                                    final_result = Some(Ok(call_result));
                                    break;
                                }
                                AttemptOutcome::TransportFailure => {
                                    // The child process died behind the kernel's back (external
                                    // kill, OOM, stdio closed): the proxy slot stays Some(dead),
                                    // is_running() keeps reporting true, and ensure_guild_running
                                    // fast-paths forever — every call hits "Transport disconnected".
                                    // The supervisor only respawns always_on guilds (supervisor.rs),
                                    // so for LAZY guilds this cleanup + retry is the only recovery
                                    // path. Lifecycle bug observed live 2026-09-13. U110
                                    // (2026-12-08): the old claim that this kill resets the T13
                                    // backoff has been false since D-110 — the guarded kill counts
                                    // the death (crash_count + 1) and arms a 2 s backoff; Step 1 of
                                    // the retry loop now waits that short window out (capped) so
                                    // this "next attempt respawns it fresh" promise actually holds.
                                    // Guarded kill: never fire while another caller is mid-call.
                                    tracing::warn!(
                                        "🛑 [Actor] Guild '{}' transport failure — killing dead proxy so the next attempt respawns it fresh",
                                        guild_name
                                    );
                                    {
                                        let mut reg = registry.write().await;
                                        match reg
                                            .kill_guild_after_transport_failure_matching(&guild_name, &proxy)
                                            .await
                                        {
                                            GuardedKill::Killed | GuardedKill::Missing => {}
                                            GuardedKill::InFlight => {
                                                tracing::warn!(
                                                    "⚠️ [Actor] Guild '{}' has a call in flight — kill skipped this attempt",
                                                    guild_name
                                                );
                                            }
                                            GuardedKill::Stale => tracing::warn!(
                                                "↩️ [Actor] Guild '{}' proxy ya reemplazado por otra tarea — NO se mata; el siguiente intento reusa el proxy fresco",
                                                guild_name
                                            ),
                                        }
                                    }
                                    attempt += 1;
                                    continue;
                                }
                                AttemptOutcome::TerminalError => {
                                    // Crash / business error — return immediately, no retry.
                                    tracing::warn!(
                                        "⚠️ [Actor] Guild '{}' tool call returned error on attempt {} — not retrying crash: {:?}",
                                        guild_name, attempt + 1, call_result
                                    );
                                    final_result = Some(Ok(call_result));
                                    break;
                                }
                                AttemptOutcome::Timeout => {
                                    // Timeout — kill+respawn and retry with more patience.
                                    // The kill itself happens in Step 1 of the next
                                    // iteration, also behind the in-flight guard.
                                    tracing::warn!(
                                        "⏳ [Actor] Guild '{}' timed out on attempt {}/{} ({}s) — respawning and retrying",
                                        guild_name, attempt + 1, timeouts_secs.len(), timeout_secs
                                    );
                                    final_result = Some(Ok(call_result));
                                    attempt += 1;
                                }
                            }
                        }

                        // bwc-d0fb0812: index guild outputs (if any) after the
                        // call resolved — observation only, never breaks the
                        // call path. Hashing runs off the async runtime; owned
                        // strings move into the closure so the borrows stay
                        // inside it.
                        if let Some(Ok(ref res)) = final_result {
                            let call_ended_unix = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let result_json = serde_json::to_string(res).unwrap_or_default();
                            let guild_owned = guild_name.clone();
                            let tool_owned = params.name.to_string();
                            let requested_owned = requested_by
                                .clone()
                                .unwrap_or_else(|| "unknown".to_string());
                            let success = !res.is_error.unwrap_or(false);
                            let store = crate::registry::outputs::OutputsStore::at_default_root();
                            // Detached on purpose: the response must not wait
                            // on hashing. Failure is logged inside index_call.
                            let _outputs_index_join = tokio::task::spawn_blocking(move || {
                                let record = crate::registry::outputs::CallRecord {
                                    guild: &guild_owned,
                                    tool: &tool_owned,
                                    requested_by: &requested_owned,
                                    success,
                                    started_unix: call_started_unix,
                                    ended_unix: call_ended_unix,
                                    result_json: &result_json,
                                    run_id_override: None,
                                };
                                store.index_call(&record);
                            });
                        }
                        let _ = resp.send(final_result.unwrap_or_else(|| Err(anyhow::anyhow!("Guild '{guild_name}' call failed after all retries"))));
                    });
                }
                RegistryMessage::StatusAll { resp } => {
                    let _ = resp.send(self.registry.read().await.status_all());
                }
                RegistryMessage::FindGuildForTool { tool_name, resp } => {
                    let result = self.registry.read().await.find_guild_for_tool(&tool_name).map(|s| s.to_string());
                    let _ = resp.send(result);
                }
                RegistryMessage::GetGuildStats { resp } => {
                    let reg = self.registry.read().await;
                    let total = reg.guilds.len();
                    let active = reg.guilds.values().filter(|g| g.is_running()).count();
                    let _ = resp.send((total, active));
                }
                RegistryMessage::ListGuilds { query, resp } => {
                    let query_lower = query.map(|q| q.to_lowercase());
                    let reg = self.registry.read().await;
                    let guilds: Vec<serde_json::Value> = reg.guilds.values()
                        .filter(|g| {
                            if let Some(ref q) = query_lower {
                                g.name.to_lowercase().contains(q)
                            } else {
                                true
                            }
                        })
                        .map(guild_summary_json)
                        .collect();
                    let _ = resp.send(guilds);
                }
                RegistryMessage::KillGuild { name, resp } => {
                    let mut reg = self.registry.write().await;
                    let result = if let Some(guild) = reg.guilds.get_mut(&name) {
                        guild.kill().await
                    } else {
                        Err(anyhow::anyhow!("Guild '{name}' not found"))
                    };
                    let _ = resp.send(result);
                }
                RegistryMessage::ReapIdle => {
                    self.registry.write().await.reap_idle_guilds().await;
                }
                RegistryMessage::ResetBackoff { name, resp } => {
                    let mut reg = self.registry.write().await;
                    let result = if let Some(guild) = reg.guilds.get_mut(&name) {
                        guild.crash_count = 0;
                        guild.last_crash_at = None;
                        guild.deaths.clear();
                        let _ = reg.save();
                        info!("🔄 [T13] Backoff reset for guild '{}'", name);
                        Ok(())
                    } else {
                        Err(anyhow::anyhow!("Guild '{name}' not found"))
                    };
                    let _ = resp.send(result);
                }
                RegistryMessage::Shutdown { resp } => {
                    info!("🛑 Registry Actor shutting down");
                    let _ = resp.send(());
                    break;
                }
                _ => {}
            }
        }
    }
}

#[derive(Clone)]
pub struct RegistryHandle {
    sender: mpsc::Sender<RegistryMessage>,
    /// Shared reference to the underlying GuildRegistry.
    /// Exposed via `arc()` for legacy callers (e.g. TylluanServer, NomadManager)
    /// that still use `registry.read().await` direct-access patterns.
    arc: Arc<RwLock<GuildRegistry>>,
}

impl RegistryHandle {
    pub fn new(sender: mpsc::Sender<RegistryMessage>, arc: Arc<RwLock<GuildRegistry>>) -> Self {
        Self { sender, arc }
    }

    /// Returns the shared Arc<RwLock<GuildRegistry>> for legacy direct-access.
    /// Prefer the actor methods (call_tool, ensure_running, etc.) over locking.
    pub fn arc(&self) -> Arc<RwLock<GuildRegistry>> {
        self.arc.clone()
    }

    pub async fn ensure_running(&self, name: &str) -> Result<()> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::EnsureRunning {
            name: name.to_string(),
            resp: resp_tx,
        }).await?;
        resp_rx.await?
    }

    pub async fn call_tool(&self, guild_name: &str, params: rmcp::model::CallToolRequestParams) -> Result<rmcp::model::CallToolResult> {
        self.call_tool_as(guild_name, params, None).await
    }

    /// call_tool attributed to `requested_by` in the outputs ledger
    /// (bwc-d0fb0812). `None` behaves exactly like the legacy call_tool.
    pub async fn call_tool_as(
        &self,
        guild_name: &str,
        mut params: rmcp::model::CallToolRequestParams,
        requested_by: Option<String>,
    ) -> Result<rmcp::model::CallToolResult> {
        // U-GUILD-RUTAS: sellar el veredicto de rutas AQUI, en la tarea
        // del llamante; dentro del actor los task-locals del principal
        // ya no existen y la llamada llegaria sin identidad al guild.
        crate::transport::http::auth::principal::sellar_veredicto_rutas_actual(&mut params)
            .await;
        tracing::info!(
            gen_ai.operation.name = "tool_call",
            gen_ai.request.model = %guild_name,
            tool_name = %params.arguments.as_ref().and_then(|a| a.get("name")).and_then(|v| v.as_str()).unwrap_or("unknown"),
            "Guild tool call dispatch"
        );
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::CallTool {
            guild_name: guild_name.to_string(),
            params,
            requested_by,
            resp: resp_tx,
        }).await?;
        resp_rx.await?
    }

    pub async fn status_all(&self) -> Result<Vec<GuildStatus>> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::StatusAll { resp: resp_tx }).await?;
        Ok(resp_rx.await?)
    }

    pub async fn find_guild_for_tool(&self, tool_name: &str) -> Result<Option<String>> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::FindGuildForTool {
            tool_name: tool_name.to_string(),
            resp: resp_tx,
        }).await?;
        Ok(resp_rx.await?)
    }

    pub async fn guild_stats(&self) -> Result<(usize, usize)> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::GetGuildStats { resp: resp_tx }).await?;
        Ok(resp_rx.await?)
    }

    pub async fn list_guilds(&self, query: Option<String>) -> Result<Vec<serde_json::Value>> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::ListGuilds { query, resp: resp_tx }).await?;
        Ok(resp_rx.await?)
    }

    pub async fn kill_guild(&self, name: &str) -> Result<()> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::KillGuild { name: name.to_string(), resp: resp_tx }).await?;
        resp_rx.await?
    }

    pub async fn reap_idle(&self) {
        let _ = self.sender.send(RegistryMessage::ReapIdle).await;
    }

    pub async fn register(&self, name: &str, module_path: &str, always_on: bool, timeout_ms: Option<u64>) {
        let (resp_tx, _resp_rx) = oneshot::channel();
        let _ = self.sender.send(RegistryMessage::Register {
            name: name.to_string(),
            module_path: module_path.to_string(),
            always_on,
            timeout_ms,
            resp: resp_tx,
        }).await;
    }

    pub async fn reset_backoff(&self, name: &str) -> Result<()> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.sender.send(RegistryMessage::ResetBackoff {
            name: name.to_string(),
            resp: resp_tx,
        }).await?;
        resp_rx.await?
    }

    pub async fn guild_call_stats(&self) -> Result<Vec<GuildCallStats>> {
        let arc = self.arc();
        let registry = arc.read().await;
        Ok(registry.guilds.values().map(|g| {
            let perf_total = g.perf_total_latency_ms.load(Ordering::Relaxed);
            let perf_success = g.perf_successful_calls.load(Ordering::Relaxed);
            let total = perf_success + (g.total_calls.saturating_sub(perf_success));
            let avg = if total > 0 {
                perf_total as f64 / total as f64
            } else { 0.0 };
            let success_rate = if total > 0 {
                perf_success as f64 / total as f64
            } else { 0.0 };
            GuildCallStats {
                guild_name: g.name.clone(),
                total_calls: total,
                successful_calls: perf_success,
                avg_latency_ms: avg,
                last_call_unix: g.perf_last_call_unix.load(Ordering::Relaxed),
                success_rate,
            }
        }).collect())
    }

    pub async fn compute_health_scores(&self) -> std::collections::HashMap<String, f64> {
        match self.guild_call_stats().await {
            Ok(stats) => stats.iter().map(|s| {
                let health = if s.total_calls == 0 {
                    0.7
                } else {
                    (s.successful_calls as f64 + 1.0) / (s.total_calls as f64 + 2.0)
                };
                (s.guild_name.clone(), health)
            }).collect(),
            Err(_) => std::collections::HashMap::new(),
        }
    }
}

/// D212: JSON de un guild tal y como lo sirve `/api/v1/guilds`.
///
/// Extraído a función para poder fijarlo: el cableado `crash_backoff <-
/// in_crash_backoff()` no lo cubría ningún test (Hermes, T4652: borrar la clave o
/// devolver siempre `false` dejaba los 3 tests de readiness en verde).
pub fn guild_summary_json(g: &GuildProcess) -> serde_json::Value {
    serde_json::json!({
        "name": g.name,
        "description": g.description(),
        "always_on": g.always_on,
        "tool_count": g.tools.len(),
        "running": g.is_running(),
        // D212: un guild en backoff T13 no está "caído sin más";
        // /health lo cuenta para decidir `degraded`.
        "crash_backoff": g.in_crash_backoff(),
        // U55 (T6646): el texto del error SOLO vive en esta ruta autenticada
        // (ya redactado por set_last_error); /health solo lleva el reason_code.
        "down_reason": g.down_reason,
        "last_error": g.last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::{classify_err, classify_ok, guild_summary_json, is_transport_failure, AttemptOutcome};

    /// U110: la decisión de espera del retry loop, fijada como función pura.
    /// Guardián de mutación: quitar el filtro del tope y la ventana larga
    /// (8 s) pasaría a `Some(8)` — el loop se congelaría contra el espaciado
    /// D-110; quitar el gate del string y un error de spawn esperaría 2 s
    /// reintentando un spawn que ya falló.
    #[test]
    fn u110_retry_backoff_wait_only_short_t13_bails() {
        use anyhow::anyhow;
        let bail = anyhow!("Guild 'websearch' is in crash backoff (1/5 failures). Retry in 2s.");
        // Bail de backoff dentro del tope (primera muerte, 2 s): esperar.
        assert_eq!(super::u110_retry_backoff_wait(Some(&bail), Some(2)), Some(2));
        // Bail de backoff fuera del tope (segunda muerte+): espaciado D-110.
        assert_eq!(super::u110_retry_backoff_wait(Some(&bail), Some(8)), None);
        // Otro error (spawn fallido): no esperar — el intento sigue su curso.
        let spawn_err = anyhow!("spawn failed");
        assert_eq!(super::u110_retry_backoff_wait(Some(&spawn_err), Some(2)), None);
        // Éxito: nada que esperar.
        assert_eq!(super::u110_retry_backoff_wait(None, Some(2)), None);
        // Ventana ya vencida: nada que esperar.
        assert_eq!(super::u110_retry_backoff_wait(Some(&bail), None), None);
    }
    use rmcp::model::{CallToolResult, ContentBlock};

    #[test]
    fn transport_failure_detection() {
        // Real error shape from the live 2026-09-13 incident: the proxy of a
        // guild killed externally, dispatch hits "Transport disconnected".
        assert!(is_transport_failure(
            "GUILD_ERROR|coloquio|Transport(Custom { kind: Other, error: \"disconnected\" })"
        ));
        assert!(is_transport_failure("GUILD_ERROR|bash|Transport disconnected"));
        // Business errors from the guild's tool must NOT trigger respawn.
        assert!(!is_transport_failure(
            "GUILD_ERROR|coordinator|requires argument(s): task"
        ));
        // Timeouts are handled by a different branch.
        assert!(!is_transport_failure("GUILD_TIMEOUT|coloquio|30s"));
    }

    /// **D de Hermes (T4652)**: el cableado `crash_backoff` no lo cubría ningún test.
    /// Mutación: quitar la clave del JSON (o hacer `in_crash_backoff()` siempre `false`)
    /// dejaba los tests de readiness en verde.
    #[test]
    fn d212_guilds_json_expone_crash_backoff() {
        use crate::registry::guild_process::{GuildLauncher, GuildProcess};

        let launcher = GuildLauncher::Python { module_path: "test.module".to_string() };
        let mut guild = GuildProcess::new("test", launcher, false, None, 3);

        let json = guild_summary_json(&guild);
        assert_eq!(json["crash_backoff"], serde_json::json!(false), "sin crashes no hay backoff");

        guild.crash_count = 1;
        guild.last_crash_at = Some(std::time::Instant::now());
        let json = guild_summary_json(&guild);
        assert_eq!(
            json["crash_backoff"],
            serde_json::json!(true),
            "/api/v1/guilds tiene que exponer el backoff: /health lo lee para decidir `degraded`"
        );
    }

    #[test]
    fn classification_ignores_marker_substrings_in_tool_output() {
        // T981 regression: the retry loop used to re-parse the serialized
        // result for "GUILD_TIMEOUT"/"disconnected" — a successful tool output
        // containing those literals was classified as a timeout, killing and
        // re-running a call that had actually succeeded (double side effects).
        let echo = CallToolResult::success(vec![ContentBlock::text("GUILD_TIMEOUT|bash|30s — peer disconnected")]);
        assert_eq!(classify_ok(&echo), AttemptOutcome::Success);

        // A genuine tool error stays terminal even if its text mentions the
        // transport — only proxy-level errors describe the transport.
        let business = CallToolResult::error(vec![ContentBlock::text(
                "GUILD_ERROR|bash|Transport probe ok, but requires argument(s): task",
            )]);
        assert_eq!(classify_ok(&business), AttemptOutcome::TerminalError);
    }

    #[test]
    fn classification_scopes_transport_check_to_proxy_error_text() {
        assert_eq!(
            classify_err("Transport(Custom { kind: Other, error: \"disconnected\" })"),
            AttemptOutcome::TransportFailure
        );
        assert_eq!(
            classify_err("requires argument(s): task"),
            AttemptOutcome::TerminalError
        );
    }
}
