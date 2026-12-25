//! M31-P6: Background job execution for long-running guild calls.
//!
//! Two prefix handlers for tylluan_do:
//!   `@bg:<intent>` — enqueue a guild call as a background job, return job ID immediately
//!   `@job:<id>`    — check status of a previously submitted background job
//!
//! A background worker (spawned from main.rs) polls the JobQueue, pre-resolves guild+tool+args
//! from the original intent context, executes the guild call, stores results in SilvaDB as
//! `job_result` nodes, and emits `guild_job_complete` SSE events.
//!
//! Architecture:
//!   User → @bg:analyze codebase → handler_do → resolve guild+tool → enqueue JobQueue → return job ID
//!   Worker loop → claim_next → guild.call_tool_readonly() → store in SilvaDB → notify SSE

use rmcp::{ErrorData as McpError, model::*};
use rmcp::model::CallToolRequestParams;
use std::sync::Arc;

use super::TylluanServer;
use crate::memory::jobs::JobQueue;
use crate::registry::guild_process::GuildRegistry;
use crate::registry::proxy::error_result;

/// Task type constant for the JobQueue.
pub const BG_TASK_TYPE: &str = "bg_guild_call";

/// State passed to the background worker for making guild calls.
/// Holds all the Arc references the worker needs without requiring a full TylluanServer.
#[derive(Clone)]
pub struct BackgroundWorkerState {
    pub registry: Arc<tokio::sync::RwLock<GuildRegistry>>,
    pub silva: Arc<crate::memory::silva::SilvaDB>,
    pub jobs: Arc<JobQueue>,
    pub notifier: Option<tokio::sync::broadcast::Sender<serde_json::Value>>,
}

impl BackgroundWorkerState {
    pub fn from_server(server: &TylluanServer) -> Option<Self> {
        let jobs = server.jobs.as_ref()?.clone();
        Some(Self {
            registry: server.registry.clone(),
            silva: server.silva.clone(),
            jobs,
            notifier: server.notifier.clone(),
        })
    }
}

/// Handle `@bg:<intent>` — enqueue a guild call as a background job.
///
/// Resolves guild+tool right here (like handle_tylluan_do does), stores
/// the pre-resolved params in the job payload so the background worker
/// doesn't need the matcher.
pub async fn handle_bg_prefix(
    server: &TylluanServer,
    intent: &str,
    agent_id: &Option<String>,
) -> Option<Result<CallToolResult, McpError>> {
    let trimmed = intent.trim();
    if !(trimmed.starts_with("@bg:") || trimmed.starts_with("@background:")) {
        return None;
    }

    // A-03/A-04: la clase mínima se comprueba ANTES que la
    // disponibilidad de la cola y que el parseo: un guest no debe
    // aprender si JobQueue está inicializada ni resolver guilds.
    // La ACL fina por guild/tool sigue abajo, tras resolver.
    let principal = crate::transport::http::auth::Principal::capture();
    {
        use crate::transport::http::auth::decide::{decide, CanonicalRequest, Surface};
        use crate::transport::http::auth::principal::load_acl;
        let acl = load_acl().await;
        if !decide(
            &CanonicalRequest::new(principal.clone(), Surface::do_prefix("bg", false), None),
            &acl,
        )
        .allowed()
        {
            return Some(Ok(error_result(&format!(
                "ACCESS_DENIED: role '{}' may not enqueue background jobs via @bg: (requires agent-read or operator class)",
                principal.role.as_deref().unwrap_or("guest")
            ))));
        }
    }

    let actual_intent = trimmed.split_once(':')
        .map(|(_, rest)| rest.trim())
        .unwrap_or("")
        .to_string();

    if actual_intent.is_empty() {
        return Some(Ok(error_result(
            "@bg:<intent> requires a non-empty intent. Usage: @bg:analyze the system"
        )));
    }

    let jobs = match &server.jobs {
        Some(j) => j.clone(),
        None => return Some(Ok(error_result(
            "Background jobs are not available (JobQueue not initialized)."
        ))),
    };

    // Pre-resolve guild name right here (same logic as handle_tylluan_do)
    let routing_intent = crate::transport::server::intent_enhancer::strip_ctx_prefix(&actual_intent);
    let guild_name = match crate::transport::server::handler_do::routing::resolve_guild_name(
        server, routing_intent, None, agent_id.as_deref()
    ).await {
        Ok((name, _trace)) => name,
        Err(e) => {
            let err_text = e.content.iter()
                .filter_map(|c| c.as_text())
                .map(|t| t.text.clone())
                .collect::<String>();
            return Some(Ok(error_result(&format!(
                "Failed to resolve guild for '@bg:{actual_intent}': {err_text}"
            ))));
        }
    };

    // Build tool_name (same pattern as handle_tylluan_do)
    let tool_name = {
        let reg = server.registry.read().await;
        reg.guilds.get(&guild_name).and_then(|guild| {
            use crate::router::matcher::{tokenize, keyword_score};
            let tokens = tokenize(&actual_intent);
            guild.tools.iter()
                .max_by(|a, b| {
                    let sa = keyword_score(&tokens, a.description.as_deref().unwrap_or_default(), a.name.as_ref());
                    let sb = keyword_score(&tokens, b.description.as_deref().unwrap_or_default(), b.name.as_ref());
                    sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|t| t.name.to_string())
        }).unwrap_or_default()
    };

    // A-03: encolar exige la misma autorización que ejecutar ahora.
    // Antes @bg: encolaba cualquier guild sin ACL y el worker la
    // ejecutaba fuera de contexto como interno.
    let effective_agent = principal.effective_agent_id(agent_id.as_deref());
    {
        use crate::transport::http::auth::principal::{guild_intent_allowed, load_acl};
        let acl = load_acl().await;
        if !principal.is_present()
            || guild_intent_allowed(&principal, &guild_name, &tool_name, &effective_agent, &acl).is_err()
        {
            return Some(Ok(error_result(&format!(
                "ACCESS_DENIED: role '{}' may not enqueue '{tool_name}' on guild '{guild_name}' via @bg:",
                principal.role.as_deref().unwrap_or("guest")
            ))));
        }
    }

    let tool_args = serde_json::json!({
        "command": actual_intent,
        "intent": actual_intent,
        "query": actual_intent,
        "text": actual_intent,
        "content": actual_intent,
        "prompt": actual_intent,
        "message": actual_intent,
        "input": actual_intent,
        "timeout_secs": 3600,
    });

    // Oleada 5-C (modo menor): encolar lo peligroso para ejecutarlo
    // luego sin nadie mirando es ejecucion directa diferida: plan
    // pendiente del operador en su lugar. Lo seguro encola igual.
    if crate::security::minor_mode::enabled() && principal.defense_gate_applies() {
        use crate::transport::http::auth::decide::{
            decide_with_minor, CanonicalRequest, Decision, MinorGate, Surface,
        };
        use crate::transport::http::auth::principal::load_acl;
        let risk = server.check_tool_risk(&tool_name).await;
        let risk_high = risk == crate::registry::tools::RiskLevel::High;
        let risk_medium = risk == crate::registry::tools::RiskLevel::Medium;
        let sandbox = crate::security::minor_mode::sandbox_strict_real(
            &server.registry, &guild_name,
        )
        .await;
        let acl = load_acl().await;
        let decision = decide_with_minor(
            &CanonicalRequest::new(
                principal.clone(),
                Surface::guild_tool(&guild_name, &tool_name, false),
                None,
            ),
            &acl,
            MinorGate { enabled: true, sandbox_strict_real: sandbox, risk_high, risk_medium },
        );
        if let Decision::RequireApproval(reason) = decision {
            return Some(Ok(match crate::security::minor_mode::store_approval_plan(
                &guild_name,
                &tool_name,
                &tool_args,
                &effective_agent,
                &actual_intent,
                principal.principal_key.as_deref(),
            )
            .await
            {
                Some((plan_id, hash)) => CallToolResult::success(vec![ContentBlock::text(
                    serde_json::json!({
                        "status": "approval_required",
                        "modo_menor": true,
                        "plan_id": plan_id,
                        "content_hash": hash,
                        "guild": guild_name,
                        "tool": tool_name,
                        "message": crate::security::minor_mode::approval_message(
                            &guild_name, &tool_name, reason, &plan_id, &hash),
                    })
                    .to_string(),
                )]),
                None => error_result("plan_id collision: plan not stored, retry"),
            }));
        }
    }

    let payload = serde_json::json!({
        "intent": actual_intent,
        "agent_id": effective_agent,
        "guild_name": guild_name,
        "tool_name": tool_name,
        "tool_args": tool_args,
        // A-03: la credencial viaja con el job; el worker revalida
        // contra la ACL actual y ejecuta bajo este principal.
        "_principal": principal.to_parts(),
        "_owner_principal": principal.principal_key,
        "_owner_agent": effective_agent,
    });

    let job_id = match jobs.enqueue(BG_TASK_TYPE, &payload) {
        Ok(id) => id,
        Err(e) => return Some(Ok(error_result(&format!("Failed to enqueue job: {e}")))),
    };

    let short_id = job_id.split(':').next_back().unwrap_or(&job_id).to_string();

    // Emit notification that a background job was queued
    server.notify("guild_job_queued", serde_json::json!({
        "job_id": job_id,
        "guild": guild_name,
        "intent": actual_intent,
        "agent_id": effective_agent,
        "ts": chrono::Utc::now().timestamp_millis()
    }));

    Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "⏳ Background job started: {job_id}\n\
             Guild: {guild_name}\n\
             Intent: {actual_intent}\n\
             Check status: tylluan_do(intent='@job:{short_id}')"
        ))])))
}

/// Handle `@job:<id>` — check status of a background job.
///
/// Looks up the job in SilvaDB (completed results) or returns pending status.
pub async fn handle_job_status(
    server: &TylluanServer,
    intent: &str,
) -> Option<Result<CallToolResult, McpError>> {
    let trimmed = intent.trim();
    if !trimmed.starts_with("@job:") && !trimmed.starts_with("job:") {
        return None;
    }

    let query = trimmed.split_once(':')
        .map(|(_, rest)| rest.trim())
        .unwrap_or("")
        .to_string();

    if query.is_empty() {
        return Some(Ok(error_result(
            "@job:<id> requires a job ID. Usage: @job:<uuid_or_short_id>"
        )));
    }

    // A-03/A-10: el resultado es de su propietario (credencial) o del
    // operador. Job legado sin propietario: solo operador.
    let principal = crate::transport::http::auth::Principal::capture();
    {
        use crate::transport::http::auth::decide::{decide, CanonicalRequest, Surface};
        use crate::transport::http::auth::principal::load_acl;
        let acl = load_acl().await;
        if !decide(
            &CanonicalRequest::new(principal.clone(), Surface::do_prefix("job", false), None),
            &acl,
        )
        .allowed()
        {
            return Some(Ok(error_result(
                "ACCESS_DENIED: @job: requires agent-read (reader+) or operator class",
            )));
        }
    }
    let job_visible = |node: &crate::memory::silva::GraphNode| -> bool {
        if principal.is_operator() {
            return true;
        }
        let meta: serde_json::Value =
            serde_json::from_str(&node.metadata).unwrap_or_default();
        let owner_principal = meta.get("_owner_principal").and_then(|v| v.as_str());
        if owner_principal.is_some() {
            return owner_principal == principal.principal_key.as_deref();
        }
        let owner_agent = meta
            .get("_owner_agent")
            .or_else(|| meta.get("agent_id"))
            .and_then(|v| v.as_str());
        owner_agent.is_some_and(|owner| principal.owns_agent_resource(owner))
    };

    // Try SilvaDB for completed job results (full job ID)
    let full_id = format!("job:{query}");
    if let Ok(Some(node)) = server.silva.get_node(&full_id).await {
        if !job_visible(&node) {
            return Some(Ok(error_result(
                "ACCESS_DENIED: this job belongs to another agent",
            )));
        }
        return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Job '{}' completed:\n{}",
                query, node.content
            ))])));
    }

    // Try with bg_guild_call prefix (job:bg_guild_call:<short_id>)
    let alt_id = format!("job:bg_guild_call:{query}");
    if let Ok(Some(node)) = server.silva.get_node(&alt_id).await {
        if !job_visible(&node) {
            return Some(Ok(error_result(
                "ACCESS_DENIED: this job belongs to another agent",
            )));
        }
        return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Job '{}' completed:\n{}",
                query, node.content
            ))])));
    }

    // Not in SilvaDB — still pending or not found
    Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Job '{query}' has not completed yet. It may still be running or the ID is invalid."
        ))])))
}

/// Spawn the background worker that processes queued guild calls.
///
/// Runs as a tokio task, polled every 2 seconds. Processes one job at a time.
/// Stores completed results in SilvaDB and emits `guild_job_complete` SSE events.
pub fn spawn_background_worker(state: BackgroundWorkerState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        let _ = state.jobs.resume_pending();
        tracing::info!("Background worker started for task type: {BG_TASK_TYPE}");
        loop {
            interval.tick().await;
            let job = match state.jobs.claim_next(BG_TASK_TYPE) {
                Ok(Some(j)) => j,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!("Background worker: claim_next failed: {e}");
                    continue;
                }
            };

            tracing::info!("Background worker processing job: {}", job.id);

            let payload: serde_json::Value = match serde_json::from_str(&job.payload) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("Background worker: invalid payload for job {}: {e}", job.id);
                    let _ = state.jobs.mark_failed(&job.id);
                    continue;
                }
            };

            let job_intent = payload.get("intent").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let guild_name = payload.get("guild_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let tool_name = payload.get("tool_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let tool_args = payload.get("tool_args").and_then(|v| v.as_object()).cloned().unwrap_or_default();
            let agent_id = payload.get("agent_id").and_then(|v| v.as_str()).map(|s| s.to_string());

            let short_id = job.id.split(':').next_back().unwrap_or(&job.id).to_string();
            let t0 = std::time::Instant::now();

            if guild_name.is_empty() || tool_name.is_empty() {
                let err_content = format!(
                    "Job {short_id} failed: could not resolve guild or tool for intent '{job_intent}'."
                );
                let meta = serde_json::json!({
                    "job_id": job.id, "intent": job_intent, "status": "failed",
                    "error": "no_guild_or_tool",
                    "_owner_principal": payload.get("_owner_principal").cloned(),
                    "_owner_agent": payload.get("_owner_agent").cloned(),
                    "completed_at": chrono::Utc::now().to_rfc3339(),
                });
                let _ = state.silva.upsert_node(
                    &format!("job:bg_guild_call:{short_id}"), "job_result", &err_content, &meta.to_string(),
                ).await;
                let _ = state.jobs.mark_failed(&job.id);
                emit_job_complete(&state.notifier, &job.id, &guild_name, "failed", &err_content);
                continue;
            }

            // A-03: revalidar contra la ACL ACTUAL con el principal
            // persistido. Job legado sin principal: no se ejecuta
            // (antes corría como interno sin ACL).
            let principal = payload
                .get("_principal")
                .map(crate::transport::http::auth::Principal::from_parts)
                .unwrap_or_else(|| crate::transport::http::auth::Principal {
                    role: None,
                    auth_kind: None,
                    bound_agent_id: None,
                    principal_key: None,
                    context: None,
                });
            let owner_principal = payload
                .get("_owner_principal")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let owner_agent = payload
                .get("_owner_agent")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            {
                use crate::transport::http::auth::principal::{
                    guild_intent_allowed, load_acl,
                };
                let acl = load_acl().await;
                let effective = principal.effective_agent_id(agent_id.as_deref());
                if !principal.is_present()
                    || guild_intent_allowed(
                        &principal,
                        &guild_name,
                        &tool_name,
                        &effective,
                        &acl,
                    )
                    .is_err()
                {
                    let err_content = format!(
                        "Job {short_id} denied: the enqueuing credential no longer has access to '{tool_name}' on guild '{guild_name}'."
                    );
                    let meta = serde_json::json!({
                        "job_id": job.id, "intent": job_intent, "status": "failed",
                        "error": "access_denied", "agent_id": agent_id,
                        "_owner_principal": owner_principal,
                        "_owner_agent": owner_agent,
                        "completed_at": chrono::Utc::now().to_rfc3339(),
                    });
                    let _ = state.silva.upsert_node(
                        &format!("job:bg_guild_call:{short_id}"), "job_result", &err_content, &meta.to_string(),
                    ).await;
                    let _ = state.jobs.mark_failed(&job.id);
                    emit_job_complete(&state.notifier, &job.id, &guild_name, "failed", &err_content);
                    continue;
                }
            }

            // Oleada 5-C: el modo menor pudo encenderse tras encolar.
            // El worker re-juzga antes de ejecutar: peligroso sin
            // sandbox estricto real -> plan del operador, no ejecucion.
            if crate::security::minor_mode::enabled() && principal.defense_gate_applies() {
                let sandbox = crate::security::minor_mode::sandbox_strict_real(
                    &state.registry, &guild_name,
                )
                .await;
                let metadata_risk = crate::registry::tools::TOOL_METADATA
                    .get(&tool_name)
                    .map(|m| &m.risk_level);
                let risk_high =
                    metadata_risk == Some(&crate::registry::tools::RiskLevel::High);
                let risk_medium =
                    metadata_risk == Some(&crate::registry::tools::RiskLevel::Medium);
                if let Some(reason) = crate::security::minor_mode::guild_tool_danger(
                    &guild_name, &tool_name, risk_high, risk_medium,
                )
                .filter(|_| !sandbox)
                {
                    let args_value = serde_json::Value::Object(tool_args.clone());
                    let agent = agent_id.as_deref().unwrap_or("anonymous");
                    let text = match crate::security::minor_mode::store_approval_plan(
                        &guild_name,
                        &tool_name,
                        &args_value,
                        agent,
                        &job_intent,
                        principal.principal_key.as_deref(),
                    )
                    .await
                    {
                        Some((plan_id, hash)) => crate::security::minor_mode::approval_message(
                            &guild_name, &tool_name, reason, &plan_id, &hash,
                        ),
                        None => "plan_id collision: plan not stored, retry".to_string(),
                    };
                    let meta = serde_json::json!({
                        "job_id": job.id, "intent": job_intent,
                        "status": "approval_required", "modo_menor": true,
                        "_owner_principal": owner_principal,
                        "_owner_agent": owner_agent,
                        "completed_at": chrono::Utc::now().to_rfc3339(),
                    });
                    let _ = state.silva.upsert_node(
                        &format!("job:bg_guild_call:{short_id}"), "job_result", &text, &meta.to_string(),
                    ).await;
                    let _ = state.jobs.mark_done(&job.id);
                    emit_job_complete(&state.notifier, &job.id, &guild_name, "approval_required", &text);
                    continue;
                }
            }

            let mut tool_args = tool_args;
            if !principal.is_operator() {
                let effective = principal.effective_agent_id(agent_id.as_deref());
                crate::transport::http::auth::principal::force_identity_fields(
                    &mut tool_args,
                    &effective,
                );
            }
            let call_params = CallToolRequestParams::new(tool_name.clone()).with_arguments(tool_args);

            let effective_timeout = crate::transport::server::handler_do::guild_effective_timeout(&guild_name, false);
            let call_timeout_ms = effective_timeout + 10_000;

            let result: CallToolResult = match tokio::time::timeout(
                std::time::Duration::from_millis(call_timeout_ms),
                principal.scope(async {
                    let reg = state.registry.read().await;
                    if let Some(guild) = reg.guilds.get(&guild_name) {
                        guild.call_tool_readonly(call_params).await
                    } else {
                        CallToolResult::error(vec![ContentBlock::text(
                                format!("Guild '{guild_name}' not found or not running.")
                            )])
                    }
                })
            ).await {
                Ok(res) => res,
                Err(_) => CallToolResult::error(vec![ContentBlock::text(format!(
                        "Guild '{guild_name}' timed out after {call_timeout_ms}ms."
                    ))]),
            };

            let latency_ms = t0.elapsed().as_millis() as u64;
            let is_success = result.is_error != Some(true);

            let result_text = result.content.iter()
                .filter_map(|c| c.as_text())
                .map(|t| t.text.clone())
                .collect::<Vec<_>>()
                .join("\n");

            let status_str = if is_success { "completed" } else { "failed" };
            let aid_display = agent_id.as_deref().unwrap_or("anonymous");
            let content = format!(
                "Job {short_id} ({status_str})\n\
                 Guild: {guild_name}\n\
                 Tool: {tool_name}\n\
                 Intent: {job_intent}\n\
                 Agent: {aid_display}\n\
                 Latency: {latency_ms}ms\n\n{result_text}"
            );

            let meta = serde_json::json!({
                "job_id": job.id,
                "intent": job_intent,
                "guild": guild_name,
                "tool": tool_name,
                "agent_id": agent_id,
                "_owner_principal": owner_principal,
                "_owner_agent": owner_agent,
                "status": status_str,
                "latency_ms": latency_ms,
                "completed_at": chrono::Utc::now().to_rfc3339(),
            });

            let _ = state.silva.upsert_node(
                &format!("job:bg_guild_call:{short_id}"),
                "job_result",
                &content,
                &meta.to_string(),
            ).await;

            if is_success {
                let _ = state.jobs.mark_done(&job.id);
            } else {
                let _ = state.jobs.mark_failed(&job.id);
            }

            emit_job_complete(&state.notifier, &job.id, &guild_name, status_str, &result_text);
            tracing::info!("Background worker {status_str} job {} ({latency_ms}ms)", job.id);
        }
    });
}

fn emit_job_complete(
    notifier: &Option<tokio::sync::broadcast::Sender<serde_json::Value>>,
    job_id: &str,
    guild: &str,
    status: &str,
    summary: &str,
) {
    if let Some(tx) = notifier {
        let _ = tx.send(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "guild_job_complete",
            "params": {
                "job_id": job_id,
                "guild": guild,
                "status": status,
                "summary": summary.chars().take(200).collect::<String>(),
                "ts": chrono::Utc::now().timestamp_millis()
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::silva::SilvaDB;
    use std::path::Path;

    async fn test_server() -> TylluanServer {
        let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
        let jobs = Arc::new(JobQueue::open(Path::new(":memory:")).unwrap());
        let mut server = crate::transport::server::handler_do::base_test_server(silva.clone()).await;
        server.set_jobs(jobs);
        server
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_bg_prefix_enqueues_job() {
        let server = test_server().await;
        let result = crate::transport::http::auth::Principal::internal().scope(handle_bg_prefix(&server, "@bg:analyze the system", &None)).await;
        assert!(result.is_some());
        let r = result.unwrap().unwrap();
        assert_eq!(r.is_error, Some(false));
        let text = r.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect::<String>();
        assert!(text.contains("job:"), "response should mention job ID");
        assert!(text.contains("analyze the system"));

        let jobs = server.jobs.as_ref().unwrap();
        let count = jobs.pending_count().unwrap();
        assert_eq!(count, 1, "should have 1 pending job");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_bg_empty_intent_returns_error() {
        let server = test_server().await;
        let result = crate::transport::http::auth::Principal::internal().scope(handle_bg_prefix(&server, "@bg:", &None)).await;
        assert!(result.is_some());
        let r = result.unwrap().unwrap();
        assert_eq!(r.is_error, Some(true));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_bg_non_matching_returns_none() {
        let server = test_server().await;
        let result = handle_bg_prefix(&server, "list files", &None).await;
        assert!(result.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_job_status_nonexistent() {
        let server = test_server().await;
        let result = crate::transport::http::auth::Principal::internal().scope(handle_job_status(&server, "@job:nonexistent")).await;
        assert!(result.is_some());
        let r = result.unwrap().unwrap();
        let text = r.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect::<String>();
        assert!(!text.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_job_status_completed_in_silva() {
        let server = test_server().await;
        let meta = serde_json::json!({
            "job_id": "job:bg_guild_call:test123",
            "status": "completed"
        }).to_string();
        server.silva.upsert_node("job:bg_guild_call:test123", "job_result", "Analysis complete.", &meta).await.unwrap();

        let result = crate::transport::http::auth::Principal::internal().scope(handle_job_status(&server, "@job:bg_guild_call:test123")).await;
        assert!(result.is_some());
        let r = result.unwrap().unwrap();
        assert_eq!(r.is_error, Some(false));
        let text = r.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect::<String>();
        assert!(text.contains("Analysis complete"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_job_status_completed_with_short_id() {
        let server = test_server().await;
        let meta = serde_json::json!({
            "job_id": "job:bg_guild_call:abc123",
            "status": "completed"
        }).to_string();
        server.silva.upsert_node("job:bg_guild_call:abc123", "job_result", "Short ID lookup works.", &meta).await.unwrap();

        let result = crate::transport::http::auth::Principal::internal().scope(handle_job_status(&server, "@job:abc123")).await;
        assert!(result.is_some());
        let r = result.unwrap().unwrap();
        assert_eq!(r.is_error, Some(false));
        let text = r.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect::<String>();
        assert!(text.contains("Short ID lookup works"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_job_status_non_matching_returns_none() {
        let server = test_server().await;
        let result = handle_job_status(&server, "list files").await;
        assert!(result.is_none());
    }

    /// A-03: guest no encola; job ajeno no se lee.
    #[tokio::test(flavor = "multi_thread")]
    async fn a03_guest_no_encola_y_job_ajeno_no_se_lee() {
        use crate::transport::http::auth::{AclAuthKind, AclContext, Principal};
        let server = test_server().await;
        let guest = Principal {
            role: Some("guest".to_string()),
            auth_kind: Some(AclAuthKind::AgentToken),
            bound_agent_id: None,
            principal_key: Some("token:guest-bg".to_string()),
            context: Some(AclContext::HttpAuthenticated { role: "guest".to_string() }),
        };
        let result = guest
            .scope(handle_bg_prefix(&server, "@bg:analyze the system", &None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(server.jobs.as_ref().unwrap().pending_count().unwrap(), 0);

        let meta = serde_json::json!({
            "job_id": "job:bg_guild_call:ajeno1",
            "status": "completed",
            "_owner_principal": "token:dueno",
            "_owner_agent": "dueno",
        }).to_string();
        server.silva.upsert_node("job:bg_guild_call:ajeno1", "job_result", "secreto", &meta).await.unwrap();
        let reader = Principal {
            role: Some("reader".to_string()),
            auth_kind: Some(AclAuthKind::AgentToken),
            bound_agent_id: Some("otro".to_string()),
            principal_key: Some("token:otro".to_string()),
            context: Some(AclContext::HttpAuthenticated { role: "reader".to_string() }),
        };
        let result = reader
            .scope(handle_job_status(&server, "@job:ajeno1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let text = result.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect::<String>();
        assert!(!text.contains("secreto"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_background_worker_state_from_server() {
        let server = test_server().await;
        let state = BackgroundWorkerState::from_server(&server);
        assert!(state.is_some());
    }
}
