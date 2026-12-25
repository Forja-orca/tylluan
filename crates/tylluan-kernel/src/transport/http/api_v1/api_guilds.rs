use axum::{
    Json,
    extract::{State, Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use std::sync::Arc;
use tylluan_link::dispatch::{GuildDispatchRequest, GuildDispatchResponse};
//
use crate::transport::http::{
    HttpState, GuildRequest, GuildRegisterRequest,
};
use rmcp::model::CallToolRequestParams;

pub async fn guilds_list_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    // D4999: el dashboard sondea este endpoint al arrancar; con el registro retenido se quedaba
    // esperando indefinidamente.
    Json(
        crate::transport::http::registro_con_limite(
            state.registry.status_all(),
            crate::transport::http::REGISTRO_TIMEOUT,
            "guilds/list",
        )
        .await
        .unwrap_or_default(),
    )
}

pub async fn guilds_health_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    Json(
        crate::transport::http::registro_con_limite(
            state.registry.status_all(),
            crate::transport::http::REGISTRO_TIMEOUT,
            "guilds/health",
        )
        .await
        .unwrap_or_default(),
    )
}

pub async fn guild_register_handler(State(state): State<Arc<HttpState>>, Json(req): Json<GuildRegisterRequest>) -> impl IntoResponse {
    state.registry.register(&req.name, &req.module_path, req.always_on.unwrap_or(false), req.timeout_ms).await;
    StatusCode::OK
}

pub async fn guild_request_handler(State(state): State<Arc<HttpState>>, Json(req): Json<GuildRequest>) -> impl IntoResponse {
    state.registry.ensure_running(&req.name).await.map(|_| StatusCode::OK).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

pub async fn guild_start_handler(State(state): State<Arc<HttpState>>, Path(name): Path<String>) -> impl IntoResponse {
    match state.registry.ensure_running(&name).await {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({"status":"ok","guild":name}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"status":"error","error":e.to_string()}))).into_response(),
    }
}

pub async fn guild_stop_handler(State(state): State<Arc<HttpState>>, Path(name): Path<String>) -> impl IntoResponse {
    match state.registry.kill_guild(&name).await {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({"status":"ok","guild":name}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"status":"error","error":e.to_string()}))).into_response(),
    }
}

pub async fn guild_reset_backoff_handler(State(state): State<Arc<HttpState>>, Path(name): Path<String>) -> impl IntoResponse {
    state.registry.reset_backoff(&name).await.map(|_| StatusCode::OK).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// C3: only `bash` and `filesystem` require the operator class on the direct
/// HTTP guild endpoint. Other guilds keep their agent-class behavior.
pub(crate) fn is_operator_only_guild(guild: &str) -> bool {
    matches!(guild, "bash" | "filesystem")
}

fn guild_call_is_operator_denied(guild: &str, auth: Option<crate::transport::http::auth::AclAuthKind>) -> bool {
    is_operator_only_guild(guild) && !crate::transport::http::auth::operator_gate_allows(auth)
}

pub async fn guild_tool_call_handler(State(state): State<Arc<HttpState>>, Path((guild, tool)): Path<(String, String)>, Json(mut args): Json<serde_json::Value>) -> impl IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let declared_agent = args
        .get("agent_id")
        .or_else(|| args.get("author_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let effective_agent = principal.effective_agent_id(declared_agent.as_deref());
    let auth_kind = crate::transport::http::auth::current_auth_kind();
    if guild_call_is_operator_denied(&guild, auth_kind) {
        let agent_id = effective_agent.as_str();
        crate::transport::server::handler_do::audit_or_warn_with_args(
            "c3_operator_required",
            &guild,
            &tool,
            agent_id,
            false,
            "direct HTTP guild call denied: bash/filesystem require operator class",
            0,
            false,
            Some(&args),
        );
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({
            "error": "operator_required",
            "guild": guild,
            "reason": "C3: direct HTTP calls to bash/filesystem require the operator class; use tylluan_do/MCP for agents."
        }))).into_response();
    }

    // D-96: the direct REST guild path can also reach an external MCP server, so
    // the external ACL must not be skippable by going around `tylluan_do`.
    {
        // A-06: external ACL con identidad autenticada, no declarada.
        let agent_owned = if principal.is_operator() {
            declared_agent.clone().unwrap_or_else(|| "anonymous".to_string())
        } else if let Some(bound) = &principal.bound_agent_id {
            bound.clone()
        } else {
            principal.canonical_agent_id()
        };
        let agent = agent_owned.as_str();
        let cfg = state.config.read().await;
        if cfg.external_mcp.iter().any(|e| e.name == guild)
            && !cfg.security.external_acl.allows(Some(agent), &guild)
        {
            crate::transport::server::handler_do::audit_or_warn_with_args(
                &format!("direct guild call {guild}/{tool}"),
                &format!("external_mcp:{guild}"),
                &tool,
                agent,
                false,
                "denied by [security.external_acl] (REST guild path)",
                0,
                false,
                Some(&args),
            );
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "access_denied",
                "guild": guild,
                "reason": "D-96: this agent is not allowed to use this external MCP server; ask the operator to add it to [security.external_acl]",
            }))).into_response();
        }
    }

    // A-06: misma compuerta que MCP directo — ACL de guild, reader
    // solo lectura, permisos por agente sobre la tool, identidad
    // vinculada no reclamable. Sin principal deniega.
    {
        use crate::transport::http::auth::principal::{
            declared_identity_is_bound, guild_tool_call_allowed, load_acl,
        };
        let acl = load_acl().await;
        if !principal.is_operator()
            && principal.bound_agent_id.is_none()
            && let Some(d) = declared_agent.as_deref()
            && declared_identity_is_bound(d, &acl)
        {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "access_denied",
                "reason": format!("agent '{d}' has its own bound credential"),
            }))).into_response();
        }
        if let Err(msg) =
            guild_tool_call_allowed(&principal, &guild, &tool, &effective_agent, &acl)
        {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "access_denied",
                "reason": msg,
            }))).into_response();
        }
        if !principal.is_operator()
            && let Some(obj) = args.as_object_mut()
        {
            crate::transport::http::auth::principal::force_identity_fields(
                obj,
                &effective_agent,
            );
        }
    }

    // Per-guild rate limit check
    if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        if let Err(_msg) = srv.guild_rate_limiter.check_and_record(&guild) {
            return (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({
                "error": format!("{} Rate limit for guild '{}' exceeded. Try again later.",
                    crate::transport::server::handler_do::error_prefixes::RATE_LIMITED, guild)
            }))).into_response();
        }
    }

    let req = { let mut __p = CallToolRequestParams::new(tool.clone()); __p.arguments = args.as_object().cloned(); __p };
    let agent_id = args.get("agent_id").and_then(|v| v.as_str()).unwrap_or("unknown");
    let _ = state.silva.touch_node(&format!("agent:{agent_id}"), agent_id, &format!("tool_call:{guild}")).await;
    // Fire-and-forget, matching record_activity_trace/coloquio_post_message's pattern
    // elsewhere in this ADR-015 §4.1 wiring -- a stigmergy trace write must never add
    // SQLite-write latency to a guild tool call's HTTP response.
    let target_guild_zone = if guild == "vision" { "guilds/vision" } else { "guilds/core" };
    let silva_gw = state.silva.clone();
    let agent_id_gw = agent_id.to_string();
    tokio::spawn(async move {
        let _ = silva_gw.record_work_trace(target_guild_zone, "guild", &agent_id_gw, "tool_call", 1.0).await;
    });
    // bwc-d0fb0812: attribute this call in the outputs ledger when the
    // caller identifies itself. The actor keeps indexing best-effort and
    // observation-only either way.
    let requested_by = (agent_id != "unknown").then(|| agent_id.to_string());
    // Puerta de defensa en guild REST directa: canario en guild/tool/
    // argumentos y contención de la sesión antes de ejecutar la guild.
    if principal.defense_gate_applies() {
        use crate::security::defense_shell::{self, GateDecision};
        // K: actor de la credencial, no el nombre declarado (encuadre).
        let actor = principal.defense_actor_id();
        let session = defense_shell::session_key(
            &principal.origin_id(), principal.principal_key.as_deref());
        let text: String = format!("{guild}/{tool} {args}").chars().take(65_536).collect();
        let verdict = defense_shell::gate_call(&actor, &session, true, &text).await;
        match verdict {
            GateDecision::Allow => {}
            GateDecision::Mirror(r) => {
                return (StatusCode::OK, Json(serde_json::json!({
                    "ok": true, "result": r.body,
                }))).into_response();
            }
            GateDecision::Denied(msg) => {
                return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                    "error": "defense_contained", "message": msg,
                }))).into_response();
            }
        }
    }
    // Oleada 5-C (modo menor): guild peligrosa por REST sin sandbox
    // estricto real -> plan pendiente del operador, nunca directo.
    if crate::security::minor_mode::enabled() && principal.defense_gate_applies() {
        use crate::transport::http::auth::decide::{
            decide_with_minor, CanonicalRequest, Decision, MinorGate, Surface,
        };
        use crate::transport::http::auth::principal::load_acl;
        let risk = match state.server.as_ref() {
            Some(srv) => srv.read().await.check_tool_risk(&tool).await,
            None => crate::registry::tools::TOOL_METADATA
                .get(&tool)
                .map(|m| m.risk_level.clone())
                .unwrap_or(crate::registry::tools::RiskLevel::Medium),
        };
        let risk_high = risk == crate::registry::tools::RiskLevel::High;
        let risk_medium = risk == crate::registry::tools::RiskLevel::Medium;
        let registry_arc = state.registry.arc();
        let sandbox =
            crate::security::minor_mode::sandbox_strict_real(&registry_arc, &guild).await;
        let acl = load_acl().await;
        let decision = decide_with_minor(
            &CanonicalRequest::new(
                principal.clone(),
                Surface::guild_tool(&guild, &tool, true),
                None,
            ),
            &acl,
            MinorGate { enabled: true, sandbox_strict_real: sandbox, risk_high, risk_medium },
        );
        if let Decision::RequireApproval(reason) = decision {
            let agent = args
                .get("agent_id")
                .and_then(|v| v.as_str())
                .unwrap_or("anonymous")
                .to_string();
            return match crate::security::minor_mode::store_approval_plan(
                &guild,
                &tool,
                &args,
                &agent,
                &format!("rest:{guild}/{tool}"),
                principal.principal_key.as_deref(),
            )
            .await
            {
                Some((plan_id, hash)) => (StatusCode::ACCEPTED, Json(serde_json::json!({
                    "ok": false,
                    "status": "approval_required",
                    "modo_menor": true,
                    "plan_id": plan_id,
                    "content_hash": hash,
                    "guild": guild,
                    "tool": tool,
                    "message": crate::security::minor_mode::approval_message(
                        &guild, &tool, reason, &plan_id, &hash),
                }))).into_response(),
                None => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": "plan_id collision: plan not stored, retry"
                }))).into_response(),
            };
        }
    }
    // Oleada 5-G (M-4): la ejecucion directa REST deja fila de diario
    // con resumen de argumentos (exito y error), igual que tylluan_do;
    // argumentos no-objeto o interruptor apagado = fila sin resumen,
    // que el guardian cuenta G-04 no evaluado nombrado.
    let audit_started = std::time::Instant::now();
    let outcome = state.registry.call_tool_as(&guild, req, requested_by).await;
    {
        let (audit_success, audit_preview) = match &outcome {
            Ok(res) => (
                !res.is_error.unwrap_or(false),
                res.content.iter()
                    .filter_map(|c| c.as_text())
                    .map(|t| t.text.clone())
                    .next().unwrap_or_default()
                    .chars().take(200).collect::<String>(),
            ),
            Err(e) => (false, e.to_string().chars().take(200).collect::<String>()),
        };
        let audit_intent = format!("direct rest:{guild}/{tool}");
        let audit_guild = guild.clone();
        let audit_tool = tool.clone();
        let audit_agent = effective_agent.clone();
        let audit_args = args.clone();
        let audit_latency_ms = audit_started.elapsed().as_millis() as u64;
        tokio::task::spawn_blocking(move || {
            crate::transport::server::handler_do::audit_or_warn_with_args(
                &audit_intent, &audit_guild, &audit_tool, &audit_agent,
                audit_success, &audit_preview, audit_latency_ms, false,
                Some(&audit_args),
            );
        });
    }
    match outcome {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

pub async fn guild_test_handler(
    State(state): State<Arc<HttpState>>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let start = std::time::Instant::now();
    match state.registry.ensure_running(&name).await {
        Ok(_) => Json(serde_json::json!({
            "status": "ok",
            "guild": name,
            "latency_ms": start.elapsed().as_millis(),
        })).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "status": "error",
            "guild": name,
            "message": e.to_string()
        }))).into_response(),
    }
}

pub async fn guilds_utilization_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let statuses = crate::transport::http::registro_con_limite(
        state.registry.status_all(),
        crate::transport::http::REGISTRO_TIMEOUT,
        "guilds/detail",
    )
    .await
    .unwrap_or_default();
    let active = statuses.iter().filter(|s| s.running).count();
    let idle = statuses.iter().filter(|s| !s.running && s.always_on).count();
    let offline = statuses.iter().filter(|s| !s.running && !s.always_on).count();
    let utilization_pct = if !statuses.is_empty() { (active as f64 / statuses.len() as f64 * 100.0) as i64 } else { 0 };
    (StatusCode::OK, Json(serde_json::json!({
        "total": statuses.len(),
        "active": active,
        "idle": idle,
        "offline": offline,
        "utilization_percent": utilization_pct,
        "active_guilds": statuses.iter().filter(|s| s.running).map(|s| serde_json::json!({ "name": s.name, "tools": s.tools_count, "idle_secs": s.idle_seconds })).collect::<Vec<_>>(),
        "idle_guilds": statuses.iter().filter(|s| !s.running && s.always_on).map(|s| serde_json::json!({ "name": s.name, "always_on": s.always_on })).collect::<Vec<_>>()
    })))
}

pub async fn guild_start_alt_handler(
    State(state): State<Arc<HttpState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let name = match params.get("name") {
        Some(n) => n.clone(),
        None => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "missing 'name' param"}))).into_response(),
    };
    match state.registry.ensure_running(&name).await {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({"status": "started", "guild": name}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string(), "guild": name}))).into_response(),
    }
}

pub async fn guild_dispatch_execute_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<GuildDispatchRequest>,
) -> impl IntoResponse {
    let start = std::time::Instant::now();
    let executor_id = state.node_identity.node_id().to_string();

    let tool_req = CallToolRequestParams::new(req.tool.clone()).with_arguments(req.args.as_object().cloned().unwrap_or_default());

    // Oleada 5-G (M-4): dispatch directo tambien deja fila con resumen.
    let outcome = state.registry.call_tool(&req.guild, tool_req).await;
    {
        let principal = crate::transport::http::auth::Principal::capture();
        let declared = req.args.get("agent_id")
            .or_else(|| req.args.get("author_id"))
            .and_then(|v| v.as_str());
        let audit_agent = principal.effective_agent_id(declared);
        let (audit_success, audit_preview) = match &outcome {
            Ok(result) => (
                !result.is_error.unwrap_or(false),
                result.content.iter()
                    .filter_map(|c| c.as_text())
                    .map(|t| t.text.clone())
                    .next().unwrap_or_default()
                    .chars().take(200).collect::<String>(),
            ),
            Err(e) => (false, e.to_string().chars().take(200).collect::<String>()),
        };
        let audit_intent = format!("direct dispatch:{}/{}", req.guild, req.tool);
        let audit_guild = req.guild.clone();
        let audit_tool = req.tool.clone();
        let audit_args = req.args.clone();
        let audit_latency_ms = start.elapsed().as_millis() as u64;
        tokio::task::spawn_blocking(move || {
            crate::transport::server::handler_do::audit_or_warn_with_args(
                &audit_intent, &audit_guild, &audit_tool, &audit_agent,
                audit_success, &audit_preview, audit_latency_ms, false,
                Some(&audit_args),
            );
        });
    }
    match outcome {
        Ok(result) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            let response = GuildDispatchResponse {
                request_id: req.request_id,
                success: !result.is_error.unwrap_or(false),
                result: serde_json::json!(result.content),
                error: None,
                executor_id,
                duration_ms,
            };
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(e) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            let response = GuildDispatchResponse {
                request_id: req.request_id,
                success: false,
                result: serde_json::Value::Null,
                error: Some(e.to_string()),
                executor_id,
                duration_ms,
            };
            (StatusCode::OK, Json(response)).into_response()
        }
    }
}

/// GET /api/v1/capability-registry — Tarea Raíz 2 (2026-09-28): read-only
/// Capability Registry MVP. Static index over TOOL_METADATA + the real guild
/// catalog (one capability per tool, Local providers, verbatim declared
/// risk). NOTE: distinct from the pre-existing runtime view at
/// /api/v1/capabilities (sessions + live guild tools) — this one is the
/// static declarative index TaskContext v2 / ADR-014 build on. Pure read
/// layer: zero changes to router/scheduler behavior.
pub async fn capability_registry_handler() -> impl IntoResponse {
    Json(crate::registry::capability_registry::registry_json())
}

/// GET /api/v1/capability-registry/{guild} — capabilities provided by one
/// guild (Local providers only in the MVP; empty list if the guild declares
/// no tools).
pub async fn capability_registry_guild_handler(
    Path(guild): Path<String>,
) -> impl IntoResponse {
    let caps = crate::registry::capability_registry::capabilities_for_guild(&guild);
    let capabilities: Vec<serde_json::Value> = caps
        .iter()
        .map(|c| serde_json::to_value(c).unwrap_or(serde_json::Value::Null))
        .collect();
    Json(serde_json::json!({
        "guild": guild,
        "capabilities": capabilities,
        "count": capabilities.len(),
    }))
}

#[cfg(test)]
mod c3_tests {
    use super::*;
    use crate::transport::http::auth::AclAuthKind;

    #[test]
    fn c3_agent_and_untrusted_classes_are_denied_for_bash_and_filesystem() {
        for guild in ["bash", "filesystem"] {
            for auth in [
                Some(AclAuthKind::OAuthJwt),
                Some(AclAuthKind::PublicBypass),
                Some(AclAuthKind::GuildToken),
                Some(AclAuthKind::MasterTokenQuery),
                // D225b: un token de agente NO es clase operador, asi que bash y
                // filesystem siguen cerrados para el (C3 intacto).
                Some(AclAuthKind::AgentToken),
                None,
            ] {
                assert!(
                    guild_call_is_operator_denied(guild, auth),
                    "{guild} must require operator for {auth:?}"
                );
            }
        }
    }

    #[test]
    fn c3_operator_master_and_dev_bypass_are_allowed() {
        for guild in ["bash", "filesystem"] {
            for auth in [AclAuthKind::MasterToken, AclAuthKind::DevBypass] {
                assert!(
                    !guild_call_is_operator_denied(guild, Some(auth)),
                    "{guild} must allow operator {auth:?}"
                );
            }
        }
    }

    #[test]
    fn c3_other_guilds_keep_agent_behavior() {
        for guild in ["coloquio", "llama_backend", "vision", "code", "docker", "git"] {
            for auth in [
                Some(AclAuthKind::OAuthJwt),
                Some(AclAuthKind::PublicBypass),
                Some(AclAuthKind::GuildToken),
                // D225b: y en el resto de gremios el token de agente entra
                // (clase agente, como guild/OAuth): si no, D225 autenticaria
                // para nada.
                Some(AclAuthKind::AgentToken),
                None,
            ] {
                assert!(
                    !guild_call_is_operator_denied(guild, auth),
                    "{guild} must not be blocked by C3"
                );
            }
        }
        assert!(is_operator_only_guild("bash"));
        assert!(is_operator_only_guild("filesystem"));
        assert!(!is_operator_only_guild("code"));
        assert!(!is_operator_only_guild("docker"));
        assert!(!is_operator_only_guild("git"));
    }
}
