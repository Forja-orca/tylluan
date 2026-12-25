use rmcp::{ErrorData as McpError, model::*};
use tracing::warn;
use crate::registry::proxy::error_result;
use crate::registry::tools::RiskLevel;
use crate::security::guard::ExecutionGuard;


/// H-35 (costura verificada en vivo 2026-12-15): ocultar una tool en
/// `tools/list` no es autorizacion. Oleada 1.1: la llamada directa se
/// traduce a la superficie canónica y la juzga `decide()`, la misma
/// frontera que MCP interno, REST `/api/v1/do` e intents de
/// `tylluan_do`. Deny-by-default: tool sin clase o sin guild deniega.
pub fn direct_tool_allowed(
    principal: &crate::transport::http::auth::Principal,
    tool_name: &str,
    is_kernel_tool: bool,
    guild_name: Option<&str>,
    graph_write: bool,
    acl: &crate::config::AclConfig,
) -> bool {
    use crate::transport::http::auth::decide::{
        decide, CanonicalRequest, Surface, KERNEL_TOOL_CLASSES,
    };
    let surface = if is_kernel_tool
        || KERNEL_TOOL_CLASSES.iter().any(|(n, _, _)| *n == tool_name)
    {
        Surface::kernel_tool(tool_name, graph_write)
    } else {
        Surface::guild_tool(guild_name.unwrap_or_default(), tool_name, true)
    };
    decide(&CanonicalRequest::new(principal.clone(), surface, None), acl).allowed()
}

impl super::TylluanServer {
    /// Check if a tool requires human approval based on its registered RiskLevel.
    pub async fn check_tool_risk(&self, tool_name: &str) -> RiskLevel {
        if let Some(tool) = Self::kernel_tools().iter().find(|t| t.name == tool_name) {
            return tool.risk.clone();
        }
        if let Some(meta) = crate::registry::tools::TOOL_METADATA.get(tool_name) {
            return meta.risk_level.clone();
        }
        {
            let reg = self.registry.read().await;
            if let Some(guild_name) = reg.find_guild_for_tool(tool_name)
                && let Some(guild) = reg.guilds.get(guild_name)
                    && let Some(tool) = guild.tools.iter().find(|t| t.name == tool_name) {
                        let desc = tool.description.as_deref().unwrap_or_default();
                        if desc.contains("[RISK: HIGH]") || desc.contains("approval=\"always\"") {
                            return RiskLevel::High;
                        } else if desc.contains("[RISK: MEDIUM]") {
                            return RiskLevel::Medium;
                        }
                    }
        }
        warn!("⚠️ No risk level found for tool '{}', defaulting to Medium.", tool_name);
        RiskLevel::Medium
    }

    /// Synthesize context from SilvaDB.
    pub async fn synthesize_context(&self, query: &str) -> String {
        let mut synthesis = String::from("SINTESIS DE CONCURRENCIA SOBERANA (v3.1)\n");
        synthesis.push_str("-------------------------------------------\n");
        let embedding = self.matcher.engine().and_then(|engine| tokio::task::block_in_place(|| engine.embed_query(query)).ok());

        synthesis.push_str("\nESTATUTO SOBERANO:\n");
        if let Ok(nodes) = self.silva.get_identity_nodes().await {
            for node in nodes { synthesis.push_str(&format!("  > {}\n", node.content)); }
        }

        synthesis.push_str("\nLECCIONES HISTORICAS:\n");
        if let Ok(results) = self.silva.search_hybrid(query, embedding.as_deref(), 5, None, false).await {
            for (node, score) in results { synthesis.push_str(&format!("  * {} (score: {:.2})\n", node.content, score)); }
        }

        synthesis.push_str("\nTRAYECTORIA ACTUAL:\n");
        // F4: this section used to query the retired HybridMemory. Recent
        // trajectory now comes from SilvaDB's own recency order — the same
        // source the rest of the kernel reads.
        if let Ok(nodes) = self.silva.get_recent_nodes(3).await {
            for node in nodes { synthesis.push_str(&format!("  ~ {}\n", node.content)); }
        }
        synthesis.push_str("\n-------------------------------------------");
        synthesis
    }
    
    /// Handle tool call directly (used by HTTP transport)
    pub async fn handle_call_internal(
        &self, 
        request: CallToolRequestParams, 
        channel: tylluan_common::types::Channel,
        _session_id: &str
    ) -> Result<CallToolResult, McpError> {
        let Some(acl_context) = crate::transport::http::auth::context_for_channel(&channel) else {
            return Ok(error_result(
                "ACCESS_DENIED: ACL context unavailable for this invocation",
            ));
        };

        crate::transport::http::auth::ACL_CONTEXT
            .scope(
                acl_context,
                self.handle_call_internal_scoped(request, channel, _session_id),
            )
            .await
    }

    async fn handle_call_internal_scoped(
        &self,
        mut request: CallToolRequestParams,
        channel: tylluan_common::types::Channel,
        _session_id: &str,
    ) -> Result<CallToolResult, McpError> {
        let tool_name = request.name.to_string();
        let risk_level = self.check_tool_risk(&tool_name).await;
        
        let guard_result = ExecutionGuard::check(&tool_name, &channel, &risk_level);
        if !guard_result.allowed {
            return Ok(error_result(&guard_result.reason.unwrap_or_else(|| "Acceso denegado por política de seguridad.".to_string())));
        }

        // Oleada 2 bloque 8: señal ProtectAI en cascada. Solo si el
        // operador eligió gate_dangerous y solo ante herramienta de riesgo
        // alto (efecto peligroso/irreversible). LIMITE (F): no crea grant
        // HITL aprobable; rechaza con error en llano y el operador decide
        // (reintentar / signal / off). Uso normal y riesgo bajo/medio
        // jamás pasan por aquí; en off/signal no hay fricción nueva.
        if risk_level == RiskLevel::High
            && crate::security::injection_classifier::classifier_enabled()
        {
            let args_text = request
                .arguments
                .as_ref()
                .map(|a| serde_json::Value::Object(a.clone()).to_string())
                .unwrap_or_default();
            let decision = tokio::task::block_in_place(|| {
                crate::security::injection_classifier::score_texts_if_enabled(&[args_text.as_str()])
                    .map(|(mode, threshold, scores)| {
                        crate::security::injection_classifier::cascade_decision(
                            crate::security::poison_patterns::matches_injection_pattern(&args_text),
                            scores.first().copied(),
                            threshold,
                            mode,
                            true,
                        )
                    })
            });
            if decision.is_some_and(|d| d.require_operator_approval) {
                return Ok(error_result(
                    "APROBACION_OPERADOR: el clasificador de inyecciones marcó esta                      llamada de riesgo alto. No se ejecutó y NO queda una aprobación                      pendiente que pulsar (limite conocido de gate_dangerous). El                      operador puede reintentarla, o cambiar                      [security] injection_classifier_mode a \"signal\"/\"off\" en                      tylluan.toml si es un falso positivo.",
                ));
            }
        }

        // HITL approval lives in grants.rs (async grant registry with expiry/reaper).
        // The old `requires_hitl` field and `PendingAction` oneshot mechanism have been
        // removed — they were vestigial (never triggered by any guard rule).

        let is_kernel_tool = Self::kernel_tools().iter().any(|t| t.name == tool_name);
        // H-35/oleada 1.1: misma autorización para llamada directa
        // que para tylluan_do/REST, juzgada por decide().
        {
            let principal = crate::transport::http::auth::Principal::capture();
            let role = principal.role.as_deref().unwrap_or("guest").to_string();
            let guild_name = if is_kernel_tool {
                None
            } else {
                self.registry.read().await.find_guild_for_tool(&tool_name).map(|s| s.to_string())
            };
            let graph_write = tool_name == "tylluan_graph"
                && matches!(
                    request
                        .arguments
                        .as_ref()
                        .and_then(|a| a.get("command").or_else(|| a.get("action")))
                        .and_then(|v| v.as_str()),
                    Some("add_triple" | "retrograde_extract")
                );
            let acl = crate::transport::http::auth::principal::load_acl().await;
            if !direct_tool_allowed(&principal, &tool_name, is_kernel_tool, guild_name.as_deref(), graph_write, &acl) {
                return Ok(error_result(&format!(
                    "ACCESS_DENIED: role '{role}' cannot call tool '{tool_name}' directly. Use the sovereign tools or ask the operator for a role with access."
                )));
            }
        }
        // Pentest A-06: llamada directa a guild con permisos por agente
        // e identidad forzada, igual que tylluan_do. Sin esto, reader
        // publicaba en coloquio como cualquier autor y un agente con
        // denied_tools se saltaba su restricción por la puerta directa.
        if !is_kernel_tool {
            use crate::transport::http::auth::principal::{
                declared_identity_is_bound, force_identity_fields, load_acl, Principal,
            };
            let principal = Principal::capture();
            let acl = load_acl().await;
            let declared = request
                .arguments
                .as_ref()
                .and_then(|a| a.get("agent_id").or_else(|| a.get("author_id")))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if !principal.is_operator()
                && principal.bound_agent_id.is_none()
                && let Some(d) = declared.as_deref()
                && declared_identity_is_bound(d, &acl)
            {
                return Ok(error_result(&format!(
                    "ACCESS_DENIED: agent '{d}' has its own bound credential; an unbound credential cannot declare that identity."
                )));
            }
            let effective = principal.effective_agent_id(declared.as_deref());
            if let Some(msg) = crate::transport::http::auth::check_agent_id_tool_allowed(
                &effective,
                &tool_name,
                &acl,
            ) {
                return Ok(error_result(&msg));
            }
            if !principal.is_operator()
                && let Some(args) = request.arguments.as_mut()
            {
                force_identity_fields(args, &effective);
            }
        }
        // Puerta de defensa también en llamada directa a guild por MCP
        // (la kernel se juzga además en handle_kernel_tool; si esta
        // puerta contiene/espeja, nunca llega a la segunda).
        if !is_kernel_tool {
            let principal = crate::transport::http::auth::Principal::capture();
            if principal.defense_gate_applies() && principal.is_present() {
                use crate::security::defense_shell::{self, GateDecision};
                // K: actor de la credencial, no el nombre declarado
                // (encuadre); stdio también pasa por la puerta.
                let actor = principal.defense_actor_id();
                let session = defense_shell::session_key(
                    &principal.origin_id(), principal.principal_key.as_deref());
                let text: String = format!("{tool_name} {}",
                    request.arguments.as_ref()
                        .map(|a| serde_json::Value::Object(a.clone()).to_string())
                        .unwrap_or_default())
                    .chars().take(65_536).collect();
                let verdict = defense_shell::gate_call(&actor, &session, true, &text).await;
                match verdict {
                    GateDecision::Allow => {}
                    GateDecision::Mirror(r) => {
                        return Ok(rmcp::model::CallToolResult::success(
                            vec![rmcp::model::ContentBlock::text(r.body)]));
                    }
                    GateDecision::Denied(msg) => {
                        return Ok(error_result(&format!("ACCESS_DENIED: {msg}")));
                    }
                }
            }
        }
        // Oleada 5-C (modo menor): llamada directa a guild peligrosa
        // sin sandbox estricto real -> plan pendiente del operador,
        // nunca ejecucion directa. Lo seguro fluye.
        if !is_kernel_tool
            && crate::security::minor_mode::enabled()
            && crate::transport::http::auth::Principal::capture().defense_gate_applies()
        {
            use crate::transport::http::auth::decide::{
                decide_with_minor, CanonicalRequest, Decision, MinorGate, Surface,
            };
            let principal = crate::transport::http::auth::Principal::capture();
            let guild_name = self
                .registry
                .read()
                .await
                .find_guild_for_tool(&tool_name)
                .map(|s| s.to_string())
                .unwrap_or_default();
            let sandbox = crate::security::minor_mode::sandbox_strict_real(
                &self.registry, &guild_name,
            )
            .await;
            let acl = crate::transport::http::auth::principal::load_acl().await;
            let decision = decide_with_minor(
                &CanonicalRequest::new(
                    principal.clone(),
                    Surface::guild_tool(&guild_name, &tool_name, true),
                    None,
                ),
                &acl,
                MinorGate {
                    enabled: true,
                    sandbox_strict_real: sandbox,
                    risk_high: risk_level == RiskLevel::High,
                    risk_medium: risk_level == RiskLevel::Medium,
                },
            );
            if let Decision::RequireApproval(reason) = decision {
                let args = request
                    .arguments
                    .as_ref()
                    .map(|a| serde_json::Value::Object(a.clone()))
                    .unwrap_or_else(|| serde_json::json!({}));
                let agent = args
                    .get("agent_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("anonymous")
                    .to_string();
                return Ok(match crate::security::minor_mode::store_approval_plan(
                    &guild_name,
                    &tool_name,
                    &args,
                    &agent,
                    &format!("direct:{tool_name}"),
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
                });
            }
        }
        if is_kernel_tool {
            // T-DSH-165 (F1): registro fiel write-ahead de las 4 herramientas
            // soberanas. La peticion se escribe ANTES de ejecutar y la respuesta
            // antes de devolverla; el contenido pasa por logging::scrub dentro
            // del propio EpisodeLog. Si el registro falla, no se rompe la tool.
            let traced = matches!(
                tool_name.as_str(),
                "tylluan_do" | "tylluan_remember" | "tylluan_recall" | "tylluan_think"
            );
            let traced_agent = request
                .arguments
                .as_ref()
                .and_then(|a| a.get("agent_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("anonymous")
                .to_string();
            if traced && let Some(ep) = self.episodes.as_ref() {
                let payload = request
                    .arguments
                    .as_ref()
                    .map(|a| serde_json::Value::Object(a.clone()).to_string())
                    .unwrap_or_default();
                if let Err(e) = ep.append(_session_id, &traced_agent, &tool_name, "request", &payload) {
                    warn!("episodes: no se pudo registrar la peticion de {tool_name}: {e}");
                }
            }
            let result = self.handle_kernel_tool(&tool_name, request.arguments).await?;
            if traced && let Some(ep) = self.episodes.as_ref() {
                let mut parts: Vec<String> = Vec::new();
                for content in &result.content {
                    if let Some(text) = content.as_text() {
                        parts.push(text.text.clone());
                    } else {
                        parts.push(format!("{content:?}"));
                    }
                }
                let payload = parts.join("\n");
                if let Err(e) = ep.append(_session_id, &traced_agent, &tool_name, "response", &payload) {
                    warn!("episodes: no se pudo registrar la respuesta de {tool_name}: {e}");
                }
            }
            if let Ok(mut h) = self.hormones.lock() {
                h.tick();
                if result.is_error.unwrap_or(false) {
                    h.emit_stress(&tool_name);
                }
                let signals = h.active_signals();
                if !signals.is_empty() {
                    self.notify("hormone_signal", serde_json::json!({
                        "signals": signals,
                        "ts": chrono::Utc::now().timestamp_millis()
                    }));
                }
            }
            return Ok(result);
        }

        let guild_name = self.registry.read().await.find_guild_for_tool(&tool_name).map(|s| s.to_string());
        match guild_name {
            Some(gname) => {
                let breaker_res = self.breaker.check(&gname);
                if breaker_res.open { return Ok(CallToolResult::error(vec![ContentBlock::text("[Circuit Breaker OPEN]")])); }

                let _tool_timeout = self.registry.read().await.guilds.get(&gname).and_then(|g| g.tool_timeout);
                // Oleada 5-G (M-4): la ejecucion directa MCP deja fila
                // de diario con resumen de argumentos, igual que
                // tylluan_do; sin resumen utilizable el guardian la
                // cuenta G-04 no evaluado nombrado. Agente efectivo
                // de la credencial, nunca el declarado a secas.
                let audit_started = std::time::Instant::now();
                let audit_args = request.arguments.as_ref()
                    .map(|a| serde_json::Value::Object(a.clone()));
                let audit_agent = {
                    let principal = crate::transport::http::auth::Principal::capture();
                    let declared = request.arguments.as_ref()
                        .and_then(|a| a.get("agent_id").or_else(|| a.get("author_id")))
                        .and_then(|v| v.as_str());
                    principal.effective_agent_id(declared)
                };
                let mut result = error_result("Execution failed");
                let mut reg = self.registry.write().await;
                if let Some(guild) = reg.guilds.get_mut(&gname) {
                    let res = guild.call_tool(request.clone()).await;
                    result = res;
                }

                if result.is_error.unwrap_or(false) { self.breaker.record_error(&gname); }
                else { self.breaker.record_success(&gname); }

                {
                    let audit_intent = format!("direct:{tool_name}");
                    let audit_guild = gname.clone();
                    let audit_tool = tool_name.clone();
                    let audit_success = !result.is_error.unwrap_or(false);
                    let audit_preview = result.content.iter()
                        .filter_map(|c| c.as_text())
                        .map(|t| t.text.clone())
                        .next().unwrap_or_default()
                        .chars().take(200).collect::<String>();
                    let audit_latency_ms = audit_started.elapsed().as_millis() as u64;
                    tokio::task::spawn_blocking(move || {
                        crate::transport::server::handler_do::audit_or_warn_with_args(
                            &audit_intent, &audit_guild, &audit_tool, &audit_agent,
                            audit_success, &audit_preview, audit_latency_ms, false,
                            audit_args.as_ref(),
                        );
                    });
                }

                {
                    if let Ok(mut h) = self.hormones.lock() {
                        h.tick();
                        if result.is_error.unwrap_or(false) {
                            h.emit_stress(&tool_name);
                        }
                        let signals = h.active_signals();
                        if !signals.is_empty() {
                            self.notify("hormone_signal", serde_json::json!({
                                "signals": signals,
                                "ts": chrono::Utc::now().timestamp_millis()
                            }));
                        }
                    }
                }

                Ok(result)
            }
            None => Ok(error_result("Tool not found")),
        }
    }
}

#[cfg(test)]
mod h35_direct_tool_tests {
    use super::direct_tool_allowed;
    use crate::config::AclConfig;
    use crate::transport::http::auth::{AclAuthKind, AclContext, Principal};

    fn principal(role: &str, operator: bool) -> Principal {
        Principal {
            role: Some(role.to_string()),
            auth_kind: Some(if operator { AclAuthKind::MasterToken } else { AclAuthKind::AgentToken }),
            bound_agent_id: None,
            principal_key: Some(format!("token:{role}")),
            context: Some(AclContext::HttpAuthenticated { role: role.to_string() }),
        }
    }

    fn acl() -> AclConfig {
        let mut acl = AclConfig::default();
        acl.roles.insert("guest".into(), vec![]);
        acl.roles.insert("reader".into(), vec!["knowledge".into()]);
        acl.roles.insert("writer".into(), vec!["knowledge".into(), "filesystem".into()]);
        acl.roles.insert("admin".into(), vec!["*".into()]);
        acl
    }

    #[test]
    fn guest_no_llama_tools_ocultas_ni_de_guild() {
        let acl = acl();
        for tool in ["unload_guild", "request_guild", "approve_action", "doctor_repair", "undo_last_action", "list_pending_actions", "memory_write"] {
            assert!(!direct_tool_allowed(&principal("guest", false), tool, true, None, false, &acl), "{tool}");
        }
        assert!(!direct_tool_allowed(&principal("guest", false), "bash_execute", false, Some("bash"), false, &acl));
        assert!(!direct_tool_allowed(&principal("writer", false), "bash_execute", false, Some("bash"), false, &acl));
        // A-06: filesystem directo solo operador (paridad REST C3).
        assert!(!direct_tool_allowed(&principal("writer", false), "file_read", false, Some("filesystem"), false, &acl));
        assert!(direct_tool_allowed(&principal("writer", true), "file_read", false, Some("filesystem"), false, &acl));
        // A-06: reader solo tools de lectura de sus guilds.
        assert!(direct_tool_allowed(&principal("reader", false), "search_knowledge", false, Some("knowledge"), false, &acl));
        assert!(!direct_tool_allowed(&principal("reader", false), "post_to_channel", false, Some("knowledge"), false, &acl));
        assert!(!direct_tool_allowed(&principal("admin", false), "desconocida", false, None, false, &acl));
    }

    #[test]
    fn soberanas_y_operador_siguen_pasando() {
        let acl = acl();
        // A-05: guest solo tylluan_do (prefijos+ACL deciden dentro);
        // memoria soberana exige rol de agente.
        assert!(direct_tool_allowed(&principal("guest", false), "tylluan_do", true, None, false, &acl));
        for tool in ["tylluan_remember", "tylluan_recall", "tylluan_think", "tylluan_graph", "tylluan_decide", "tylluan_ingest"] {
            assert!(!direct_tool_allowed(&principal("guest", false), tool, true, None, false, &acl), "{tool}");
        }
        assert!(direct_tool_allowed(&principal("reader", false), "tylluan_recall", true, None, false, &acl));
        assert!(!direct_tool_allowed(&principal("reader", false), "tylluan_remember", true, None, false, &acl));
        assert!(direct_tool_allowed(&principal("writer", false), "tylluan_remember", true, None, false, &acl));
        assert!(direct_tool_allowed(&principal("guest", true), "unload_guild", true, None, false, &acl));
        // A-06: ni admin sin credencial operadora llama bash directo.
        assert!(!direct_tool_allowed(&principal("admin", false), "bash_execute", false, Some("bash"), false, &acl));
        assert!(direct_tool_allowed(&principal("admin", true), "bash_execute", false, Some("bash"), false, &acl));
        assert!(direct_tool_allowed(&principal("reader", false), "health", true, None, false, &acl));
        assert!(!direct_tool_allowed(&principal("guest", false), "health", true, None, false, &acl));
    }
}
