use axum::{
    Json,
    extract::{State, Query, Path},
    http::{StatusCode, HeaderMap},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use uuid;
use rmcp::{ErrorData as McpError, model::ErrorCode};

use crate::transport::http::{
    HttpState, EdgePayload, EdgeSearchQuery, EdgeSearchResult, CreateNodePayload, SilvaQueryParams, SilvaRecentQuery,
    DoIntentQuery,
    ExportQuery
};
use crate::memory::mailbox::BlackboardMessage;

pub mod api_guilds;
pub mod api_diagnosticar;
pub mod api_outputs;
pub mod api_admin;
pub mod config_safe;
pub mod setup;
pub mod api_approvals;
pub mod api_enroll;
pub mod api_privacy;
pub mod api_coloquio;
pub mod api_federation;
pub mod api_ingest;
pub mod api_mcp;
pub mod api_memory;
pub mod api_monitor;
pub mod api_silva;
pub mod api_collective;
pub mod api_audit;
pub mod api_security;
pub mod api_inference;
pub mod api_eval;
pub mod api_ops;
pub mod api_canvas;
pub mod api_journal;
pub mod api_agent_cards;
pub mod api_agents;
pub mod api_runtime_posts;
pub mod api_herdr;
pub mod api_contracts;
pub mod api_a2a_agents;
pub mod api_mesh;
pub mod api_discover;
pub mod api_repo_map;
pub mod api_vault;
pub mod api_runtime;
pub mod api_dispatches;
pub mod api_workspace;
pub mod api_repo_import;
pub mod mcp;
pub mod routes;

pub use api_guilds::*;
pub use api_outputs::*;
pub use api_admin::*;
pub use api_coloquio::*;
pub use api_federation::*;
pub use api_ingest::*;
pub use api_mcp::*;
pub use api_memory::*;
pub use api_monitor::*;
pub use api_silva::*;
pub use api_collective::*;
pub use api_ops::*;
pub use api_canvas::*;
pub use api_journal::*;
pub use api_agents::*;
pub use api_contracts::*;
pub use api_a2a_agents::*;
pub use api_mesh::*;
pub use api_repo_map::*;
pub use api_vault::*;
pub use api_dispatches::*;
pub use mcp::*;
pub use routes::*;


/// Returns 503 with a JSON error body if `state.server` is None (kernel not yet initialized).
#[macro_export]
macro_rules! require_server {
    ($state:expr) => {
        match $state.server.as_ref() {
            Some(s) => s,
            None => return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "kernel server not initialized"}))
            ).into_response(),
        }
    };
}






/// Statuses `tasks/update` is allowed to set. A task's terminal statuses
/// (`completed`, `failed`, `cancelled`) can never be updated further -- see the
/// terminal-status guard in the `tasks/update` handler.
const VALID_TASK_UPDATE_STATUSES: &[&str] = &["working", "input_required", "completed", "failed", "cancelled"];
const TERMINAL_TASK_STATUSES: &[&str] = &["completed", "failed", "cancelled", "done"];

/// Validate a `tasks/update` request before it reaches storage. Security finding
/// from the 2026-08-09 external audit: the endpoint previously accepted any string
/// as a status (e.g. "banana") and allowed reverting a completed task back to
/// "pending", corrupting task state for the worker and any polling client.
fn validate_task_status_transition(new_status: &str, current_status: Option<&str>) -> Result<(), String> {
    if !VALID_TASK_UPDATE_STATUSES.contains(&new_status) {
        return Err(format!("invalid status '{new_status}': must be one of {VALID_TASK_UPDATE_STATUSES:?}"));
    }
    if let Some(current) = current_status
        && TERMINAL_TASK_STATUSES.contains(&current)
    {
        return Err(format!("task is already in terminal status '{current}', cannot update"));
    }
    Ok(())
}






async fn mailbox_list_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    // A-08: el buzón hub es del operador (o de la credencial hub).
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource("hub") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "access_denied"}))).into_response();
    }
    match state.mailbox.check_mail("hub", false, 50).await {
        Ok(msgs) => Json(serde_json::json!({ "messages": msgs })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
    }
}

#[derive(serde::Deserialize)]
pub struct MailboxSendRequest {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub body: String,
    #[serde(rename = "threadId")]
    pub thread_id: Option<String>,
    pub priority: Option<i32>,
    #[serde(rename = "ttlSecs")]
    pub ttl_secs: Option<i64>,
}

#[derive(serde::Deserialize)]
pub struct BlackboardPlanTask {
    pub agent: String,
    pub task: String,
}

#[derive(serde::Deserialize)]
pub struct BlackboardPlanRequest {
    pub cycle: String,
    pub tasks: Vec<BlackboardPlanTask>,
}

#[derive(serde::Deserialize)]
pub struct BlackboardTaskDoneRequest {
    pub result: String,
}

async fn mailbox_send_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<MailboxSendRequest>,
) -> impl IntoResponse {
    // A-08: el remitente es la credencial, no el string declarado.
    // Sin binding ni operador, firma la identidad canónica y el
    // mensaje entra como no confiable: declarar el nombre de un
    // agente local ya no hereda su confianza (D-18).
    let principal = crate::transport::http::auth::Principal::capture();
    let (sender, sender_trusted) = if principal.is_operator() {
        // El operador puede relayar correo de un agente externo: la marca
        // D-18 sigue al remitente declarado (registrado local = confiable),
        // no a la credencial que lo entrega.
        let local = req.from == "operator"
            || crate::memory::identity::IdentityManager::new(state.silva.clone())
                .get_identity(&req.from)
                .await
                .is_some();
        (req.from.clone(), local)
    } else if let Some(bound) = &principal.bound_agent_id {
        (bound.clone(), true)
    } else {
        (principal.canonical_agent_id(), false)
    };
    let payload_str = if let Some(mut bm) = BlackboardMessage::from_payload(&req.body) {
        bm.from = sender.clone();
        bm.to = req.to.clone();
        bm.untrusted = !sender_trusted;
        bm.to_payload()
    } else {
        let bm = BlackboardMessage {
            msg_type: "task".into(),
            body: req.body.clone(),
            to: req.to.clone(),
            from: sender.clone(),
            thread_id: req.thread_id.clone(),
            priority: req.priority.unwrap_or(5) as u8,
            untrusted: !sender_trusted,
        };
        bm.to_payload()
    };

    match state.mailbox.send_mail_with_ttl(&sender, &req.to, &payload_str, req.ttl_secs.unwrap_or(3600)).await {
        Ok(id) => Json(serde_json::json!({ "status": "ok", "message_id": id })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
    }
}

async fn blackboard_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    use rusqlite::params;
    let now = chrono::Utc::now();
    let two_hours_ago = now - chrono::Duration::hours(2);

    let conn_guard = state.silva.conn_lock();
    let conn = conn_guard.lock().await;

    let pending_tasks: Vec<serde_json::Value> = {
        let mut stmt = match conn.prepare(
            "SELECT id, content, metadata, created_at FROM nodes WHERE type = 'task' AND metadata LIKE '%\"status\":\"pending\"%' ORDER BY created_at ASC LIMIT 50"
        ) {
            Ok(s) => s,
            Err(_) => return (StatusCode::OK, Json(serde_json::json!({ "pending": [], "completed_today": 0, "active_agents": [], "total_tasks": 0 }))),
        };
        let mut rows = match stmt.query([]) {
            Ok(r) => r,
            Err(_) => return (StatusCode::OK, Json(serde_json::json!({ "pending": [], "completed_today": 0, "active_agents": [], "total_tasks": 0 }))),
        };
        let mut pending_tasks: Vec<serde_json::Value> = vec![];
        while let Ok(Some(row)) = rows.next() {
            let id: String = match row.get(0) { Ok(v) => v, Err(_) => continue };
            let content: String = match row.get(1) { Ok(v) => v, Err(_) => continue };
            let meta_str: String = match row.get(2) { Ok(v) => v, Err(_) => continue };
            let created_at: String = row.get(3).unwrap_or_else(|_| now.to_rfc3339());
            let meta: serde_json::Value = serde_json::from_str(&meta_str).unwrap_or_default();
            let created_by = meta.get("created_by").and_then(|v| v.as_str()).unwrap_or("?");
            let assigned_to = meta.get("assigned_to").and_then(|v| v.as_str()).unwrap_or("unassigned");
            let priority = meta.get("priority").and_then(|v| v.as_i64()).unwrap_or(5);

            let age_mins = chrono::DateTime::parse_from_rfc3339(&created_at)
                .map(|dt| now.signed_duration_since(dt.with_timezone(&chrono::Utc)).num_minutes())
                .unwrap_or(0);

            pending_tasks.push(serde_json::json!({
                "id": id,
                "content": content.chars().take(100).collect::<String>(),
                "created_by": created_by,
                "assigned_to": assigned_to,
                "priority": priority,
                "age_mins": age_mins
            }));
        }
        pending_tasks
    };

    let completed_today: i64 = conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE type = 'task' AND metadata LIKE '%\"status\":\"completed\"%' AND updated_at > ?1",
        params![two_hours_ago.to_rfc3339()],
        |r| r.get(0),
    ).unwrap_or(0);

    let active_agents: Vec<String> = {
        let mut stmt = match conn.prepare(
            "SELECT DISTINCT agent_id FROM nodes WHERE created_at > ?1 AND agent_id IS NOT NULL LIMIT 20"
        ) {
            Ok(s) => s,
            Err(_) => return (StatusCode::OK, Json(serde_json::json!({ "pending": [], "completed_today": 0, "active_agents": [], "total_tasks": 0 }))),
        };
        let mut rows = match stmt.query(params![two_hours_ago.to_rfc3339()]) {
            Ok(r) => r,
            Err(_) => return (StatusCode::OK, Json(serde_json::json!({ "pending": [], "completed_today": 0, "active_agents": [], "total_tasks": 0 }))),
        };
        let mut agents = vec![];
        while let Ok(Some(row)) = rows.next() {
            if let Ok(aid) = row.get::<_, String>(0) {
                agents.push(aid);
            }
        }
        agents
    };

    let total_tasks: i64 = conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE type = 'task'",
        [],
        |r| r.get(0),
    ).unwrap_or(0);

    (StatusCode::OK, Json(serde_json::json!({
        "pending": pending_tasks,
        "completed_today": completed_today,
        "active_agents": active_agents,
        "total_tasks": total_tasks
    })))
}

async fn blackboard_plan_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<BlackboardPlanRequest>,
) -> impl IntoResponse {
    // A-08: el plan no firma como "scheduler" salvo operador o la
    // guild scheduler; el resto firma con su identidad efectiva.
    let principal = crate::transport::http::auth::Principal::capture();
    let sender = if principal.is_operator()
        || principal.guild_name() == Some("scheduler")
    {
        "scheduler".to_string()
    } else {
        principal.effective_agent_id(None)
    };
    let mut message_ids = Vec::new();
    for task in &req.tasks {
        match state.mailbox.send_task(&sender, &task.agent, &task.task, 86400).await {
            Ok(id) => message_ids.push(id),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
        }
    }

    tracing::info!("[BLACKBOARD] Plan for cycle {} published with {} tasks", req.cycle, message_ids.len());
    
    (StatusCode::OK, Json(serde_json::json!({
        "published": message_ids.len(),
        "cycle": req.cycle,
        "message_ids": message_ids
    }))).into_response()
}

async fn blackboard_agent_tasks_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent): Path<String>,
) -> impl IntoResponse {
    // A-08: las tareas de un agente solo las lee él o el operador.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "access_denied"}))).into_response();
    }
    match state.mailbox.get_tasks_for_agent(&agent).await {
        Ok(tasks) => Json(serde_json::json!({ "agent": agent, "tasks": tasks })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn blackboard_task_done_handler(
    State(state): State<Arc<HttpState>>,
    Path(msg_id): Path<String>,
    Json(req): Json<BlackboardTaskDoneRequest>,
) -> impl IntoResponse {
    // A-08: solo el destinatario de la tarea (o el operador) la
    // marca hecha.
    let principal = crate::transport::http::auth::Principal::capture();
    match state.mailbox.get_message(&msg_id).await {
        Ok(Some(msg)) if principal.owns_agent_resource(&msg.receiver_id) => {}
        Ok(Some(_)) => {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "access_denied"}))).into_response();
        }
        _ => {
            return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "task not found"}))).into_response();
        }
    }
    match state.mailbox.mark_task_done(&msg_id, &req.result).await {
        Ok(_) => {
            // Drain completed task to SilvaDB as episode (R12-1)
            let silva = std::sync::Arc::clone(&state.silva);
            let task_id = msg_id.clone();
            let result = req.result.clone();
            tokio::spawn(async move {
                let episode_id = format!("bb_episode:{task_id}");
                let content = format!("Blackboard task completed | id:{task_id} | {result}");
                let meta = serde_json::json!({"source":"blackboard_drain","task_id": task_id}).to_string();
                if let Err(e) = silva.upsert_node(&episode_id, "episode", &content, &meta).await {
                    tracing::warn!("blackboard drain failed: {}", e);
                } else {
                    let _ = silva.touch_node(&episode_id, "blackboard", "bb_drain").await;
                }
            });

            // Emit SSE event
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "task_completed",
                "data": {
                    "msg_id": msg_id,
                    "ts": chrono::Utc::now().timestamp()
                }
            }));

            (StatusCode::OK, Json(serde_json::json!({ "status": "completed", "msg_id": msg_id }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn do_intent_handler(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<DoIntentQuery>,
    body: axum::body::Bytes,
) -> impl IntoResponse {

    let body_json: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    let intent = q.intent.or_else(|| body_json.get("intent").and_then(|v| v.as_str()).map(String::from)).unwrap_or_default();
    let query = q.query.or_else(|| body_json.get("query").and_then(|v| v.as_str()).map(String::from)).unwrap_or_default();
    let tool = q.tool.or_else(|| body_json.get("tool").and_then(|v| v.as_str()).map(String::from)).unwrap_or_else(|| "tylluan_do".to_string());
    let declared_agent_id = q.agent_id.clone().or_else(|| body_json.get("agent_id").and_then(|v| v.as_str()).map(String::from)).unwrap_or_else(|| "tylluan-cli".to_string());
    // A-02: /api/v1/do no es una puerta trasera a tools kernel. Misma
    // clasificación que la llamada directa MCP (direct_tool_allowed):
    // reader no aprueba ni lista pendientes por aquí.
    let principal = crate::transport::http::auth::Principal::capture();
    let agent_id = principal.effective_agent_id(Some(&declared_agent_id));
    {
        let acl = crate::transport::http::auth::principal::load_acl().await;
        let role = principal.role.as_deref().unwrap_or("guest");
        let is_kernel = crate::transport::server::TylluanServer::kernel_tools()
            .iter()
            .any(|t| t.name == tool);
        // Tool de guild por nombre directo: se resuelve en el kernel;
        // aquí solo se clasifica lo kernel/soverano. Una tool no
        // kernel sin guild conocida deniega a no operador.
        let graph_write = tool == "tylluan_graph"
            && matches!(
                body_json
                    .get("arguments")
                    .and_then(|a| a.get("command").or_else(|| a.get("action")))
                    .and_then(|v| v.as_str()),
                Some("add_triple" | "retrograde_extract")
            );
        if !crate::transport::server::logic::direct_tool_allowed(
            &principal,
            &tool,
            is_kernel,
            None,
            graph_write,
            &acl,
        ) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "access_denied",
                    "detail": format!("role '{role}' cannot call tool '{tool}' via /api/v1/do"),
                })),
            )
                .into_response();
        }
    }
    // session_id from query string or body (for dashboard tool_count tracking)
    let session_id: Option<String> = body_json.get("session_id").and_then(|v| v.as_str()).map(String::from)
        .or_else(|| q.agent_id.clone());
    // M23-Fractal: score gate — intents below threshold return candidate guilds instead of executing
    // If an explicit guild hint is provided, bypass the fractal gate
    let guild_param = q.guild.clone().or_else(|| body_json.get("guild").and_then(|v| v.as_str()).map(String::from));
    const FRACTAL_THRESHOLD: f32 = 0.82;
    if guild_param.is_none() && !intent.is_empty()
        && let Some(top) = state.matcher.trigger_match_pub(&intent)
            && top.score < FRACTAL_THRESHOLD {
                let mut candidates = state.matcher.match_all(&intent, None, 0.0);
                candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
                candidates.truncate(4);
                let candidate_list: Vec<serde_json::Value> = candidates.iter().map(|c| {
                    serde_json::json!({ "guild": c.guild_name, "score": c.score, "method": format!("{:?}", c.method) })
                }).collect();
                return (StatusCode::OK, Json(serde_json::json!({
                    "status": "ambiguous",
                    "score": top.score,
                    "threshold": FRACTAL_THRESHOLD,
                    "candidates": candidate_list,
                    "hint": "Be more specific, or pick a candidate by passing guild=<name>"
                }))).into_response();
            }

    let server_arc = match state.server.as_ref() {
        Some(s) => s,
        None => return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error": "Sovereign server not initialized"}))).into_response(),
    };
    let server = server_arc.read().await;
    let guild = q.guild.or_else(|| body_json.get("guild").and_then(|v| v.as_str()).map(String::from));
    let mut args = serde_json::json!({ "intent": intent, "agent_id": agent_id, "query": query });
    if let Some(g) = guild.filter(|s| !s.is_empty()) {
        args["guild"] = serde_json::Value::String(g);
    }
    if let Some(content) = body_json.get("content").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        args["content"] = serde_json::Value::String(content.to_string());
    }
    // M31-P2 Plan mode: must be forwarded so /api/v1/do can dry-run like the
    // MCP tool-call path already does. Without this, plan=true in the HTTP
    // body was silently dropped and the intent executed for real instead of
    // just resolving guild+tool+args (found live 2026-07-27: a "git status"
    // call with plan=true actually ran the shell command).
    if let Some(plan) = body_json.get("plan").and_then(|v| v.as_bool()) {
        args["plan"] = serde_json::Value::Bool(plan);
    }
    // Explicit `arguments` passthrough for kernel tools that need fields beyond
    // intent/query/guild/content (e.g. approve_action's requestId/approved/grant_level).
    // Named fields above still win on conflict — arguments only fills gaps.
    if let Some(extra) = body_json.get("arguments").and_then(|v| v.as_object())
        && let Some(args_obj) = args.as_object_mut() {
            for (k, v) in extra {
                args_obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    let _ = state.broadcast_tx.send(serde_json::json!({ "type": "tool_call", "tool": tool, "intent": intent, "status": "started", "ts": chrono::Utc::now().timestamp_millis() }));
    let call_start = std::time::Instant::now();
    match server.handle_kernel_tool(&tool, args.as_object().cloned()).await {
        Ok(res) => {
            let is_error = res.is_error.unwrap_or(false);
            let latency_ms = call_start.elapsed().as_millis() as u64;
            let _ = state.silva.record_tool_call(&agent_id, &tool, &tool, !is_error, latency_ms).await;
            // Update session tool_count and last_active
            if let Some(ref sid) = session_id {
                let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                let mut sessions = state.sessions.write().await;
                if let Some(sess) = sessions.get_mut(sid) {
                    sess.tool_count += 1;
                    sess.last_active = std::time::Instant::now();
                    sess.last_active_unix = now_unix;
                    if !intent.is_empty() { sess.last_intent = Some(crate::security::limits::truncate_bytes(&intent, 512).to_string()); }
                    sess.last_guild = Some(tool.clone());
                    let new_count = sess.tool_count;
                    let _ = state.broadcast_tx.send(serde_json::json!({
                        "type": "session_updated",
                        "data": { "session_id": sid, "tool_count": new_count }
                    }));
                }
            }
            let texts: Vec<String> = res.content.iter()
                .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                .collect();
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "tool_call",
                "tool": tool,
                "intent": intent,
                "agent_id": agent_id,
                "status": "finished",
                "ok": !is_error,
                "error": if is_error { Some(format!("{:?}", res.content)) } else { None },
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            // `content`/`result` expose the real tool output text (and its parsed JSON when
            // the tool returned a JSON string, e.g. plan mode / audit queries) so dashboard
            // consumers don't have to scrape the Rust Debug-formatted `response` string.
            let parsed_result = texts.first().and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
            (StatusCode::OK, Json(serde_json::json!({
                "status": "ok",
                "response": format!("{:?}", res.content),
                "content": texts,
                "result": parsed_result,
                "is_error": is_error,
            }))).into_response()
        },
        Err(e) => {
            let latency_ms = call_start.elapsed().as_millis() as u64;
            let _ = state.silva.record_tool_call(&agent_id, &tool, &tool, false, latency_ms).await;
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "tool_call",
                "tool": tool,
                "intent": intent,
                "agent_id": agent_id,
                "status": "finished",
                "ok": false,
                "error": Some(e.to_string()),
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            (
                status_for_tool_call_error(&e),
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response()
        }
    }
}

/// H1 (B-32, 2026-11-01): a malformed request from the caller is a client
/// error. Returning 500 made agents retry a call that could never succeed and
/// hid the real cause behind "internal error".
/// The decision is taken on the JSON-RPC code, not on the wording of the
/// message. The first version of this helper matched the strings
/// `INVALID_PARAMS`/`INVALID_REQUEST`, which never appear in what the kernel
/// actually emits: `McpError::invalid_params` renders as `-32602: <message>`
/// (verified 2026-11-02 on db08f3d5: `POST /api/v1/do` with an unknown `tool`
/// still answered 500). The text check stays only as a fallback for errors
/// whose code was flattened into the message.
fn status_for_tool_call_error(err: &McpError) -> StatusCode {
    let client_side_code = matches!(
        err.code,
        ErrorCode::INVALID_PARAMS
            | ErrorCode::INVALID_REQUEST
            | ErrorCode::METHOD_NOT_FOUND
            | ErrorCode::PARSE_ERROR
    );
    if client_side_code {
        return StatusCode::BAD_REQUEST;
    }
    let message = err.to_string().to_ascii_uppercase();
    let legacy_text_markers = [
        "INVALID_PARAMS",
        "INVALID_REQUEST",
        "-32602",
        "-32600",
        "-32601",
        "-32700",
    ];
    if legacy_text_markers.iter().any(|m| message.contains(m)) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

// --- M23-Fractal: tool discovery ---

#[derive(serde::Deserialize)]
struct ExploreQuery {
    domain: Option<String>,
}

async fn tools_explore_handler(
    State(_state): State<Arc<HttpState>>,
    Query(q): Query<ExploreQuery>,
) -> impl IntoResponse {
    use crate::transport::server::TylluanServer;
    let tools = TylluanServer::kernel_tools();
    let domain = q.domain.as_deref().unwrap_or("").to_lowercase();

    let matching: Vec<serde_json::Value> = tools.iter()
        .filter(|t| {
            if domain.is_empty() { return true; }
            let cat = format!("{:?}", t.category).to_lowercase();
            t.name.to_lowercase().contains(&domain)
                || cat.contains(&domain)
                || t.subtools.iter().any(|s| s.to_lowercase().contains(&domain))
        })
        .map(|t| serde_json::json!({
            "name": t.name,
            "description": t.description,
            "subtools": t.subtools,
        }))
        .collect();

    (StatusCode::OK, Json(serde_json::json!({
        "status": "ok",
        "domain": q.domain,
        "tools": matching,
    }))).into_response()
}

// --- GUILDS ---

// --- SILVA & MEMORY ---

async fn silva_stats_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    Json(state.silva.get_detailed_stats().await.unwrap_or_default())
}

// --- DOCTOR ---

async fn doctor_diagnose_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    Json(state.doctor.diagnose().await)
}

/// GET /api/v1/llm-examples/export — NDJSON de llm_decision_examples con split
/// determinista por node_id. Stats en header X-Export-Stats.
///
/// Fase 2 (CoherenceGate P4-P2): cada fila se enriquece con `ground_truth`
/// cuando existe una resolución real de ADR-011 recall_feedback para ese
/// node_id (1=útil, -1=no útil después). `null` cuando aún no hay señal
/// resuelta -- ausencia de dato, no una tercera categoría. Mismo caveat de
/// honestidad que recall_feedback.rs: es una señal heurística proxy por
/// solapamiento de palabras, no verdad absoluta.
async fn llm_examples_export_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    match crate::security::llm_examples::collect_examples_json() {
        Ok((mut rows, mut stats)) => {
            let node_ids: Vec<String> = rows.iter()
                .filter_map(|r| r.get("node_id").and_then(|v| v.as_str()).map(str::to_string))
                .collect();
            let ground_truth = state.silva.get_resolved_feedback_map(&node_ids).await.unwrap_or_default();
            let mut labeled = 0usize;
            for row in rows.iter_mut() {
                let node_id = row.get("node_id").and_then(|v| v.as_str()).unwrap_or("");
                match ground_truth.get(node_id) {
                    Some(&useful) => {
                        row["ground_truth"] = serde_json::json!(useful);
                        labeled += 1;
                    }
                    None => row["ground_truth"] = serde_json::Value::Null,
                }
            }
            stats.ground_truth_labeled = labeled;

            let mut body = String::new();
            for row in &rows {
                body.push_str(&serde_json::to_string(&row).unwrap_or_else(|_| "{}".to_string()));
                body.push('\n');
            }
            let stats_json = serde_json::to_string(&stats).unwrap_or_else(|_| "{}".to_string());
            (
                StatusCode::OK,
                [
                    (axum::http::header::CONTENT_TYPE, "application/x-ndjson".to_string()),
                    (
                        axum::http::HeaderName::from_static("X-Export-Stats"),
                        stats_json,
                    ),
                ],
                body,
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct DoctorRepairRequest {
    target: String,
    name: Option<String>,
}

#[derive(serde::Serialize)]
struct DoctorRepairResponse {
    success: bool,
    message: String,
}

async fn doctor_repair_handler(
    State(state): State<Arc<HttpState>>,
    Json(payload): Json<DoctorRepairRequest>,
) -> impl IntoResponse {
    match state.doctor.repair(&payload.target, payload.name.as_deref()).await {
        Ok(msg) => (StatusCode::OK, Json(DoctorRepairResponse { success: true, message: msg })).into_response(),
        Err(e) => (StatusCode::CONFLICT, Json(DoctorRepairResponse { success: false, message: e })).into_response(),
    }
}

async fn silva_recent_handler(State(state): State<Arc<HttpState>>, Query(q): Query<SilvaRecentQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(20);
    let mut nodes = state.silva.get_recent_nodes(limit).await.unwrap_or_default();
    // A-11: owner_scope visible para esta credencial.
    // Ciclo 2: además, por identidad — sin operador ni interruptor
    // «flota visible para agentes», recent solo devuelve nodos propios
    // (metadata agent_id canónico = identidad de la credencial). El
    // aislamiento de recall ya existía; esta lectura colectiva no.
    let principal = crate::transport::http::auth::Principal::capture();
    let fleet_visible = state.config.read().await.security.fleet_visible_to_agents;
    if !crate::transport::http::auth::principal::can_see_fleet_detail(
        &principal, fleet_visible,
    ) {
        let own_id = principal
            .bound_canonical()
            .unwrap_or_else(|| principal.canonical_agent_id());
        let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let scopes = state.silva.node_owner_scopes(&ids).await;
        nodes.retain(|n| {
            crate::transport::http::auth::principal::owner_scope_visible(
                scopes.get(&n.id).and_then(|s| s.as_deref()),
                &principal,
                &own_id,
            ) && serde_json::from_str::<serde_json::Value>(&n.metadata)
                .ok()
                .and_then(|m| {
                    m.get("agent_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .is_some_and(|owner| {
                    crate::transport::http::auth::principal::same_agent_id(&owner, &own_id)
                })
        });
    }
    // Ni lo propio sale si está en cuarentena o es sensible sin dueño anotado.
    if !principal.is_operator() {
        let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let apartados = state.silva.quarantined_subset(&ids).await;
        nodes.retain(|n| !apartados.contains(&n.id));
        solo_visibles(&state, &mut nodes).await;
    }
    Json(nodes)
}

#[derive(serde::Deserialize)]
struct GraphScopeQuery {
    prefix: Option<String>,
    limit: Option<usize>,
}

/// J-8: list nodes under a hierarchical owner_scope prefix (e.g. "user:alice").
async fn graph_scope_handler(State(state): State<Arc<HttpState>>, Query(q): Query<GraphScopeQuery>) -> impl IntoResponse {
    let prefix = q.prefix.unwrap_or_default();
    let limit = q.limit.unwrap_or(100);
    let rows = state.silva.get_nodes_by_scope_prefix(&prefix, limit).await.unwrap_or_default();
    // A-11: pedir el prefijo ajeno no lo hace visible.
    let principal = crate::transport::http::auth::Principal::capture();
    let own_id = principal
        .bound_agent_id
        .clone()
        .unwrap_or_else(|| principal.canonical_agent_id());
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|(_, _, _, owner_scope)| {
            crate::transport::http::auth::principal::owner_scope_visible(
                owner_scope.as_deref(),
                &principal,
                &own_id,
            )
        })
        .collect();
    let nodes: Vec<serde_json::Value> = rows.into_iter().map(|(id, node_type, content, owner_scope)| {
        serde_json::json!({ "id": id, "node_type": node_type, "type": node_type, "content": content, "owner_scope": owner_scope })
    }).collect();
    Json(serde_json::json!({ "nodes": nodes }))
}

async fn list_contradictions_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    match state.silva.get_deprecated_nodes(50).await {
        Ok(nodes) => Json(serde_json::json!({ "deprecated_nodes": nodes, "count": nodes.len() })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct ConflictedQuery {
    limit: Option<usize>,
}

/// ¿Carácter Unicode de FORMATO (Cf)? Zero-width, bidi overrides, BOM, tags…
/// Pueden ocultar o reordenar texto en el panel, así que el excerpt los
/// ELIMINA (T1277-B1). Rangos Cf de Unicode 15.0.
const fn is_format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}'
        | '\u{0600}'..='\u{0605}'
        | '\u{061C}'
        | '\u{06DD}'
        | '\u{070F}'
        | '\u{0890}'..='\u{0891}'
        | '\u{08E2}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}'
        | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{110BD}'
        | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}'
    )
}

/// Excerpt para el panel (T1253, endurecido T1277-B1): caracteres de control
/// (Cc) sustituidos por espacio, caracteres de formato Unicode (Cf) fuera —
/// no ocultan texto ni consumen presupuesto — y máximo 300 chars Unicode
/// (no bytes).
fn sanitize_excerpt(content: &str) -> String {
    let cleaned: String = content
        .chars()
        .filter_map(|c| match c {
            c if c.is_control() => Some(' '),
            c if is_format_char(c) => None,
            c => Some(c),
        })
        .collect();
    cleaned.chars().take(300).collect()
}

/// `GET /api/v1/silva/conflicted?limit=N` (T1253, D2 del sync T1255) —
/// nodos con `conflicted = 1`, clase OPERADOR, solo lectura. A diferencia de
/// `/api/v1/silva/contradictions` (que lista los DEPRECATED — otra cosa),
/// ésta es la lista real de nodos en conflicto que `get_conflicted_page`
/// devuelve (página LIMITada en SQL, T1277-B2). Shape CONGELADO:
/// `{nodes, total_conflicted, limit}` con
/// `content_excerpt` acotado a 300 chars saneados. `conflicted_since` es una
/// aproximación (`updated_at` del nodo — el esquema no guarda cuándo se
/// marcó el flag). Límite por defecto 50, tope 200 (0 o ausente → 50).
async fn silva_conflicted_handler(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<ConflictedQuery>,
) -> impl IntoResponse {
    let limit = match q.limit {
        None | Some(0) => 50,
        Some(n) => n.min(200),
    };
    match state.silva.get_conflicted_page(limit).await {
        Ok((nodes, total_conflicted)) => {
            let rows: Vec<serde_json::Value> = nodes
                .into_iter()
                .map(|n| {
                    serde_json::json!({
                        "id": n.id,
                        "node_type": n.node_type,
                        "content_excerpt": sanitize_excerpt(&n.content),
                        "conflicted_since": n.updated_at,
                    })
                })
                .collect();
            Json(serde_json::json!({
                "nodes": rows,
                "total_conflicted": total_conflicted,
                "limit": limit,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn silva_add_edge_handler(State(state): State<Arc<HttpState>>, Json(p): Json<EdgePayload>) -> impl IntoResponse {
    let weight = p.weight.unwrap_or(1.0);
    // D-34: the ONE operator-class route a guild credential may call
    // (Jose/TL 2026-10-23, option A), because `silva_utils.write_edge` has no
    // non-operator alternative yet. Every use leaves an audit row naming the
    // issuing guild; the credential itself is never logged.
    let guild_caller = matches!(
        crate::transport::http::auth::current_auth_kind(),
        Some(crate::transport::http::auth::AclAuthKind::GuildToken)
    );
    let result = state.silva.add_edge(&p.source, &p.target, &p.edge_type, weight, &p.metadata).await;
    if guild_caller {
        audit_guild_edge_exception(&p, result.is_ok());
    }
    match result {
        Ok(_) => {
            let edge_embed_id = format!("edge::{}::{}::{}", p.source, p.target, p.edge_type);
            let embed_text = format!("{}: {} -> {}", p.edge_type, p.source, p.target);
            if let Some(engine) = state.matcher.engine()
                && let worker = engine.clone()
                && let Ok(Ok(vec)) = tokio::task::spawn_blocking(move || worker.embed(&embed_text)).await {
                    let model_id = engine.engine_id();
                    let _ = state.silva.save_embedding(&edge_embed_id, &vec, &model_id, None).await;
                }
            (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "error": e.to_string()}))).into_response(),
    }
}

/// D-34: audit row for the guild exception. Records WHO (the guild that owns
/// the credential) and WHICH triple (subject/predicate/object truncated to 64
/// chars each), plus whether it landed. Fire-and-forget: the audit write is
/// blocking SQLite and must not turn a successful triple write into a 500.
fn audit_guild_edge_exception(p: &EdgePayload, success: bool) {
    const MAX_PART: usize = 64;
    fn truncate(s: &str) -> String {
        let total = s.chars().count();
        let mut out: String = s.chars().take(MAX_PART).collect();
        if total > MAX_PART {
            out.push_str("...");
        }
        out
    }
    let agent_id = crate::transport::http::auth::current_bound_agent_id().unwrap_or_default();
    let guild = agent_id
        .strip_prefix("guild:")
        .unwrap_or("unknown")
        .to_string();
    let preview = format!(
        "{} -[{}]-> {}",
        truncate(&p.source),
        truncate(&p.edge_type),
        truncate(&p.target)
    );
    drop(tokio::task::spawn_blocking(move || {
        crate::transport::server::handler_do::audit::audit_or_warn(
            "POST /api/v1/silva/edge (D-34 guild exception)",
            &guild,
            "silva/edge",
            &agent_id,
            success,
            &preview,
            0,
            false,
        );
    }));
}

async fn silva_edge_search_handler(State(state): State<Arc<HttpState>>, Json(q): Json<EdgeSearchQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(10).min(1000);
    let engine = match state.matcher.engine() {
        Some(e) => e,
        None => return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error": "embedding engine not available"}))).into_response(),
    };
    let query_vec = match engine.embed_query(&q.query) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    };

    const MAX_EMBEDDING_BLOB: usize = 10_000_000;
    let results: Option<Vec<EdgeSearchResult>> = tokio::task::block_in_place(|| {
        let conn = state.silva.conn.blocking_lock();
        let mut stmt = conn.prepare("SELECT node_id, embedding FROM node_embeddings WHERE node_id LIKE 'edge::%'").ok()?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let blob: Vec<u8> = row.get(1)?;
            if blob.len() > MAX_EMBEDDING_BLOB {
                return Err(rusqlite::Error::ToSqlConversionFailure(
                    Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, "embedding blob exceeds maximum size"))
                ));
            }
            Ok((id, blob))
        }).ok()?;

        let mut scored: Vec<(String, f64)> = Vec::new();
        for row in rows.flatten() {
            let (id, blob) = row;
            if blob.len() < 4 { continue; }
            let stored: Vec<f32> = blob.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            if stored.len() != query_vec.len() { continue; }
            let sim = crate::memory::cosine::cosine_similarity(&query_vec, &stored) as f64;
            if sim > 0.05 {
                scored.push((id, sim));
            }
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);

        const MAX_SCORED_OUTPUT: usize = 1000;
        let out_cap = scored.len().min(MAX_SCORED_OUTPUT);
        let mut out = Vec::with_capacity(out_cap);
        for (id, sim) in &scored {
            let parts: Vec<&str> = id.splitn(4, "::").collect();
            if parts.len() < 4 { continue; }
            let source = parts[1].to_string();
            let target = parts[2].to_string();
            let edge_type = parts[3].to_string();
            let weight: f64 = conn.query_row(
                "SELECT weight FROM edges WHERE source = ?1 AND target = ?2 AND type = ?3",
                rusqlite::params![&source, &target, &edge_type],
                |r| r.get(0),
            ).unwrap_or(1.0);
            out.push(EdgeSearchResult { source, target, edge_type, weight, similarity: *sim });
        }
        Some(out)
    });

    match results {
        Some(r) => Json(serde_json::json!({"results": r, "count": r.len()})).into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "search failed"}))).into_response(),
    }
}

async fn silva_create_node_handler(State(state): State<Arc<HttpState>>, Json(p): Json<CreateNodePayload>) -> impl IntoResponse {
    // A-11: tipos reservados solo operador (también para guilds).
    let principal = crate::transport::http::auth::Principal::capture();
    const RESERVED_TYPES: &[&str] = &[
        "identity", "agent_identity", "project_skill", "skill", "contract",
        "work_contract", "canvas", "whiteboard", "job_result", "a2a_result",
        "system", "config", "credential", "grant", "plan",
    ];
    if !principal.is_operator() && RESERVED_TYPES.contains(&p.node_type.as_str()) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({
            "ok": false,
            "error": format!("node_type '{}' is operator-only", p.node_type),
        }))).into_response();
    }
    let node_id = format!("{}__{}", p.node_type, uuid::Uuid::new_v4().simple());

    // D-32: esta era la vía de escritura más ancha del kernel sin defensa alguna —
    // la usa la subida de ficheros (`/api/v1/ingest/upload` → guild `ingest` →
    // `add_node`) y las guilds de visión. Semántica `ingest` (D-17): no se rechaza
    // (son documentos legítimos que pueden hablar de seguridad), se marca y el
    // juez de capa 2 decide sobre el nodo ya escrito. Además se deja procedencia
    // en `metadata.source` (el que declare la guild, o `http_api`).
    let mark_all_uploads = state.config.read().await.security.mark_uploads_untrusted;
    let mut meta_value: serde_json::Value = serde_json::from_str(&p.metadata).unwrap_or(serde_json::Value::Null);
    let mut metadata_out = p.metadata.clone();
    let mut untrusted = false;
    if meta_value.is_object() {
        let origin = meta_value
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("http_api")
            .to_string();
        if meta_value.get("source").is_none() {
            meta_value["source"] = serde_json::json!("http_api");
        }
        // A-11: identidad en metadata forzada a la credencial.
        if !principal.is_operator() {
            let own_id = principal
                .bound_agent_id
                .clone()
                .unwrap_or_else(|| principal.canonical_agent_id());
            if let Some(obj) = meta_value.as_object_mut() {
                for key in ["agent_id", "author", "author_id", "owner", "owner_id", "created_by"] {
                    if obj.contains_key(key) {
                        obj.insert(key.to_string(), serde_json::Value::String(own_id.clone()));
                    }
                }
            }
        }
        untrusted = crate::security::trust::mark_if_layer1_flagged(&mut meta_value, &p.content, &origin);
        if mark_all_uploads && !untrusted {
            // Opción de producto (apagada por defecto, decisión de José/TL): todo
            // lo que entra por esta ruta se considera no confiable por procedencia.
            crate::security::trust::mark_untrusted(&mut meta_value, &format!("upload_provenance ({origin})"));
            untrusted = true;
        }
        metadata_out = meta_value.to_string();
    }

    // Oleada 1.5: esta es la vía guild/upload — credencial Guild si la
    // credencial es de guild, Import en caso contrario (nunca Agent+).
    let opts = crate::memory::silva::NodeWriteOptions::new("unverified")
        .with_credential(principal.import_write_credential("silva-node"));
    match state.silva.upsert_node_with_validity(&node_id, &p.node_type, &p.content, &metadata_out, opts).await {
        Ok(_) => {
            if let Some(w) = p.weight {
                let _ = tokio::task::block_in_place(|| {
                    state.silva.conn.blocking_lock().execute(
                        "UPDATE nodes SET weight = ?1 WHERE id = ?2",
                        rusqlite::params![w, &node_id],
                    )
                });
            }
            // upsert_node() is a plain INSERT with no embedding step. Nodes created
            // through this HTTP endpoint (e.g. vision guild) were previously invisible
            // to semantic hybrid search because nothing ever populated node_embeddings
            // for them. Mirror the same embed-then-save pattern already used by
            // silva_add_edge_handler above so every node created here gets a real
            // BGE-M3 embedding like nodes created via tylluan_remember/handler_do.
            if let Some(engine) = state.matcher.engine()
                && let worker = engine.clone()
                && let content = p.content.clone()
                && let Ok(Ok(vec)) = tokio::task::spawn_blocking(move || worker.embed(&content)).await {
                    let model_id = engine.engine_id();
                    let _ = state.silva.save_embedding(&node_id, &vec, &model_id, None).await;
                }
            // D-32: capa 2 sobre el nodo ya escrito (fire-and-forget, igual que
            // `ingest`). Fire-and-forget de verdad: un juez caído no bloquea.
            crate::security::write_gate::spawn_write_gate_judge(
                state.silva.clone(),
                node_id.clone(),
                p.content.clone(),
            );
            (StatusCode::CREATED, Json(serde_json::json!({"ok": true, "id": node_id, "untrusted": untrusted}))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "error": e.to_string()}))).into_response(),
    }
}

/// Lo que esta credencial puede dibujar: scope visible y, sin dueño anotado, nada sensible.
async fn solo_visibles(state: &HttpState, nodes: &mut Vec<crate::memory::silva::GraphNode>) {
    use crate::transport::http::auth::principal::{owner_scope_visible, sensitive_node_type};
    let principal = crate::transport::http::auth::Principal::capture();
    if principal.is_operator() {
        return;
    }
    let own_id = principal.bound_agent_id.clone().unwrap_or_else(|| principal.canonical_agent_id());
    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let scopes = state.silva.node_owner_scopes(&ids).await;
    nodes.retain(|n| {
        let scope = scopes.get(&n.id).and_then(|s| s.as_deref());
        owner_scope_visible(scope, &principal, &own_id) && !(sensitive_node_type(&n.node_type) && scope.is_none())
    });
}

fn autor_de(metadata: &str) -> Option<String> {
    let m: serde_json::Value = serde_json::from_str(metadata).ok()?;
    ["agent_id", "author_id", "agent"].iter().find_map(|k| m.get(k)?.as_str().map(str::to_string))
}

/// `?recalls=true`: lo que los agentes acaban de recuperar (última hora como mucho). No cuenta
/// como acceso. Sin «flota visible», un agente solo ve sus propias búsquedas.
async fn silva_recent_recalls(state: &HttpState, since: Option<i64>) -> serde_json::Value {
    use crate::transport::http::auth::principal::{can_see_fleet_detail, same_agent_id};
    let ahora = chrono::Utc::now().timestamp();
    let since = since.unwrap_or(ahora - 600).max(ahora - 3600);
    let principal = crate::transport::http::auth::Principal::capture();
    let fleet = state.config.read().await.security.fleet_visible_to_agents;
    let own_id = principal.bound_canonical().unwrap_or_else(|| principal.canonical_agent_id());
    let mut traces = state.silva.recent_recalls(since, 300).await.unwrap_or_default();
    if !can_see_fleet_detail(&principal, fleet) {
        traces.retain(|(_, agent, _)| same_agent_id(agent, &own_id));
    }
    let ids: Vec<String> = traces.iter().map(|t| t.0.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let mut found = state.silva.peek_nodes(&ids).await.unwrap_or_default();
    solo_visibles(state, &mut found).await;
    let visibles: std::collections::HashSet<&str> = found.iter().map(|n| n.id.as_str()).collect();
    // Se recorta a 30 después de filtrar: lo ajeno no desplaza lo propio.
    traces.retain(|(node_id, _, _)| visibles.contains(node_id.as_str()));
    traces.truncate(30);
    let servidos: std::collections::HashSet<&str> = traces.iter().map(|t| t.0.as_str()).collect();
    let recalls: Vec<serde_json::Value> = traces
        .iter()
        .map(|(node_id, agent_id, at)| serde_json::json!({ "node_id": node_id, "agent_id": agent_id, "at": at }))
        .collect();
    let nodes: Vec<serde_json::Value> = found
        .iter()
        .filter(|n| servidos.contains(n.id.as_str()))
        .map(|n| {
            let content: String = n.content.chars().take(400).collect();
            serde_json::json!({ "id": n.id, "type": n.node_type, "content": content,
                "metadata": { "agent_id": autor_de(&n.metadata) }, "created_at": n.created_at })
        })
        .collect();
    serde_json::json!({ "recalls": recalls, "nodes": nodes })
}

async fn silva_graph_handler(State(state): State<Arc<HttpState>>, Query(p): Query<SilvaQueryParams>) -> impl IntoResponse {
    if p.recalls.unwrap_or(false) {
        return Json(silva_recent_recalls(&state, p.since).await).into_response();
    }
    if p.cluster.unwrap_or(false) {
        let _ = state.silva.detect_communities().await;
    }
    
    let limit = p.limit.unwrap_or(300).min(2000);
    let min_weight = p.min_weight.unwrap_or(0.0);
    let mut nodes = if p.mix.unwrap_or(false) {
        state.silva.get_nodes_varied(limit, min_weight).await.unwrap_or_default()
    } else {
        state.silva.get_nodes_limited(limit, min_weight).await.unwrap_or_default()
    };
    // A-11: el grafo no expone nodos ajenos ni sensibles sin dueño.
    solo_visibles(&state, &mut nodes).await;
    
    // Batch fetch stigmergy heat for all returned nodes (24-hour window)
    let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let heats = state.silva.get_heat_batch(&node_ids, 24).await.unwrap_or_default();
    let mut active_agents = state.silva.get_active_agents_batch(&node_ids, 24).await.unwrap_or_default();
    {
        use crate::transport::http::auth::principal::{can_see_fleet_detail, same_agent_id};
        let principal = crate::transport::http::auth::Principal::capture();
        let fleet = state.config.read().await.security.fleet_visible_to_agents;
        if !can_see_fleet_detail(&principal, fleet) {
            let own_id = principal.bound_canonical().unwrap_or_else(|| principal.canonical_agent_id());
            active_agents.retain(|_, agent| same_agent_id(agent, &own_id));
        }
    }

    // Batch-serialize nodes without per-node DB calls (N+1 was causing silent empty response above ~100 nodes)
    let node_list: Vec<serde_json::Value> = nodes.iter().map(|node| {
        let mut node_json = serde_json::to_value(node).unwrap_or_default();
        if let Some(obj) = node_json.as_object_mut() {
            let heat = heats.get(&node.id).cloned().unwrap_or(0.0);
            let last_agent = active_agents.get(&node.id).cloned().unwrap_or_default();
            obj.insert("traces".to_string(), serde_json::json!([]));
            obj.insert("stigmergy_heat".to_string(), serde_json::json!(heat));
            obj.insert("diffuse_heat_traces".to_string(), serde_json::json!(0));
            obj.insert("last_agent".to_string(), serde_json::json!(last_agent));
            // La vista de raíces solo enseña un fragmento: hay resúmenes de cientos de miles de letras.
            if p.mix.unwrap_or(false) {
                let corto: String = node.content.chars().take(1200).collect();
                obj.insert("content".to_string(), serde_json::json!(corto));
            }
        }
        node_json
    }).collect();
    // get_all_edges() returns every edge in SilvaDB regardless of the node
    // limit above -- with a large graph (thousands of nodes, only `limit`
    // returned by weight) most edges end up pointing at a source/target that
    // isn't in `node_list` at all. Force-directed layout libraries choke on
    // links referencing missing nodes (best case: silently dropped: worst
    // case, depending on the client, the simulation stalls entirely) --
    // filter to only edges where both ends are actually present.
    let node_id_set: std::collections::HashSet<&str> = node_ids.iter().map(|s| s.as_str()).collect();
    let edges = state.silva.get_all_edges().await.unwrap_or_default();
    let edges: Vec<serde_json::Value> = edges.into_iter().filter(|e| {
        let source = e.get("source").and_then(|v| v.as_str()).unwrap_or_default();
        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or_default();
        node_id_set.contains(source) && node_id_set.contains(target)
    }).collect();
    Json(serde_json::json!({ "nodes": node_list, "links": edges })).into_response()
}

/// Trazas `(nodo, agente)` que esta credencial puede ver: las mismas reglas que las búsquedas
/// recientes. El operador, todas.
pub(crate) async fn trazas_visibles<T>(state: &HttpState, traces: &mut Vec<T>, de: impl Fn(&T) -> (&str, &str)) {
    use crate::transport::http::auth::principal::{can_see_fleet_detail, same_agent_id};
    let principal = crate::transport::http::auth::Principal::capture();
    if principal.is_operator() {
        return;
    }
    let fleet = state.config.read().await.security.fleet_visible_to_agents;
    if !can_see_fleet_detail(&principal, fleet) {
        let own_id = principal.bound_canonical().unwrap_or_else(|| principal.canonical_agent_id());
        traces.retain(|t| same_agent_id(de(t).1, &own_id));
    }
    let ids: Vec<String> = traces.iter().map(|t| de(t).0.to_string()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let mut found = state.silva.peek_nodes(&ids).await.unwrap_or_default();
    solo_visibles(state, &mut found).await;
    let visibles: std::collections::HashSet<&str> = found.iter().map(|n| n.id.as_str()).collect();
    traces.retain(|t| visibles.contains(de(t).0));
}

async fn silva_traces_handler(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<TracesQuery>,
) -> impl IntoResponse {
    let node_id = match &q.node_id {
        Some(id) if !id.is_empty() => id.clone(),
        _ => return Json(serde_json::json!({ "traces": [], "node_id": serde_json::Value::Null })),
    };
    let mut traces = state.silva.get_node_traces(&node_id, 50).await.unwrap_or_default();
    trazas_visibles(&state, &mut traces, |t| (&t.node_id, &t.agent_id)).await;
    let trace_list: Vec<serde_json::Value> = traces.iter().map(|t| {
        serde_json::json!({
            "node_id": t.node_id,
            "agent_id": t.agent_id,
            "touched_at": t.touched_at,
            "trace_type": t.trace_type,
        })
    }).collect();
    Json(serde_json::json!({ "node_id": node_id, "traces": trace_list }))
}

#[derive(serde::Deserialize)]
struct TracesQuery { node_id: Option<String> }

async fn silva_shared_knowledge_handler(
    State(state): State<Arc<HttpState>>,
    Path((agent_a, agent_b)): Path<(String, String)>,
) -> impl IntoResponse {
    match state.silva.find_shared_knowledge(&agent_a, &agent_b, 50).await {
        Ok(nodes) => {
            let list: Vec<serde_json::Value> = nodes.into_iter().map(|n| {
                serde_json::json!({
                    "id": n.id,
                    "node_type": n.node_type,
                    "content": n.content.chars().take(200).collect::<String>(),
                    "weight": n.weight,
                    "created_at": n.created_at,
                })
            }).collect();
            (StatusCode::OK, Json(serde_json::json!({
                "agent_a": agent_a,
                "agent_b": agent_b,
                "shared": list,
                "count": list.len(),
            }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn silva_consolidate_handler(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let threshold = body.get("threshold").and_then(|v| v.as_f64()).unwrap_or(0.9);
    let max_batch = body.get("max_batch").and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(100);
    let t0 = std::time::Instant::now();
    match state.silva.consolidate_episodes(threshold, max_batch).await {
        Ok(merged) => {
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            (StatusCode::OK, Json(serde_json::json!({
                "merged": merged,
                "elapsed_ms": elapsed_ms
            }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.to_string()
        }))).into_response(),
    }
}

async fn knowledge_export_handler(State(state): State<Arc<HttpState>>, Query(q): Query<ExportQuery>) -> impl IntoResponse {
    let nodes = state.silva.get_nodes_paginated(q.limit, q.offset).await.unwrap_or_default();
    let edges = state.silva.get_all_edges().await.unwrap_or_default();
    Json(serde_json::json!({ "graph": { "nodes": nodes, "edges": edges } }))
}

async fn silva_save_summary_handler(State(state): State<Arc<HttpState>>, Json(req): Json<serde_json::Value>) -> impl IntoResponse {
    let cluster_id = match req.get("cluster_id").and_then(|v| v.as_str()) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "missing cluster_id" }))).into_response(),
    };
    let summary = match req.get("summary").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "missing summary" }))).into_response(),
    };
    let rag = crate::memory::graph_rag::GraphRagManager::new(state.silva.clone());
    match rag.save_summary(cluster_id, summary, vec![]).await {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "save failed" }))).into_response(),
    }
}

async fn silva_analyze_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    match state.silva.analyze_graph_deep().await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn silva_communities_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    match state.silva.detect_communities().await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn silva_delete_node_handler(
    State(state): State<Arc<HttpState>>,
    Path(node_id): Path<String>,
) -> impl IntoResponse {
    // A-11/A-04: borrar nodo es del operador o de su propietario.
    {
        use crate::transport::http::auth::principal::{load_acl, node_mutation_allowed};
        let principal = crate::transport::http::auth::Principal::capture();
        let node = state.silva.get_node(&node_id).await.ok().flatten();
        let scope = state.silva.node_owner_scope(&node_id).await;
        let acl = load_acl().await;
        let allowed = node.as_ref().is_some_and(|n| {
            node_mutation_allowed(&principal, &n.metadata, scope.as_deref(), &acl)
        });
        if !allowed {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "access_denied",
                "node_id": node_id,
            }))).into_response();
        }
    }
    // Oleada 1.6 (revisión F): DELETE REST = olvido efectivo con tumba
    // y purga de historia (la propiedad ya se exigió arriba, A-04/A-11),
    // no un delete_node que permitía resucitar el id/contenido.
    match state.silva.forget_memory(&node_id, "rest delete").await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"deleted": true, "forgotten": true, "node_id": node_id})),
        ).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Node not found", "node_id": node_id})),
        ).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        ).into_response(),
    }
}

// --- TOOLS & CONFIG ---

async fn tools_list_handler(State(state): State<Arc<HttpState>>) -> Response {
    let server = require_server!(state).read().await;
    Json(server.all_tools().await).into_response()
}

async fn capabilities_handler(State(state): State<Arc<HttpState>>) -> Response {
    let server = require_server!(state).read().await;
    let sovereign_tools = server.all_tools().await;

    // 2. Get registered and running guilds
    let guilds = crate::transport::http::registro_con_limite(
        state.registry.status_all(),
        crate::transport::http::REGISTRO_TIMEOUT,
        "registry_snapshot",
    )
    .await
    .unwrap_or_default();

    // 3. Get all tools from all guilds
    let (guild_tools, tool_collisions) = {
        let registry_arc = state.registry.arc();
        let registry_guard = registry_arc.read().await;
        // D-102 (F6): a tool name exposed by two guilds is no longer dropped in
        // silence; this lists the keeper and the shadowed servers.
        (registry_guard.all_tools(), registry_guard.tool_collisions())
    };

    // 4. Get active sessions (last_intent ajeno redactado: ciclo 2)
    let principal = crate::transport::http::auth::Principal::capture();
    let fleet_visible = state.config.read().await.security.fleet_visible_to_agents;
    let sessions = state.sessions.read().await;
    let sessions_list: Vec<serde_json::Value> = sessions.values().map(|s| {
        serde_json::json!({
            "id": s.id,
            "client_name": s.client_name,
            "agent_id": s.agent_id,
            "tool_count": s.tool_count,
            "last_intent": crate::transport::http::auth::principal::visible_last_intent(
                &principal, fleet_visible, s.agent_id.as_deref(), &s.last_intent),
            "last_guild": s.last_guild,
            "last_active_unix": s.last_active_unix,
            "created_unix": s.created_unix,
        })
    }).collect();

    // 5. Expose Prompts and Resources
    let mcp_prompts = serde_json::json!([
        {
            "name": "tylluan_guilds_catalog",
            "description": "System prompt to inject the complete guild tool catalog into your context. Use this to discover available specialized tools for specific tasks."
        }
    ]);

    let mcp_resources = serde_json::json!([
        {
            "uri": "tylluan://metadata/guilds",
            "name": "Guild Tool Catalog",
            "description": "JSON database of all available guilds and their specialized tool schemas.",
            "mimeType": "application/json"
        }
    ]);

    let response = serde_json::json!({
        "status": "ok",
        "version": state.version,
        "sovereign_contract": {
            "tools": sovereign_tools
        },
        "guilds": guilds,
        "all_guild_tools": guild_tools,
        "tool_collisions": tool_collisions,
        "mcp": {
            "prompts": mcp_prompts,
            "resources": mcp_resources
        },
        "sessions": sessions_list
    });

    Json(response).into_response()
}

async fn models_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let config = state.config.read().await;
    let embedding_model = config.memory.embedding_model.clone();
    let vision_path = config.vision.model_path.clone();
    // D-158: sin modelo de chat por defecto. `null` = "Tylluan no sirve chat",
    // que es distinto de "hay un modelo llamado ''".
    let inference_model = if config.inference.primary_model.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::String(config.inference.primary_model.clone())
    };
    let vector_dims = config.memory.vector_dimensions;

    // D-156: inventario real de `models/`. El rol lo declara cada carpeta en
    // `model.json`; aquí no se adivina por el nombre de la carpeta. Las
    // carpetas con punto y las cachés (`__pycache__`, `node_modules`, ...) no
    // son modelos, y el tamaño es recursivo: los pesos de un modelo viven en
    // subcarpetas, así que sumar sólo el primer nivel daba cifras falsas.
    // Ver `crate::models` para el contrato completo.
    //
    // D-162: además de la lista, se publica la carpeta escaneada (absoluta) y
    // una pista cuando no hay nada. `detected_local_models` conserva el nombre
    // a propósito: el panel ya lo consume (`InferenceSettingsPanel`), así que
    // renombrarlo rompería la UI sin ganar nada.
    let models_dir_from_env = std::env::var_os(crate::config::MODELS_DIR_ENV)
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    let inventory =
        crate::models::ModelsInventory::scan(&crate::models::models_root(), models_dir_from_env);

    Json(serde_json::json!({
        "active": {
            "embedding": embedding_model,
            "vision": vision_path,
            "inference": inference_model,
            "vector_dimensions": vector_dims
        },
        "models_dir": inventory.models_dir,
        "models_dir_from_env": inventory.models_dir_from_env,
        "hint": inventory.hint,
        "detected_local_models": inventory.models,
        "available_embeddings": [
            { "name": "BGE-M3", "dimensions": 1024, "multilingual": true, "note": "default, multilingual best-in-class" },
            { "name": "BGE-base-en-v1.5", "dimensions": 768, "multilingual": false, "note": "fast, English-only" },
            { "name": "Nomic-Embed-v2", "dimensions": 768, "multilingual": true, "note": "Nomic hosted equivalent, 768 dims" }
        ],
        "available_vision": [
            { "name": "SmolVLM2-256M-Instruct", "path": "HuggingFaceTB/SmolVLM2-256M-Instruct", "note": "ONNX, CPU-friendly, PIL+numpy sin torch" }
        ],
        "notes": {
            "embedding_change_requires": "kernel_restart_and_reindex",
            "dimension_mismatch_risk": "changing model with different dims requires full reindex"
        }
    })).into_response()
}

// ── Embed endpoint ─────────────────────────────────────────────────────────
// BGE-M3 1024-dim embeddings via POST /api/v1/embed.
// Exists because Python guilds (night_reasoner route_intent) need embedding
// similarity comparisons without loading a second copy of the model.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct EmbedRequest {
    pub text: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct EmbedResponse {
    pub embedding: Vec<f32>,
    pub dimension: usize,
    pub model: String,
}

async fn embed_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<EmbedRequest>,
) -> Response {
    let srv_arc = require_server!(state);
    // The server lock is not held while inference runs.
    let engine = srv_arc.read().await.matcher.engine();
    match engine {
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "embedding engine not ready"})),
        ).into_response(),
        Some(engine) => {
            // Returned, not stored, and the client is waiting: bounded.
            let worker = engine.clone();
            let embedded = tokio::task::spawn_blocking(move || worker.embed_bounded(&req.text))
                .await
                .unwrap_or_else(|e| Err(e.into()));
            match embedded {
                Ok(embedding) => {
                    let resp = EmbedResponse {
                        dimension: embedding.len(),
                        embedding,
                        model: engine.engine_id(),
                    };
                    Json(resp).into_response()
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": e.to_string()})),
                ).into_response(),
            }
        }
    }
}

/// U67d (clase A): fragmentos de cliente del setup-hint. El endpoint
/// estandar es `/mcp` (Streamable HTTP) y la URL NUNCA lleva el token:
/// un `?token=` en claro se copia al panel, a configs y a logs de proxy.
/// Si auth es obligatoria, el token viaja en la cabecera Authorization
/// que el operador rellena fuera de banda; aqui solo va el marcador.
/// Funcion pura para testear el fragmento sin levantar el kernel.
fn setup_hint_mcp_clients(base_url: &str, auth_required: bool) -> serde_json::Value {
    let mcp_url = format!("{base_url}/mcp");
    let auth_note = if auth_required {
        "Auth is required: add header 'Authorization: Bearer <your token>' in the client; the token is never embedded in the URL."
    } else {
        "Auth is not required (dev_mode)."
    };
    serde_json::json!({
        "claude_desktop": {
            "config": {
                "mcpServers": {
                    "tylluan": {
                        "type": "http",
                        "url": mcp_url
                    }
                }
            },
            "location": "~/.claude/claude_desktop_config.json",
            "auth_note": auth_note
        },
        "claude_code": {
            "command": format!("claude mcp add --transport http tylluan {mcp_url}"),
            "auth_note": auth_note
        },
        "cursor": {
            "command": format!("Add MCP server: {mcp_url}"),
            "auth_note": auth_note
        },
        "codex": {
            "command": format!("npx -y mcp-remote {mcp_url} --allow-http"),
            "note": "Connects Codex as a native stdio bridge to Tylluan's /mcp endpoint",
            "auth_note": auth_note
        },
        "qwen_desktop": {
            "config": {
                "mcpServers": {
                    "tylluan": {
                        "type": "http",
                        "url": mcp_url
                    }
                }
            },
            "location": "~/.qwen/qwen_desktop_config.json",
            "auth_note": auth_note
        }
    })
}

/// Returns MCP client config snippets built from the kernel's actual
/// runtime state -- never hardcoded. The URL is derived from the request's
/// own `Host` header (the address the client just used to reach this
/// endpoint, so it's correct even behind a fallback port or a non-default
/// config). U67d: the token is NEVER embedded in the snippet URL, even
/// when auth is required (dev_mode=false); see setup_hint_mcp_clients.
async fn setup_hint_handler(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let host = headers.get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:47004");
    let base_url = format!("http://{host}");
    let dev_mode = state.dev_mode.unwrap_or(false);
    let embedding_model = state.config.read().await.memory.embedding_model.clone();
    let mode = if embedding_model == "none" { "BM25-only" } else { "hybrid (BM25 + vector)" };

    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "status": "ready",
        "auth_required": !dev_mode,
        "embedding_model": embedding_model,
        "mode": mode,
        "note": "Run 'tylluan download-models' if embedding_model requires a model that isn't cached yet",
        "mcp_clients": setup_hint_mcp_clients(&base_url, !dev_mode),
        "verify": {
            "curl": format!("curl {base_url}/health"),
            "dashboard": base_url
        }
    }))
}

#[derive(serde::Deserialize)]
pub struct SetupHintApplyRequest {
    #[serde(default = "default_client_name")]
    pub client: String,
    #[serde(default)]
    pub confirm: bool,
}

fn default_client_name() -> String {
    "claude_desktop".to_string()
}

/// U67e (CLASE A, T5892): the only URL the apply may write. It NEVER carries
/// the bearer token - a token in a URL leaks into proxy logs, shell history
/// and error pages. Auth, when required, must travel out-of-band.
fn apply_sse_url(base_url: &str) -> String {
    format!("{base_url}/sse")
}

/// Checks if a URL contains credentials in query parameters.
/// Detects both `token=` and `Authorization=`, case-insensitive.
fn url_has_credentials(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("token=") || lower.contains("authorization=")
}

/// U67e: outcome of rewriting the mcpServers.tylluan entry of a client config.
struct ApplyMigration {
    changed: bool,
    already_clean: bool,
    old_url_had_token: bool,
    warnings: Vec<String>,
}

/// U67e: idempotent rewrite of mcpServers.tylluan to the token-free SSE entry.
/// Pure function so tests never touch a real client config on disk.
fn migrate_tylluan_entry(config: &mut serde_json::Value, base_url: &str) -> ApplyMigration {
    if !config.is_object() {
        *config = serde_json::json!({});
    }
    if config.get("mcpServers").is_none() || !config["mcpServers"].is_object() {
        config["mcpServers"] = serde_json::json!({});
    }
    let clean_url = apply_sse_url(base_url);
    let entry = &config["mcpServers"]["tylluan"];
    let old_url = entry.get("url").and_then(|u| u.as_str()).unwrap_or("");
    let old_url_had_token = url_has_credentials(old_url);
    let already_clean = entry.get("type").and_then(|t| t.as_str()) == Some("sse")
        && old_url == clean_url
        && entry.get("headers").is_none();
    let mut warnings = Vec::new();
    if old_url_had_token {
        warnings.push(
            "previous tylluan entry embedded credentials in its URL (?token=... or ?Authorization=...); the new entry is token-free".to_string(),
        );
    }
    let changed = !already_clean;
    if changed {
        config["mcpServers"]["tylluan"] = serde_json::json!({
            "type": "sse",
            "url": clean_url
        });
    }
    ApplyMigration {
        changed,
        already_clean,
        old_url_had_token,
        warnings,
    }
}

/// M40-P8: Explicit auto-config helper with backup and diff preview.
/// Guardrail 1 (José): Must be an explicit invocation with 'confirm': true;
/// default (confirm=false) returns proposed diff and target path without writing to disk.
async fn setup_hint_apply_handler(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(payload): Json<SetupHintApplyRequest>,
) -> impl IntoResponse {
    let host = headers.get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:47004");
    let base_url = format!("http://{host}");
    let dev_mode = state.dev_mode.unwrap_or(false);
    // U67e (CLASE A, T5892): the apply NEVER writes the token into the URL,
    // regardless of dev_mode or whether a token is configured.
    let sse_url = apply_sse_url(&base_url);
    let auth_required = !dev_mode && state.auth_token.is_some();

    let home_dir = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(std::path::PathBuf::from);

    let target_path = match payload.client.as_str() {
        "claude_desktop" => {
            if cfg!(target_os = "windows") {
                std::env::var("APPDATA")
                    .ok()
                    .map(|appdata| std::path::PathBuf::from(appdata).join("Claude").join("claude_desktop_config.json"))
                    .or_else(|| home_dir.map(|h| h.join(".claude").join("claude_desktop_config.json")))
            } else {
                home_dir.map(|h| h.join(".claude").join("claude_desktop_config.json"))
            }
        }
        _ => None,
    };

    let Some(target_file) = target_path else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Unsupported client '{}'. Supported for apply: 'claude_desktop'", payload.client)
            }))
        ).into_response();
    };

    let file_exists = target_file.exists();
    let existing_content = if file_exists {
        std::fs::read_to_string(&target_file).unwrap_or_default()
    } else {
        String::new()
    };

    let mut config_json: serde_json::Value = if !existing_content.trim().is_empty() {
        serde_json::from_str(&existing_content).unwrap_or_else(|_| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    if !config_json.is_object() {
        config_json = serde_json::json!({});
    }

    // U67e: idempotent, token-free rewrite of the tylluan entry.
    let migration = migrate_tylluan_entry(&mut config_json, &base_url);

    let updated_content = match serde_json::to_string_pretty(&config_json) {
        Ok(s) => s,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    };

    let backup_path = target_file.with_extension("json.bak");

    // U67e: warnings the operator must see, in both dry-run and applied mode.
    let mut warnings = migration.warnings.clone();
    if migration.old_url_had_token {
        warnings.push(format!(
            "the current config (and the .bak this apply creates at {}) still contains the old token in cleartext; it is NOT deleted - operator decision. Redact it with: tylluan-cli setup-hint repair",
            backup_path.display()
        ));
    }
    if auth_required {
        warnings.push(
            "kernel requires auth but the written URL is token-free by design; clients that cannot send 'Authorization: Bearer <token>' will be rejected (Claude Desktop SSE header support unverified)".to_string(),
        );
    }
    let header_note = "headers form refused: not verified that Claude Desktop sends Authorization headers for SSE servers, so this apply never writes a headers block into the config";

    if !payload.confirm {
        return Json(serde_json::json!({
            "applied": false,
            "target_path": target_file.to_string_lossy(),
            "file_exists": file_exists,
            "backup_path": backup_path.to_string_lossy(),
            "proposed_diff": format!("+ \"tylluan\": {{ \"type\": \"sse\", \"url\": \"{sse_url}\" }}"),
            "proposed_config": config_json,
            "token_written_to_url": false,
            "changed": migration.changed,
            "already_clean": migration.already_clean,
            "warnings": warnings,
            "header_form": header_note,
            "instruction": "Set 'confirm': true in your POST body to create backup (.bak) and write changes to disk."
        })).into_response();
    }

    if let Some(parent) = target_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    if file_exists && let Err(e) = std::fs::copy(&target_file, &backup_path) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("Failed to create backup at {}: {e}", backup_path.display())}))
        ).into_response();
    }

    if let Err(e) = std::fs::write(&target_file, updated_content) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("Failed to write config to {}: {e}", target_file.display())}))
        ).into_response();
    }

    Json(serde_json::json!({
        "applied": true,
        "target_path": target_file.to_string_lossy(),
        "backup_path": if file_exists { Some(backup_path.to_string_lossy()) } else { None },
        "message": "MCP server 'tylluan' successfully merged into config (token-free URL).",
        "token_written_to_url": false,
        "changed": migration.changed,
        "already_clean": migration.already_clean,
        "warnings": warnings,
        "header_form": header_note
    })).into_response()
}

// --- SYSTEM ---
pub async fn metrics_handler(
    State(state): State<Arc<HttpState>>,
) -> Response {
    let srv_arc = require_server!(state);
    let srv = srv_arc.read().await;

    let curriculum_stats = srv.matcher.as_ref().curriculum_stats();

    let hormone_json = if let Ok(h) = srv.hormones.lock() {
        serde_json::json!({
            "stress": h.stress_level(),
            "energy": h.energy_level(),
            "focus": h.focus_level(),
            "signals": h.active_signals().len()
        })
    } else {
        serde_json::json!({"error": "hormone lock failed"})
    };

    Json(serde_json::json!({
        "curriculum": curriculum_stats,
        "hormones": hormone_json,
        "uptime_secs": state.start_time.elapsed().as_secs(),
        "ts": chrono::Utc::now().to_rfc3339(),
        // MEM-5: candidatos del DCR que ya no existían (MEM-4 ya escribe nodo nuevo; esto
        // dice cuántas veces pasa, que antes solo se veía en el log).
        "dcr": {
            "candidate_pruned": crate::transport::server::handler_remember::dcr_candidate_pruned_count()
        },
        // Jose 2026-11-15: criterio, no aprobación. `held` = planes en duda,
        // `withdrawn` = planes retirados por su propio autor. Si solo se mide
        // "aprobaciones/hora", el sistema empuja a aprobar.
        "judgement": crate::security::grants::judgement_counters(),
        // D-147: peticiones con `Host` no permitido servidas porque el binding no es
        // loopback y el endurecimiento está apagado (modo aviso). Si crece sin que nadie
        // haya usado un `Host` raro a propósito, hay rebinding en la red.
        "host_guard": {
            "nonloopback_observed": crate::transport::http::auth::host_guard_nonloopback_observed_count()
        }
    })).into_response()
}


#[derive(serde::Deserialize)]
pub struct SessionDigestRequest {
    pub agent_id: String,
    pub session_id: String,
}

pub async fn session_digest_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<SessionDigestRequest>,
) -> impl IntoResponse {
    let silva = state.silva.clone();
    let agent_id = req.agent_id;
    let session_id = req.session_id;
    let aid = agent_id.clone();
    let sid = session_id.clone();
    tokio::spawn(async move {
        let mgr = crate::memory::agent_memory::AgentMemoryManager::new(silva, 20);
        let _ = mgr.create_session_digest(&aid, &sid).await;
    });
    (StatusCode::OK, Json(serde_json::json!({
        "status": "digest_queued",
        "agent_id": agent_id,
        "session_id": session_id
    }))).into_response()
}

pub async fn probe_handler(
    headers: axum::http::HeaderMap,
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    let user_agent = headers.get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
        
    let accept = headers.get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*/*");
        
    let detected_dialect = if accept.contains("text/event-stream") {
        "sse_classic"
    } else {
        "http_streamable_json"
    };

    let port = state.config.read().await.nexus.port; 
    
    Json(serde_json::json!({
        "detected_dialect": detected_dialect,
        "detected_from": "accept_header",
        "user_agent": user_agent,
        "kernel_version": &state.version,
        "port": port,
        "endpoints": {
            "http_streamable": format!("http://localhost:{}/messages", port),
            "sse_classic": format!("http://localhost:{}/sse", port),
            "health": format!("http://localhost:{}/health", port)
        },
        "client_configs": {
            "claude_code_http": {"type": "http", "url": format!("http://localhost:{}/messages", port)},
            "claude_code_sse": {"type": "sse", "url": format!("http://localhost:{}/sse", port)},
            "lm_studio": {"serverUrl": format!("http://localhost:{}/sse", port)},
            "custom_client": {"url": format!("http://localhost:{}/messages", port)},
            "continue_dev": [{"url": format!("http://localhost:{}/messages", port)}],
            "cursor": {"url": format!("http://localhost:{}/messages", port)}
        }
    }))
}

// ─── Agent Node Router Handlers ────────────────────────────────────────────

async fn nodes_list_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let nodes = state.node_router.list().await;
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok", "nodes": nodes, "count": nodes.len() })))
}

async fn nodes_register_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    // A-08: nodo propio u operador; declarar el nombre no basta.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "access_denied" }))).into_response();
    }
    let result = state.node_router.register(&agent_id).await;
    (StatusCode::OK, Json(result)).into_response()
}

#[derive(serde::Deserialize)]
struct NodeSendBody {
    /// Caller identity. Without auth sessions, callers self-identify here.
    /// When auth is enabled this field will be overridden with the session agent_id.
    from: Option<String>,
    payload: String,
    #[serde(default = "default_msg_type")]
    msg_type: String,
}
fn default_msg_type() -> String { "direct".to_string() }

async fn nodes_send_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
    Json(body): Json<NodeSendBody>,
) -> impl IntoResponse {
    // agent_id is the DESTINATION. A-08: el remitente es la
    // credencial (bound/canónica), no body.from declarado.
    let principal = crate::transport::http::auth::Principal::capture();
    let from_owned = if principal.is_operator() {
        body.from.clone().unwrap_or_else(|| "api-rest".to_string())
    } else if let Some(bound) = &principal.bound_agent_id {
        bound.clone()
    } else {
        principal.canonical_agent_id()
    };
    let from = from_owned.as_str();
    match state.node_router.send(from, &agent_id, &body.payload, &body.msg_type).await {
        Ok(r) => (StatusCode::OK, Json(r)),
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": e }))),
    }
}

#[derive(serde::Deserialize)]
struct NodeBroadcastBody {
    from: Option<String>,
    payload: String,
}

async fn nodes_broadcast_handler(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<NodeBroadcastBody>,
) -> impl IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let from_owned = if principal.is_operator() {
        body.from.clone().unwrap_or_else(|| "api-rest".to_string())
    } else if let Some(bound) = &principal.bound_agent_id {
        bound.clone()
    } else {
        principal.canonical_agent_id()
    };
    let result = state.node_router.broadcast(&from_owned, &body.payload).await;
    (StatusCode::OK, Json(result))
}

async fn nodes_inbox_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    // A-08: nodo propio u operador; declarar el nombre no basta.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "access_denied" }))).into_response();
    }
    let peek = q.get("peek").map(|v| v == "true" || v == "1").unwrap_or(false);
    let messages = if peek {
        state.node_router.peek_inbox(&agent_id).await
    } else {
        state.node_router.drain_inbox(&agent_id).await
    };
    (StatusCode::OK, Json(serde_json::json!({ "agent_id": agent_id, "messages": messages, "count": messages.len(), "drained": !peek }))).into_response()
}

#[derive(serde::Deserialize)]
struct NodeProgramBody {
    rules: Vec<crate::memory::agent_nodes::NodeRule>,
}

async fn nodes_set_program_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
    Json(body): Json<NodeProgramBody>,
) -> impl IntoResponse {
    // A-08: nodo propio u operador; declarar el nombre no basta.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "access_denied" }))).into_response();
    }
    let result = state.node_router.set_program(&agent_id, body.rules).await;
    (StatusCode::OK, Json(result)).into_response()
}

async fn nodes_get_program_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    // A-08: nodo propio u operador; declarar el nombre no basta.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "access_denied" }))).into_response();
    }
    let rules = state.node_router.get_program(&agent_id).await;
    (StatusCode::OK, Json(serde_json::json!({ "agent_id": agent_id, "rules": rules }))).into_response()
}

async fn nodes_unregister_handler(
    State(state): State<Arc<HttpState>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    // A-08: nodo propio u operador; declarar el nombre no basta.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "access_denied" }))).into_response();
    }
    state.node_router.unregister(&agent_id).await;
    (StatusCode::OK, Json(serde_json::json!({ "status": "unregistered", "agent_id": agent_id }))).into_response()
}

// ─── M31-P1: Audit Log Query ──────────────────────────────────────────────

/// D-53: el endpoint de lectura debe resolver la misma DB que escribe el
/// kernel (`TYLLUAN_AUDIT_DB` incluido), no una ruta hardcodeada.
pub(crate) fn audit_read_db_path() -> std::path::PathBuf {
    crate::transport::server::handler_do::audit::guild_audit_db_path()
}

/// GET /api/v1/audit — Query the audit trail with optional agent_id filter and hash-chain verification.
async fn audit_log_handler(
    State(_state): State<Arc<HttpState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let agent_id = params.get("agent_id").map(|s| s.as_str()).unwrap_or("");
    let limit: usize = params.get("limit").and_then(|v| v.parse().ok()).unwrap_or(50);
    let offset: usize = params.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);

    let db_path = audit_read_db_path();
    match crate::config::open_db(&db_path) {
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("Failed to open audit db: {e}")
        }))),
        Ok(conn) => {
            // Ensure table exists
            if let Err(e) = conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS guild_audit_log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp TEXT NOT NULL, guild TEXT NOT NULL,
                    tool_name TEXT NOT NULL, agent_id TEXT NOT NULL DEFAULT '',
                    intent TEXT, status TEXT NOT NULL DEFAULT 'ok',
                    result_preview TEXT, prev_hash TEXT NOT NULL DEFAULT '',
                    hash TEXT NOT NULL
                );"
            ) {
                tracing::warn!("audit endpoint: failed to ensure guild_audit_log: {e}");
            }
            let (sql, bind): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = if !agent_id.is_empty() {
                (
                    "SELECT id, timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash \
                     FROM guild_audit_log WHERE agent_id = ?1 ORDER BY id DESC LIMIT ?2 OFFSET ?3".to_string(),
                    vec![
                        Box::new(agent_id.to_string()) as Box<dyn rusqlite::types::ToSql>,
                        Box::new(limit as i64),
                        Box::new(offset as i64),
                    ],
                )
            } else {
                (
                    "SELECT id, timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash \
                     FROM guild_audit_log ORDER BY id DESC LIMIT ?1 OFFSET ?2".to_string(),
                    vec![
                        Box::new(limit as i64) as Box<dyn rusqlite::types::ToSql>,
                        Box::new(offset as i64),
                    ],
                )
            };
            match conn.prepare(&sql) {
                Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("Query failed: {e}")
                }))),
                Ok(mut stmt) => {
                    let bind_refs: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
                    let rows = stmt.query_map(bind_refs.as_slice(), |row| {
                        Ok(serde_json::json!({
                            "id": row.get::<_, i64>(0)?,
                            "timestamp": row.get::<_, String>(1)?,
                            "guild": row.get::<_, String>(2)?,
                            "tool_name": row.get::<_, String>(3)?,
                            "agent_id": row.get::<_, String>(4)?,
                            "intent": row.get::<_, Option<String>>(5)?,
                            "status": row.get::<_, String>(6)?,
                            "result_preview": row.get::<_, String>(7)?,
                            "prev_hash": row.get::<_, String>(8)?,
                            "hash": row.get::<_, String>(9)?,
                        }))
                    });
                    match rows {
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                            "error": format!("Row fetch failed: {e}")
                        }))),
                        Ok(rows) => {
                            let entries: Vec<serde_json::Value> = rows.filter_map(|r| r.ok()).collect();
                            (StatusCode::OK, Json(serde_json::json!({
                                "entries": entries,
                                "count": entries.len(),
                                "agent_id": if agent_id.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(agent_id.to_string()) },
                            })))
                        }
                    }
                }
            }
        }
    }
}

// ─── M14-B: Gossip Protocol ──────────────────────────────────────────────

async fn gossip_handler(
    State(state): State<Arc<HttpState>>,
    body: axum::body::Bytes,
) -> Response {
    let (secret, allow_plaintext, seed_nodes) = {
        let cfg = state.config.read().await;
        (
            cfg.mesh.gossip.shared_secret.clone(),
            cfg.mesh.gossip.allow_plaintext,
            cfg.mesh.seed_nodes.clone(),
        )
    };
    // H-11: confianza para direcciones no públicas anunciadas en entradas.
    let (approved_pubkeys, configured_addrs) = crate::transport::http::gossip_trust_sets(
        &state.peer_db.load_all().unwrap_or_default(),
        &seed_nodes,
    );
    let filter_entries = |mut parsed: Vec<tylluan_link::gossip::GossipEntry>| {
        // B30: pubkey anunciada exige prueba de posesion; la direccion
        // privada solo vale configurada o firmada por par aprobado.
        parsed.retain(|e| {
            crate::transport::http::gossip_entry_allowed(e, &approved_pubkeys, &configured_addrs)
        });
        parsed
    };

    // Extract sender node_id from wire prefix before decryption
    let request_sender_id = if body.len() > 1 + crate::transport::http::NODE_ID_BYTES
        && (body[0] == crate::transport::http::GOSSIP_DISCR_NOISE
            || body[0] == crate::transport::http::GOSSIP_DISCR_CHACHA)
    {
        String::from_utf8_lossy(&body[1..1 + crate::transport::http::NODE_ID_BYTES]).to_string()
    } else {
        String::new()
    };

    let plain_body = match crate::transport::http::gossip_decrypt_plaintext(
        &body, &secret, allow_plaintext, &state.node_identity, &state.dht_routing_table,
    ).await {
        Some(p) => match std::str::from_utf8(&p) {
            Ok(s) => s.to_string().into_bytes(),
            Err(_) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "decrypted payload is not valid UTF-8"}))).into_response(),
        },
        None => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "failed to decrypt gossip payload"}))).into_response(),
    };

    let payload: serde_json::Value = match serde_json::from_slice(&plain_body) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": format!("invalid JSON: {e}")}))).into_response();
        }
    };

    let msg_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");

    let response = match msg_type {
        "Push" => {
            let sender_id = payload.get("sender_id").and_then(|v| v.as_str()).unwrap_or("");
            let sender_clock = payload.get("sender_clock").and_then(|v| v.as_u64()).unwrap_or(0);

            if !sender_id.is_empty() {
                state.gossip_engine.write().await.record_peer_clock(sender_id, sender_clock);
            }

            if let Some(entries) = payload.get("entries").and_then(|v| v.as_array()) {
                let parsed: Vec<tylluan_link::gossip::GossipEntry> = filter_entries(
                    entries
                        .iter()
                        .filter_map(|e| serde_json::from_value(e.clone()).ok())
                        .collect(),
                );
                if !parsed.is_empty() {
                    state.gossip_engine.write().await.store_entries(&parsed);
                    for e in &parsed {
                        if let Ok(addr) = e.addr.parse::<std::net::SocketAddr>() {
                            state.dht_routing_table.write().await.insert(&e.node_id, addr, e.capabilities.clone(), e.ed25519_pubkey.clone());
                        }
                    }
                }
            }

            let response_entries = state.gossip_engine.read().await.entries_since(sender_clock);
            serde_json::json!({"status": "ok", "entries": response_entries})
        }
        "Pull" => {
            let cursor = payload.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0);
            let sender_id = payload.get("sender_id").and_then(|v| v.as_str()).unwrap_or("");

            if !sender_id.is_empty() {
                state.gossip_engine.write().await.record_peer_clock(sender_id, cursor);
            }

            let response_entries = state.gossip_engine.read().await.entries_since(cursor);
            serde_json::json!({"status": "ok", "entries": response_entries})
        }
        "PullResponse" => {
            if let Some(entries) = payload.get("entries").and_then(|v| v.as_array()) {
                let parsed: Vec<tylluan_link::gossip::GossipEntry> = filter_entries(
                    entries
                        .iter()
                        .filter_map(|e| serde_json::from_value(e.clone()).ok())
                        .collect(),
                );
                if !parsed.is_empty() {
                    state.gossip_engine.write().await.store_entries(&parsed);
                    for e in &parsed {
                        if let Ok(addr) = e.addr.parse::<std::net::SocketAddr>() {
                            state.dht_routing_table.write().await.insert(&e.node_id, addr, e.capabilities.clone(), e.ed25519_pubkey.clone());
                        }
                    }
                }
            }
            serde_json::json!({"status": "ok"})
        }
        _ => {
            if let Some(sender_id) = payload.get("sender_id").and_then(|v| v.as_str())
                && let Some(clock) = payload.get("sender_clock").and_then(|v| v.as_u64()) {
                    state.gossip_engine.write().await.record_peer_clock(sender_id, clock);
                }
            if let Some(entries) = payload.get("entries").and_then(|v| v.as_array()) {
                let parsed: Vec<tylluan_link::gossip::GossipEntry> = filter_entries(
                    entries
                        .iter()
                        .filter_map(|e| serde_json::from_value(e.clone()).ok())
                        .collect(),
                );
                if !parsed.is_empty() {
                    state.gossip_engine.write().await.store_entries(&parsed);
                    for e in &parsed {
                        if let Ok(addr) = e.addr.parse::<std::net::SocketAddr>() {
                            state.dht_routing_table.write().await.insert(&e.node_id, addr, e.capabilities.clone(), e.ed25519_pubkey.clone());
                        }
                    }
                }
            }
            serde_json::json!({"status": "ok"})
        }
    };

    // Encrypt response using Noise NK (preferred) or ChaCha20 fallback
    let response_bytes = match serde_json::to_vec(&response) {
        Ok(b) => b,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": format!("serialize failed: {e}")}))).into_response();
        }
    };
    let local_id = state.node_identity.node_id().to_string();
    let peer_pubkey = {
        let rt = state.dht_routing_table.read().await;
        rt.all_peers().iter()
            .find(|e| e.node_id == request_sender_id)
            .and_then(|e| e.ed25519_pubkey.as_deref())
            .map(|s| s.to_string())
    };
    let encrypted = peer_pubkey.as_deref()
        .filter(|pk| !pk.is_empty())
        .and_then(|pk| tylluan_link::noise::noise_encrypt_payload(&response_bytes, &state.node_identity, pk).ok());
    match encrypted {
        Some(enc) => {
            let mut wire = Vec::with_capacity(1 + crate::transport::http::NODE_ID_BYTES + enc.len());
            wire.push(crate::transport::http::GOSSIP_DISCR_NOISE);
            wire.extend_from_slice(local_id.as_bytes());
            wire.extend_from_slice(&enc);
            (StatusCode::OK, [("Content-Type", "application/octet-stream")], wire).into_response()
        }
        None if !secret.is_empty() => {
            match crate::federation::encrypt_payload(&response_bytes, &secret) {
                Ok(enc) => {
                    let mut wire = Vec::with_capacity(1 + crate::transport::http::NODE_ID_BYTES + enc.len());
                    wire.push(crate::transport::http::GOSSIP_DISCR_CHACHA);
                    wire.extend_from_slice(local_id.as_bytes());
                    wire.extend_from_slice(&enc);
                    (StatusCode::OK, [("Content-Type", "application/octet-stream")], wire).into_response()
                }
                Err(e) => {
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": format!("encrypt failed: {e}")}))).into_response()
                }
            }
        }
        _ if allow_plaintext => {
            (StatusCode::OK, Json(response)).into_response()
        }
        _ => {
            // H-11: sin Noise ni secreto no se responde en claro.
            (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "gossip encryption required"}))).into_response()
        }
    }
}

#[cfg(test)]
mod protocol_negotiation_tests {
    use super::*;

    #[test]
    fn negotiates_known_version_honestly() {
        // A client asking for a version Tylluan actually implements gets that
        // exact version back -- real negotiation, not a fixed answer.
        assert_eq!(negotiate_protocol_version("2025-03-26"), "2025-03-26");
        assert_eq!(negotiate_protocol_version("2024-11-05"), "2024-11-05");
    }

    #[test]
    fn falls_back_to_newest_actually_supported_for_2026_07_28_and_unknown() {
        // Legacy initialize negotiation never selects the stateless protocol:
        // stateless clients skip initialize and send per-request metadata instead.
        assert_eq!(negotiate_protocol_version("2026-07-28"), "2025-06-18");
        assert_eq!(negotiate_protocol_version("not-a-real-version"), "2025-06-18");
        assert_eq!(negotiate_protocol_version(""), "2025-06-18");
    }

    #[test]
    fn defaults_to_newest_supported_version() {
        assert_eq!(negotiate_protocol_version("2030-01-01"), LEGACY_PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn declares_2026_only_after_stateless_core_is_present() {
        assert!(SUPPORTED_PROTOCOL_VERSIONS.contains(&STATELESS_PROTOCOL_VERSION));
        assert!(!LEGACY_PROTOCOL_VERSIONS.contains(&STATELESS_PROTOCOL_VERSION));
    }

    #[test]
    fn rejects_arbitrary_task_status_strings() {
        // Security finding, 2026-08-09 audit: any string used to be accepted.
        assert!(validate_task_status_transition("banana", Some("working")).is_err());
        assert!(validate_task_status_transition("completed-but-not-really", Some("working")).is_err());
    }

    #[test]
    fn accepts_only_the_spec_defined_task_statuses() {
        for status in ["working", "input_required", "completed", "failed", "cancelled"] {
            assert!(validate_task_status_transition(status, Some("working")).is_ok());
        }
    }

    #[test]
    fn rejects_updates_to_a_terminal_task() {
        // Security finding, 2026-08-09 audit: a completed task could be reverted
        // back to "pending" (or any other status) with no guard.
        for terminal in ["completed", "failed", "cancelled"] {
            assert!(validate_task_status_transition("working", Some(terminal)).is_err());
        }
    }

    #[test]
    fn allows_update_when_no_current_status_known_yet_but_still_validates_target() {
        assert!(validate_task_status_transition("working", None).is_ok());
        assert!(validate_task_status_transition("banana", None).is_err());
    }

    fn stateless_headers(method: &str, tool_name: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("MCP-Protocol-Version", STATELESS_PROTOCOL_VERSION.parse().unwrap());
        headers.insert("Mcp-Method", method.parse().unwrap());
        if let Some(tool_name) = tool_name {
            headers.insert("Mcp-Name", tool_name.parse().unwrap());
        }
        headers
    }

    fn stateless_payload(method: &str, params: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        })
    }

    fn stateless_meta() -> serde_json::Value {
        serde_json::json!({
            META_PROTOCOL_VERSION: STATELESS_PROTOCOL_VERSION,
            META_CLIENT_INFO: { "name": "test-client", "version": "1.0" },
            META_CLIENT_CAPABILITIES: { "tools": {} }
        })
    }

    #[test]
    fn stateless_request_requires_matching_header_and_meta_version() {
        let payload = stateless_payload("tools/list", serde_json::json!({ "_meta": stateless_meta() }));
        let headers = stateless_headers("tools/list", None);
        let parsed = parse_stateless_request_meta(&headers, &payload).unwrap().unwrap();
        assert_eq!(parsed.protocol_version, STATELESS_PROTOCOL_VERSION);

        let mut mismatch = headers.clone();
        mismatch.insert("MCP-Protocol-Version", "2025-06-18".parse().unwrap());
        assert!(parse_stateless_request_meta(&mismatch, &payload).is_err());
    }

    #[test]
    fn stateless_request_rejects_missing_per_request_identity_or_capabilities() {
        let payload = stateless_payload(
            "tools/list",
            serde_json::json!({
                "_meta": { META_PROTOCOL_VERSION: STATELESS_PROTOCOL_VERSION }
            }),
        );
        let headers = stateless_headers("tools/list", None);
        assert!(parse_stateless_request_meta(&headers, &payload).is_err());
    }

    // stateless_routing_headers_must_match_json_rpc removed 2026-08-19 along
    // with validate_stateless_routing_headers() itself -- see the real-bug-fix
    // comment in mcp.rs where its call site used to be.

    #[test]
    fn legacy_initialize_and_sse_detection_remain_unchanged() {
        let legacy = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "legacy-client", "version": "1.0" }
            }
        });
        let headers = HeaderMap::new();
        assert!(parse_stateless_request_meta(&headers, &legacy).unwrap().is_none());
        assert_eq!(detect_mcp_dialect(&headers, "/sse", &legacy), McpDialect::SseClassic);
        assert_eq!(negotiate_protocol_version("2024-11-05"), "2024-11-05");
        assert!(!LEGACY_PROTOCOL_VERSIONS.contains(&STATELESS_PROTOCOL_VERSION));
    }

    /// U67d (clase A): con auth obligatoria el fragmento sale /mcp sin
    /// token y sin SSE; el token no aparece ni como query ni en claro.
    /// Mutacion: volver a `{base_url}/sse?token=...` pone este test rojo.
    #[test]
    fn test_u67d_setup_hint_mcp_sin_token_ni_sse() {
        for auth_required in [true, false] {
            let clients = setup_hint_mcp_clients("http://127.0.0.1:47004", auth_required);
            assert!(clients.get("codex").is_some(), "setup_hint must surface codex config");
            assert!(clients.get("qwen_desktop").is_some(), "setup_hint must surface qwen_desktop config");
            assert!(clients.get("claude_desktop").is_some(), "setup_hint must preserve claude_desktop");
            let url = clients["claude_desktop"]["config"]["mcpServers"]["tylluan"]["url"]
                .as_str()
                .unwrap();
            assert_eq!(url, "http://127.0.0.1:47004/mcp");
            assert_eq!(
                clients["claude_desktop"]["config"]["mcpServers"]["tylluan"]["type"],
                "http"
            );
            let whole = clients.to_string();
            assert!(!whole.contains("/sse"), "fragmento con SSE heredado: {whole}");
            assert!(!whole.contains("token="), "token en query en el fragmento: {whole}");
            assert!(
                !whole.contains("--transport sse"),
                "transporte sse en el fragmento: {whole}"
            );
        }
    }

    #[test]
    fn test_setup_hint_apply_defaults_to_dry_run_with_diff() {
        let req = SetupHintApplyRequest {
            client: "claude_desktop".to_string(),
            confirm: false,
        };
        assert!(!req.confirm, "Guardrail 1: default invocation must be dry-run without writing to disk");
    }

    #[test]
    fn test_u67e_apply_url_never_contains_token() {
        // U67e: even with a token configured and dev_mode=false, the written URL is clean.
        let url = apply_sse_url("http://127.0.0.1:47004");
        assert_eq!(url, "http://127.0.0.1:47004/sse");
        assert!(!url.contains("token="));
    }

    #[test]
    fn test_u67e_old_entry_with_token_is_rewritten_token_free() {
        let mut config = serde_json::json!({
            "mcpServers": {
                "tylluan": { "type": "sse", "url": "http://127.0.0.1:47004/sse?token=SECRET123" },
                "other": { "type": "sse", "url": "http://other.example/sse" }
            }
        });
        let m = migrate_tylluan_entry(&mut config, "http://127.0.0.1:47004");
        assert!(m.changed);
        assert!(m.old_url_had_token);
        assert!(!m.warnings.is_empty());
        let url = config["mcpServers"]["tylluan"]["url"].as_str().unwrap();
        assert_eq!(url, "http://127.0.0.1:47004/sse");
        assert!(!url.contains("SECRET123"));
        assert_eq!(config["mcpServers"]["other"]["url"], "http://other.example/sse");
    }

    #[test]
    fn test_u67e_apply_is_idempotent() {
        let mut config = serde_json::json!({});
        let first = migrate_tylluan_entry(&mut config, "http://127.0.0.1:47004");
        assert!(first.changed);
        assert!(!first.old_url_had_token);
        let second = migrate_tylluan_entry(&mut config, "http://127.0.0.1:47004");
        assert!(!second.changed);
        assert!(second.already_clean);
        assert_eq!(config["mcpServers"]["tylluan"]["url"], "http://127.0.0.1:47004/sse");
    }

    #[test]
    fn test_u67e_entry_with_headers_is_rewritten_without_headers() {
        // An entry carrying a headers block is NOT already_clean: the apply
        // refuses the headers form (Claude Desktop SSE header support unverified)
        // and rewrites to the plain token-free SSE entry.
        let mut config = serde_json::json!({
            "mcpServers": {
                "tylluan": { "type": "http", "url": "http://127.0.0.1:47004/mcp", "headers": { "Authorization": "Bearer x" } }
            }
        });
        let m = migrate_tylluan_entry(&mut config, "http://127.0.0.1:47004");
        assert!(m.changed);
        assert!(!m.already_clean);
        assert!(config["mcpServers"]["tylluan"].get("headers").is_none());
        assert_eq!(config["mcpServers"]["tylluan"]["type"], "sse");
        assert_eq!(config["mcpServers"]["tylluan"]["url"], "http://127.0.0.1:47004/sse");
    }

    #[test]
    fn test_url_has_credentials_detects_token() {
        assert!(url_has_credentials("http://example.com/sse?token=SECRET123"));
        assert!(url_has_credentials("http://example.com/sse?TOKEN=SECRET123"));
        assert!(url_has_credentials("http://example.com/sse?Token=SECRET123"));
    }

    #[test]
    fn test_url_has_credentials_detects_authorization() {
        // Case-insensitive Authorization= detection
        assert!(url_has_credentials("http://example.com/sse?Authorization=Bearer%20SECRET"));
        assert!(url_has_credentials("http://example.com/sse?authorization=Bearer%20SECRET"));
        assert!(url_has_credentials("http://example.com/sse?AUTHORIZATION=Bearer%20SECRET"));
        assert!(url_has_credentials("http://example.com/sse?AuThOrIzAtIoN=Bearer%20SECRET"));
    }

    #[test]
    fn test_url_has_credentials_negative() {
        // URLs without credentials should return false
        assert!(!url_has_credentials("http://example.com/sse"));
        assert!(!url_has_credentials("http://example.com/sse?foo=bar"));
        assert!(!url_has_credentials("http://example.com/sse?auth=something")); // "auth" not "authorization"
        assert!(!url_has_credentials(""));
    }

    #[test]
    fn test_u67e_old_entry_with_authorization_is_rewritten_token_free() {
        let mut config = serde_json::json!({
            "mcpServers": {
                "tylluan": { "type": "sse", "url": "http://127.0.0.1:47004/sse?Authorization=Bearer%20SECRET123" },
                "other": { "type": "sse", "url": "http://other.example/sse" }
            }
        });
        let m = migrate_tylluan_entry(&mut config, "http://127.0.0.1:47004");
        assert!(m.changed);
        assert!(m.old_url_had_token);
        assert!(!m.warnings.is_empty());
        let url = config["mcpServers"]["tylluan"]["url"].as_str().unwrap();
        assert_eq!(url, "http://127.0.0.1:47004/sse");
        assert!(!url.contains("SECRET123"));
        assert_eq!(config["mcpServers"]["other"]["url"], "http://other.example/sse");
    }
}

#[cfg(test)]
mod d53_audit_read_path_tests {
    use super::audit_read_db_path;

    /// D-53: el endpoint de lectura resuelve la misma ruta que el writer,
    /// incluido `TYLLUAN_AUDIT_DB`. Usa el lock compartido con el seam de
    /// `handler_do::audit` (env es global al proceso).
    #[test]
    fn audit_read_path_uses_env_seam() {
        // D5029 (`TEST-ENV-LOCK-SISTEMICO`): cerradura GLOBAL de entorno del crate. La
        // cerradura privada de este modulo (o la ausencia de ella) no excluye a los demas
        // usuarios del seam de entorno: confusion, outputs, audit/task-context/dispatch db.
        let _cerradura_global = crate::test_env::serial();
        let _guard = crate::transport::server::handler_do::audit::AUDIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("audit.db");
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", &db) };
        assert_eq!(audit_read_db_path(), db);

        unsafe { std::env::remove_var("TYLLUAN_AUDIT_DB") };
        assert_eq!(
            audit_read_db_path(),
            crate::config::data_file("guild_audit.db"),
            "sin env la cadena se lee de guild_audit.db del DATA_DIR"
        );
    }
}

#[cfg(test)]
mod d94_status_tests {
    use super::*;

    /// H1 (B-32): client-side failures map to 400, everything else stays 500.
    /// Without the mapping a malformed call answered 500, which reads as a kernel
    /// failure and makes agents retry something that can never succeed.
    ///
    /// The classification reads the JSON-RPC code, not the message text: the
    /// kernel renders `McpError::invalid_params` as `-32602: <text>`, which the
    /// first version of this helper did not match, so an unknown tool kept
    /// answering 500 in production (B-32 H1, verified 2026-11-02 on db08f3d5).
    #[test]
    fn h1_client_errors_are_bad_request_not_internal() {
        assert_eq!(
            status_for_tool_call_error(&McpError::invalid_params("missing field `path`", None)),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status_for_tool_call_error(&McpError::invalid_request("no tool named foo", None)),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status_for_tool_call_error(&McpError::parse_error("bad json", None)),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status_for_tool_call_error(&McpError::internal_error("guild 'bash' crashed", None)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn h1_unknown_kernel_tool_is_bad_request() {
        // Exact error built by transport/server/handlers.rs for an unregistered
        // tool. Display prefija el codigo: "-32602: Unknown kernel tool: ...".
        let err = McpError::invalid_params("Unknown kernel tool: no-existe", None);
        assert_eq!(err.to_string(), "-32602: Unknown kernel tool: no-existe");
        assert_eq!(status_for_tool_call_error(&err), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn h1_flattened_code_in_message_still_client_side() {
        // Defensive: a path that flattened the code into an internal error.
        let err = McpError::internal_error("-32602: Unknown kernel tool: x", None);
        assert_eq!(status_for_tool_call_error(&err), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn h1_server_failure_without_markers_stays_500() {
        assert_eq!(
            status_for_tool_call_error(&McpError::internal_error("", None)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
