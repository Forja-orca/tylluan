use rmcp::model::CallToolResult;
use tracing::{info, warn};
use chrono;

use crate::registry::proxy::error_result;
use super::error_prefixes;
use crate::router::matcher::GuildContext;
use crate::memory::mailbox::BlackboardMessage;
use rmcp::model::CallToolRequestParams;
use super::TylluanServer;

/// Clasificación de la vía rápida: anclas y, desde 3b.1, herramientas.
async fn anchor_ranking(server: &TylluanServer, emb: &[f32]) -> anyhow::Result<Vec<(String, f32)>> {
    let anchors = server.silva.match_by_anchors(emb, usize::MAX).await?;
    Ok(crate::router::tool_index::merge_rankings(anchors, &server.matcher.tool_scores(emb), 3))
}

pub(crate) const SEMANTIC_DOWN_WARNING: &str =
    "AVISO: la busqueda por significado no esta funcionando; se elige solo por palabras. Revisa /health?verbose=true";
pub(crate) const MEMORY_DOWN_WARNING: &str =
    "AVISO: la memoria no responde; se enruta sin lo aprendido. Revisa /health?verbose=true";

/// Una memoria lenta se espera (la guarda RFL depende de ella); solo pasado
/// este plazo se da por colgada y se enruta sin ella.
const MEMORY_HANG: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 8 } else { 30 });

#[allow(clippy::result_large_err)] // Err frio (denegacion en llano); boxear CallToolResult en 3 firmas internas no aporta (oleada2 clippy)
pub(crate) async fn resolve_guild_name(
    server: &TylluanServer,
    intent: &str,
    guild_hint: Option<String>,
    agent_id: Option<&str>,
) -> Result<(String, Vec<String>), CallToolResult> {
    let mut trace = Vec::new();
    match resolve_guild(server, intent, guild_hint, agent_id, &mut trace).await {
        Ok(guild) => Ok((guild, trace)),
        Err(mut error) => {
            // U106: la traza se pierde con el error; los avisos no.
            for warning in trace.iter().filter(|l| l.starts_with("AVISO")) {
                error.content.push(rmcp::model::ContentBlock::text(warning.clone()));
            }
            Err(error)
        }
    }
}

/// Gremio bloqueado para esta intención por fallos anteriores (guarda RFL).
async fn rfl_blocked(server: &TylluanServer, intent: &str) -> Option<(String, f64)> {
    let node = server.silva.get_node(&super::routing_failure_id(intent)).await.ok()??;
    if node.weight < 0.4 {
        return None;
    }
    let guild = node.content.split_whitespace().find_map(|w| w.strip_prefix("guild="))?;
    Some((guild.to_string(), node.weight))
}

/// Vía rápida: el gremio, su similitud y la ventaja sobre el segundo.
async fn fast_path(server: &TylluanServer, intent: &str, emb: &[f32]) -> Option<(String, f32, f32)> {
    let ranked = anchor_ranking(server, emb).await.ok()?;
    let (guild, score) = ranked.first()?;
    let gap = score - ranked.get(1).map(|(_, s)| *s).unwrap_or(0.0);
    let confident = *score >= 0.88 || (*score >= 0.70 && gap >= 0.05);
    if !confident || !server.matcher.available_guilds().iter().any(|g| &g.name == guild) {
        return None;
    }
    if rfl_blocked(server, intent).await.is_some_and(|(blocked, _)| &blocked == guild) {
        return None;
    }
    Some((guild.clone(), *score, gap))
}

#[allow(clippy::result_large_err)]
async fn resolve_guild(
    server: &TylluanServer,
    intent: &str,
    guild_hint: Option<String>,
    agent_id: Option<&str>,
    trace: &mut Vec<String>,
) -> Result<String, CallToolResult> {
    // D-160B (c): el ruteo pide la recarga AQUI, en la entrada real del camino
    // (antes la puse en match_guild y resulta que este handler puede resolver
    // sin llegar alli). No bloquea: encola y sigue con lo que haya.
    if !server.matcher.has_engine() {
        server.matcher.request_engine_reload();
    }
    // U106: un pilar caido se dice en la respuesta, no solo en el log.
    if server.matcher.engine_load_failed() {
        trace.push(SEMANTIC_DOWN_WARNING.to_string());
    }
    if let Some(hint) = guild_hint {
        // Known to the semantic matcher OR live in the registry — external MCPs
        // activated at runtime (M25-B) exist only in the registry until reboot.
        let known = server.matcher.available_guilds().iter().any(|g| g.name == hint)
            || server.registry.read().await.guilds.contains_key(&hint);
        if !known {
            trace.push(format!("Guild hint '{hint}' rejected (unknown guild)"));
            return Err(error_result(&format!(
                "{} Unknown guild '{hint}'. Use list_available_guilds to see valid options.",
                error_prefixes::ROUTING_FAILED,
            )));
        }
        info!("🎯 tylluan_do: guild hint '{}' bypasses router", hint);
        trace.push(format!("guild_hint='{hint}' bypasses router"));
        Ok(hint)
    } else {
        // Deterministic Coloquio dispatch: post/read/list/create intents that
        // unambiguously reference a Coloquio channel ("publica en coloquio X: ...",
        // "lee el coloquio X", ...) must reach the coloquio guild NO MATTER WHAT
        // the rest of the router says. Without this, a long post was once
        // routed to coordinator
        // (required arg `task`), failing the post with "guild 'coordinator'
        // requires argument(s): task" -- reproduced live 2026-08-25.
        if super::coloquio_utils::is_coloquio_dispatch_intent(intent) {
            trace.push("deterministic coloquio prefix → coloquio".to_string());
            return Ok("coloquio".to_string());
        }

        let intent_for_matching = if intent.chars().count() > 120 {
            intent.chars().take(120).collect::<String>()
        } else {
            intent.to_string()
        };

        // Coordinator workers skip the anchor fast-path.
        let is_coordinator_worker = agent_id.is_some_and(|a| a.starts_with("coordinator"));

        let query_embedding = server.matcher.engine()
            .and_then(|engine| tokio::task::block_in_place(|| engine.embed_query_coalesced_routing(&intent_for_matching)).ok());

        // Build agent context from role identifier if present
        let ctx = agent_id.map(GuildContext::from_agent_id);
        let ctx_ref = ctx.as_ref();

        if let Some(ref c) = ctx {
            tracing::debug!(
                agent_role = c.agent_role.as_deref().unwrap_or("none"),
                preferred_category = ?c.preferred_category,
                "tylluan_do: routing with agent context"
            );
        }

        // R14-3: Lesson prior — check SilvaDB for past successful routing before falling through to matcher
        let lesson_key = format!("lesson:intent:{}",
            intent_for_matching.to_lowercase()
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join("_"));
        // En otra tarea: un cerrojo colgado no deja expirar el plazo en esta.
        let (silva, key) = (server.silva.clone(), lesson_key.clone());
        let lesson = tokio::time::timeout(MEMORY_HANG, tokio::spawn(async move { silva.get_node(&key).await })).await;
        let lesson = match lesson {
            Ok(Ok(Ok(node))) => Some(node),
            _ => None,
        };
        let memory_up = lesson.is_some();
        if !memory_up {
            warn!("U106: memory pillar did not answer during routing");
            trace.push(MEMORY_DOWN_WARNING.to_string());
        }
        if let Some(Some(node)) = lesson {
            let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            if node.weight >= 0.6 {
                // Verificar que la lección no es demasiado antigua (30 días)
                let age_days = (now_unix - node.last_touched.timestamp()) as f64 / 86400.0;
                if age_days > 30.0 {
                    // Lección expirada — reducir weight y no usarla
                    let silva_c = server.silva.clone();
                    let lk = lesson_key.clone();
                    tokio::spawn(async move {
                         let _ = silva_c.apply_node_decay(&lk).await;
                    });
                    // Fall through to normal matcher
                } else {
                    // R16-2: Success-rate check — deprecate if too many rejections
                    let window = now_unix - (7 * 86400);
                    let total = server.silva.get_trace_count_since(&lesson_key, window).await.unwrap_or(0);
                    let rejected = server.silva.get_trace_count_by_type(&lesson_key, "rejected", window).await.unwrap_or(0);
                    if total >= 5 && rejected as f64 / total as f64 > 0.5 {
                        info!("🎯 Lesson prior: '{}' deprecated (rejected={}/{})", intent, rejected, total);
                        let silva_c = server.silva.clone();
                        let lk = lesson_key.clone();
                        tokio::spawn(async move {
                            let _ = silva_c.touch_node(&lk, "system", "deprecated").await;
                            let _ = silva_c.apply_node_decay(&lk).await;
                        });
                        // Fall through to normal matcher
                    } else if let Some(guild) = node.content.split_whitespace()
                    .find_map(|w| w.strip_prefix("guild:"))
                    && server.matcher.available_guilds().iter().any(|g| g.name == guild) {
                        // Trigger override: if a catalog trigger phrase matches a DIFFERENT guild,
                        // it means the lesson is stale (guild was added after the lesson was written).
                        if let Some(trigger) = server.matcher.trigger_match_pub(&intent_for_matching)
                            && trigger.score >= 0.7 && trigger.guild_name != guild {
                                info!("⚡ Trigger overrides stale lesson: '{}' → {} (was: {})", intent, trigger.guild_name, guild);
                                trace.push(format!("lesson overridden by trigger={}", trigger.guild_name));
                                return Ok(trigger.guild_name);
                            }
                        info!("🎯 Lesson prior: '{}' → guild='{}' (weight={})", intent, guild, node.weight);
                        trace.push(format!("lesson_prior match='{}' (weight={})", guild, node.weight));
                        return Ok(guild.to_string());
                    }
                }
            }
        }

        // Trigger fast-path: fires AFTER lesson falls through — catches IQE/RFL-contaminated intents
        // Uses original `intent` (pre-IQE) so injected context can't poison trigger matching
        if let Some(trigger) = server.matcher.trigger_match_pub(&intent_for_matching)
            && trigger.score >= 0.85 {
                info!("⚡ Trigger fast-path (post-lesson): '{}' → {} (score={:.2})", intent, trigger.guild_name, trigger.score);
                trace.push(format!("trigger_fast_path='{}' score={:.2}", trigger.guild_name, trigger.score));
                return Ok(trigger.guild_name);
            }

        // Anchor fast-path: SilvaDB routing_anchor nodes beat semantic matcher when confident
        if !is_coordinator_worker
            && memory_up
            && let Some(ref emb) = query_embedding
            && let Some((best_guild, best_score, gap)) = fast_path(server, &intent_for_matching, emb).await
        {
            info!("⚓ Anchor fast-path: '{}' → {} (score={:.3}, gap={:.3})", intent, best_guild, best_score, gap);
            trace.push(format!("anchor_fast_path='{best_guild}' score={best_score:.3} gap={gap:.3}"));
            return Ok(best_guild);
        }

        // ADR-033 R2 (D202): recuperador BM25. Sin modelo de embeddings es el que
        // elige (3.8: buscar sin descargar nada); con modelo es opt-in
        // (`[nexus] bm25_retriever`). Si no encuentra nada, se sigue con el matcher de
        // siempre — el fallback es parte del contrato, no un extra.
        // `.read().await`, NO `blocking_read()`: esto corre dentro del runtime y
        // bloquear ahí panickea («Cannot block the current thread from within a
        // runtime»). Lo cazó la suite completa con 3 tests del servidor.
        let bm25_enabled = match crate::config::TylluanConfig::load_cached() {
            Ok(cfg) => cfg.read().await.nexus.bm25_retriever,
            Err(_) => false,
        };
        // RFL Guard (R20-1): se calcula antes de BM25 para que ninguna via lo salte.
        let blocked = if memory_up { rfl_blocked(server, &intent_for_matching).await } else { None };
        if (bm25_enabled || query_embedding.is_none())
            && let Some(guild) = crate::router::bm25::bm25_candidate(
                true,
                server.matcher.available_guilds(),
                &intent_for_matching,
            )
            // Sin opt-in, coordinator y coloquio solo se alcanzan por sus
            // reglas deterministas (delegacion y prefijo), nunca por BM25.
            && (bm25_enabled || (guild != "coordinator" && guild != "coloquio"))
            && server.matcher.available_guilds().iter().any(|g| g.name == guild)
            && blocked.as_ref().is_none_or(|(g, _)| *g != guild)
        {
            info!("🔎 BM25 retriever (ADR-033 R2): '{}' → {}", intent_for_matching, guild);
            trace.push(format!("bm25_retriever='{guild}'"));
            return Ok(guild);
        }

        match server.matcher.match_guild(&intent_for_matching, query_embedding.as_deref(), 0.25, ctx_ref) {
            Some(m) => {
                // RFL Guard (R20-1): check for recorded routing failures
                if let Some((blocked_guild, weight)) = blocked
                            && blocked_guild == m.guild_name {
                                // Try trigger_match as fallback before giving up
                                if let Some(trigger) = server.matcher.trigger_match_pub(&intent_for_matching)
                                    && trigger.guild_name != blocked_guild && trigger.score >= 0.7 {
                                        info!("🔀 RFL fallback: '{}' blocked → trigger → {}", blocked_guild, trigger.guild_name);
                                        trace.push(format!("rfl_fallback trigger='{}'", trigger.guild_name));
                                        return Ok(trigger.guild_name);
                                    }
                                crate::security::friction_log::log_routing_mismatch(intent, &m.guild_name, "", &format!("RFL blocked: weight={:.0}%", weight * 100.0));
                                return Err(error_result(&format!(
                                    "{} Routing BLOCKED: guild '{}' previously failed for this intent (weight={:.0}%). Try a different phrasing.",
                                    error_prefixes::ROUTING_FAILED,
                                    m.guild_name, weight * 100.0
                                )));
                            }

                // Confidence gate: reject low-confidence routing to prevent silent misfires
                const MIN_CONFIDENCE: f32 = 0.20;
                if m.score < MIN_CONFIDENCE {
                    crate::security::friction_log::log_routing_mismatch(intent, &m.guild_name, "", &format!("low confidence: score={:.2}", m.score));
                    return Err(error_result(&format!(
                        "{} Error: intent '{}' unclear. Closest guild was '{}' \
                         but confidence too low ({:.0}%). \
                         Try being more specific, e.g.: \
                         'run command X', 'search files Y', 'show git status'.",
                        error_prefixes::ROUTING_FAILED,
                        intent, m.guild_name, m.score * 100.0
                    )));
                }

                // Log routing decision with agent context for observability
                info!(
                    "🎯 Routing: {} → guild='{}' method={:?} score={:.3} agent_role={}",
                    crate::logging::redacted("do_routing", intent), m.guild_name, m.method, m.score,
                    agent_id.unwrap_or("anonymous")
                );
                trace.push(format!("semantic_match='{}' score={:.3} method={:?}", m.guild_name, m.score, m.method));
                Ok(m.guild_name)
            }
            None => {
                let msg = format!(
                    "NO_GUILD_MATCH: No guild found for intent: '{}'. \
                     Tried guild-context routing (agent_role={}). \
                     Register a guild or use a clearer description.",
                    intent,
                    agent_id.unwrap_or("anonymous")
                );
                server.notify("routing_failure", serde_json::json!({
                    "intent": intent, "error": msg,
                    "agent_id": agent_id.unwrap_or("anonymous"),
                    "ts": chrono::Utc::now().timestamp_millis()
                }));
                Err(error_result(&msg))
            }
        }
    }
}

pub(super) async fn run_agent_handshake(server: &TylluanServer, aid: &str) {
    let node_id = format!("agent_identity_{aid}");
    let meta = serde_json::json!({
        "agent_id": aid,
        "registered_at": chrono::Utc::now().to_rfc3339(),
        "role": "generalist"
    }).to_string();
    let silva = server.silva.clone();
    let aid_c = aid.to_string();
    tokio::spawn(async move {
        let _ = silva.upsert_node(&node_id, "agent_identity", &format!("Agente {aid_c} registrado en el colectivo"), &meta).await;
        let _ = silva.touch_node(&node_id, &aid_c, "handshake").await;
    });
    if let Ok(mut h) = server.hormones.lock() { h.emit_novelty(0.6); }

    let msg = BlackboardMessage {
        msg_type: "welcome".into(),
        body: format!("Bienvenido al colectivo, {aid}. Tu identidad ha sido registrada."),
        to: aid.to_string(),
        from: "kernel".into(),
        thread_id: None,
        priority: 3,
        untrusted: false,
    };
    let _ = server.mailbox.send_mail("kernel", aid, &msg.to_payload()).await;
}

pub(crate) fn record_activity_trace(server: &TylluanServer, aid: &str, guild_name: &str, tool_name: &str, result_text_len: usize) {
    let silva_wt = server.silva.clone();
    let aid_wt = aid.to_string();
    let gn_wt = guild_name.to_string();
    tokio::spawn(async move {
        let target_zone = if gn_wt == "vision" {
            "guilds/vision"
        } else {
            "guilds/core"
        };
        let _ = silva_wt.record_work_trace(target_zone, "guild", &aid_wt, "tool_call", 1.0).await;
    });

    if result_text_len <= 100 { return; }
    let edge_meta = serde_json::json!({
        "tool": tool_name,
        "timestamp": chrono::Utc::now().to_rfc3339()
    }).to_string();
    let silva = server.silva.clone();
    let aid_s = aid.to_string();
    let gn = guild_name.to_string();
    let aid_s2 = aid_s.clone();
    let gn2 = gn.clone();
    tokio::spawn(async move {
        match silva.strengthen_edge(&aid_s2, &gn2, "executed", 0.15).await {
            Ok(true) => info!("🌲 tylluan_do: strengthened edge: {} -[executed]-> {} (+0.15)", aid_s2, gn2),
            _ => {
                if let Err(e) = silva.add_edge(&aid_s2, &gn2, "executed", 1.0, &edge_meta).await {
                    warn!("⚠️ tylluan_do: failed to create edge in SilvaDB: {}", e);
                } else {
                    info!("🌲 tylluan_do: edge created: {} -[executed]-> {}", aid_s2, gn2);
                }
            }
        }
    });
    server.edge_added(&aid_s, &gn, "executed", 1.0);
}

pub(crate) fn maybe_auto_extract_triples(server: &TylluanServer, agent_id: Option<&str>, guild_name: &str, result_text: &str) {
    if result_text.len() <= 200 { return; }
    let skip = guild_name == "knowledge" || guild_name == "bash" || guild_name == "docker";
    if skip { return; }
    let snippet: String = result_text.chars().take(500).collect();
    let reg_c = std::sync::Arc::clone(&server.registry);
    let silva_c = std::sync::Arc::clone(&server.silva);
    let aid_c = agent_id.map(|s| s.to_string());
    tokio::spawn(async move {
        let extract_args = serde_json::json!({ "text": snippet, "max_triples": 5, "intent": snippet, "query": snippet });
        let call_params = CallToolRequestParams::new("extract_triples").with_arguments(extract_args.as_object().cloned().unwrap_or_default());
        let triple_json = {
            let mut reg = reg_c.write().await;
            if let Some(guild) = reg.guilds.get_mut("knowledge") {
                // Skip if guild is not alive — avoids "disconnected" error spam
                if !guild.is_running() {
                    return;
                }
                guild.call_tool(call_params).await.content.into_iter()
                    .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                    .next().unwrap_or_default()
            } else { String::new() }
        };
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&triple_json)
            && let Some(triples) = parsed["triples"].as_array() {
                for triple in triples {
                    let conf = triple["confidence"].as_f64().unwrap_or(0.0);
                    if conf >= 0.45 {
                        let subj = triple["subject"].as_str().unwrap_or("");
                        let pred = triple["predicate"].as_str().unwrap_or("relates_to");
                        let obj = triple["object"].as_str().unwrap_or("");
                        if !subj.is_empty() && !obj.is_empty() {
                            let meta = serde_json::json!({"source": "auto_extract", "confidence": conf}).to_string();
                            if silva_c.add_edge(subj, obj, pred, conf, &meta).await.is_ok() {
                                let aid = aid_c.as_deref().unwrap_or("anonymous");
                                let _ = silva_c.touch_node(subj, aid, "auto-triple").await;
                                let _ = silva_c.touch_node(obj, aid, "auto-triple").await;
                                info!("🌿 auto-triple: {} -[{}]-> {}", subj, pred, obj);
                            }
                        }
                    }
                }
            }
    });
}

/// 3b.1: banco de rutas sobre el camino real (`resolve_guild_name`), con y sin
/// índice por herramienta. No ejecuta herramientas. Pide el modelo en caché:
/// `TYLLUAN_ROUTER_BANK=ordenes.jsonl cargo test ... banco_de_rutas -- --ignored --nocapture`
/// Cada línea: {"intent", "target_guild"}.
#[cfg(test)]
mod bank {
    use super::*;
    use std::sync::Arc;
    use crate::registry::guild_process::GuildRegistry;

    #[tokio::test(flavor = "multi_thread")]
    async fn u106_modelo_caido_avisa_en_la_respuesta() {
        let server = super::super::base_test_server(Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        ))
        .await;
        let intent = "show the git commit history";
        let sano = resolve_guild_name(&server, intent, None, None).await.expect("enruta").1;
        assert!(!sano.iter().any(|l| l == SEMANTIC_DOWN_WARNING));
        server.matcher.note_engine_load_failed();
        let (_, caido) = resolve_guild_name(&server, intent, None, None).await.expect("enruta por palabras");
        assert!(caido.iter().any(|l| l == SEMANTIC_DOWN_WARNING), "{caido:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn la_via_rapida_cuenta_las_herramientas() {
        let server = super::super::base_test_server(Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        ))
        .await;
        let q = [1.0_f32, 0.0, 0.0];
        server.silva.upsert_routing_anchor("bash", "a", "seed", Some((&[0.6, 0.8, 0.0], "t"))).await.unwrap();
        assert_eq!(anchor_ranking(&server, &q).await.unwrap()[0].0, "bash");
        server.matcher.set_tool_vectors(vec![crate::router::tool_index::ToolVector {
            guild: "git".into(),
            tool: "git_log".into(),
            vector: q.to_vec(),
        }]);
        assert_eq!(anchor_ranking(&server, &q).await.unwrap()[0].0, "git");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn la_via_rapida_respeta_la_guarda_rfl() {
        let server = super::super::base_test_server(Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        ))
        .await;
        let q = [1.0_f32, 0.0, 0.0];
        server.silva.upsert_routing_anchor("git", "a", "seed", Some((&q, "t"))).await.unwrap();
        assert_eq!(fast_path(&server, "x y z", &q).await.map(|f| f.0), Some("git".to_string()));
        let id = super::super::routing_failure_id("x y z");
        server.silva.upsert_node(&id, "routing_failure", "guild=git", "{}").await.unwrap();
        assert_eq!(fast_path(&server, "x y z", &q).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn u106_memoria_colgada_avisa_aunque_haya_error() {
        let server = super::super::base_test_server(Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        ))
        .await;
        let guard = server.silva.conn.lock().await;
        // Sin coincidencias: el enrutado devuelve Err y el aviso tiene que ir dentro.
        let run = resolve_guild_name(&server, "qzxv wkjq", None, None);
        let out = tokio::time::timeout(std::time::Duration::from_secs(20), run).await;
        drop(guard);
        let error = out.expect("no se queda colgado").expect_err("sin gremio");
        let text: String = error.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect();
        assert!(text.contains(MEMORY_DOWN_WARNING), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn una_memoria_lenta_no_apaga_la_guarda_ni_avisa() {
        let server = super::super::base_test_server(Arc::new(
            crate::memory::silva::SilvaDB::in_memory().await.unwrap(),
        ))
        .await;
        // Una intención que llegue al comparador (la guarda vive ahí), no a la vía
        // rápida por disparadores.
        let candidates = ["git", "docker container logs", "database sql query", "search files in folder",
            "read the file contents", "git commit history", "memory graph nodes", "python script runner",
            "web page fetch", "shell command"];
        let (intent, guild) = candidates
            .iter()
            .find_map(|c| {
                if server.matcher.trigger_match_pub(c).is_some_and(|t| t.score >= 0.85) {
                    return None;
                }
                let m = server.matcher.match_guild(c, None, 0.25, None).filter(|m| m.score >= 0.2)?;
                Some((*c, m.guild_name))
            })
            .expect("alguna intención llega al comparador");
        let id = super::super::routing_failure_id(intent);
        server.silva.upsert_node(&id, "routing_failure", &format!("guild={guild}"), "{}").await.unwrap();
        let guard = server.silva.conn.clone().lock_owned().await;
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            drop(guard);
        });
        let error = resolve_guild_name(&server, intent, None, None).await.expect_err("guarda activa");
        release.await.unwrap();
        let text: String = error.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.clone()).collect();
        assert!(text.contains("Routing BLOCKED"), "{text}");
        assert!(!text.contains(MEMORY_DOWN_WARNING), "{text}");
    }

    async fn server_with_engine() -> TylluanServer {
        use tokio::sync::{broadcast, RwLock};
        let registry = || Arc::new(RwLock::new(GuildRegistry::new(".".into(), 300, Default::default(), 3)));
        let mut matcher = crate::router::matcher::GuildMatcher::new(crate::router::catalog::builtin_catalog());
        let engine = crate::router::embeddings::EmbeddingEngine::load("mxbai-embed-large").expect("modelo en caché");
        matcher.install_engine(engine, None).expect("motor");
        let silva = Arc::new(crate::memory::silva::SilvaDB::in_memory().await.unwrap());
        let doctor = Arc::new(crate::doctor::Doctor::new(
            registry(),
            silva.clone(),
            Arc::new(std::sync::Mutex::new(crate::curriculum::CurriculumLearner::new_in_memory(5).unwrap())),
        ));
        let (tx, _) = broadcast::channel(16);
        let server = TylluanServer::new(
            registry(),
            Arc::new(matcher),
            silva,
            Arc::new(crate::memory::mailbox::Mailbox::in_memory().await.unwrap()),
            doctor,
            crate::memory::agent_nodes::AgentNodeRouter::new(tx),
        );
        let engine = server.matcher.engine().unwrap();
        for line in crate::memory::anchor_seed::EMBEDDED_SEED.lines() {
            let Ok(a) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let (g, i) = (a["guild"].as_str().unwrap(), a["intent"].as_str().unwrap());
            let emb = engine.embed(i).unwrap();
            server.silva.upsert_routing_anchor(g, i, "seed", Some((&emb, "mxbai"))).await.unwrap();
        }
        server
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "necesita el modelo en caché y TYLLUAN_ROUTER_BANK"]
    async fn banco_de_rutas() {
        let path = std::env::var("TYLLUAN_ROUTER_BANK").expect("TYLLUAN_ROUTER_BANK");
        let orders: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let server = server_with_engine().await;
        let engine = server.matcher.engine().unwrap();
        // El índice se llena en un hilo: esperar a que esté.
        let probe = engine.embed("probe").unwrap();
        let started = std::time::Instant::now();
        while server.matcher.tool_scores(&probe).is_empty() {
            assert!(started.elapsed().as_secs() < 900, "el indice no se construyo");
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        // Carga tardía (falló al arrancar): el índice se construye igual.
        let late = crate::router::matcher::GuildMatcher::new(crate::router::catalog::builtin_catalog());
        late.set_engine_loader(Arc::new(|| crate::router::embeddings::EmbeddingEngine::load("mxbai-embed-large")));
        assert!(late.ensure_engine_loaded());
        let started_late = std::time::Instant::now();
        while late.tool_scores(&probe).is_empty() {
            assert!(started_late.elapsed().as_secs() < 900, "sin indice tras la carga tardia");
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        println!("BANCO indice tras carga tardia en {} ms", started_late.elapsed().as_millis());
        println!("BANCO indice de herramientas listo en {} ms (tras sembrar las anclas)", started.elapsed().as_millis());
        for label in ["despues (indice por herramienta)", "antes (por gremio)"] {
            if label.starts_with("antes") {
                server.matcher.set_tool_vectors(Vec::new());
            }
            let es = |t: &str| {
                let l = t.to_lowercase();
                l.chars().any(|c| "áéíóúñ¿¡".contains(c))
                    || l.split(|c: char| !c.is_alphanumeric()).any(|w| ["el", "la", "los", "las", "de", "que", "para", "un", "una", "haz", "dime"].contains(&w))
            };
            let (mut ok, mut ok_es, mut n_es) = (0, 0, 0);
            for o in &orders {
                let intent = o["intent"].as_str().unwrap();
                let hit = resolve_guild_name(&server, intent, None, None)
                    .await
                    .is_ok_and(|(g, _)| Some(g.as_str()) == o["target_guild"].as_str());
                ok += hit as u32;
                if es(intent) {
                    n_es += 1;
                    ok_es += hit as u32;
                }
            }
            println!("BANCO ruta real {label}: {ok}/{} (espanol {ok_es}/{n_es})", orders.len());
        }
    }
}
