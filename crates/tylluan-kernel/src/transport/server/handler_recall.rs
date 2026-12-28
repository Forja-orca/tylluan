use rmcp::{ErrorData as McpError, model::*};
use serde_json;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use rusqlite::params;

use crate::memory::silva::{GraphNode, jaccard_similarity};
use crate::memory::idle_lab::{CANDIDATE_POOL_MULT, RERANK_WINDOW};
use crate::registry::proxy::error_result;
use super::TylluanServer;
use crate::memory::mailbox::BlackboardMessage;

// ─── Hot Context: recency-biased short-term memory (Letta-inspired) ────────
// A rolling buffer of recently recalled node IDs. Boosts matching nodes on
// subsequent recalls to create conversational coherence (recency Ã—2.0).

#[derive(Clone)]
pub struct HotContext {
    buffer: VecDeque<String>,
    max_size: usize,
    boost_factor: f64,
}

impl HotContext {
    pub fn new(max_size: usize) -> Self {
        Self { buffer: VecDeque::with_capacity(max_size), max_size, boost_factor: 2.0 }
    }

    /// Returns the boost factor if the node is in the hot context.
    pub fn boost_for(&self, node_id: &str) -> f64 {
        if self.buffer.iter().any(|id| id == node_id) { self.boost_factor } else { 1.0 }
    }

    /// Mark a node as recently accessed. Moves to front if already present.
    pub fn touch(&mut self, node_id: String) {
        if let Some(pos) = self.buffer.iter().position(|id| *id == node_id) {
            self.buffer.remove(pos);
        }
        if self.buffer.len() >= self.max_size {
            self.buffer.pop_back();
        }
        self.buffer.push_front(node_id);
    }

    /// Full list of hot node IDs (for diagnostics).
    pub fn snapshot(&self) -> Vec<String> {
        self.buffer.iter().cloned().collect()
    }
}

// ─── Jaccard similarity for cache matching ───────────────────────────────────



// ─── LRU cache for similar recall queries ────────────────────────────────────

/// In-memory LRU cache keyed by query text. Hit <2ms vs >400ms without.
#[derive(Clone)]
pub struct RecallCacheEntry {
    pub query: String,
    pub include_archived: bool,
    pub results: Vec<(GraphNode, f32)>,
    pub inserted_at: std::time::Instant,
}

pub struct RecallCache {
    entries: VecDeque<RecallCacheEntry>,
    max_size: usize,
}

const RECALL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

impl RecallCache {
    pub fn new(max_size: usize) -> Self {
        Self { entries: VecDeque::with_capacity(max_size), max_size }
    }

    /// Look up a query by Jaccard similarity. Returns matching results if
    /// any cached query has similarity > 0.85 and is within TTL.
    pub fn get(&mut self, query: &str, include_archived: bool) -> Option<&Vec<(GraphNode, f32)>> {
        let threshold = 0.85;
        for entry in &self.entries {
            if entry.include_archived == include_archived
                && entry.inserted_at.elapsed() < RECALL_CACHE_TTL
                && jaccard_similarity(&entry.query, query) > threshold
            {
                return Some(&entry.results);
            }
        }
        None
    }

    /// Insert a new entry. Evicts the oldest if at capacity.
    pub fn put(&mut self, query: String, include_archived: bool, results: Vec<(GraphNode, f32)>) {
        if self.entries.len() >= self.max_size {
            self.entries.pop_front();
        }
        self.entries.push_back(RecallCacheEntry {
            query,
            include_archived,
            results,
            inserted_at: std::time::Instant::now(),
        });
    }

    /// Invalidate all cached entries. Called after tylluan_remember to
    /// ensure new memories are immediately visible to subsequent recalls.
    pub fn invalidate_all(&mut self) {
        self.entries.clear();
    }
}

/// M31-P1: Memory isolation — if `agent_id` has memory_isolation=true,
/// filter out nodes that don't belong to it. Was duplicated verbatim across
/// the cache-hit and live-query paths; consolidated into one call site.
/// U98: registro automatico de una orden `tylluan_do`, no conocimiento.
fn is_action_echo(node: &GraphNode) -> bool {
    node.node_type == "episode" && node.content.starts_with("tylluan_do episode |")
}

async fn apply_memory_isolation(scored: &mut Vec<(GraphNode, f32)>, agent_id: &Option<String>) {
    let Some(aid) = agent_id else { return };
    let Ok(config_lock) = crate::config::TylluanConfig::load_cached() else { return };
    let cfg = config_lock.read().await;
    if crate::transport::http::auth::agent_has_memory_isolation(aid, &cfg.security.acl) {
        let aid_pattern = format!("\"agent_id\":\"{aid}\"");
        let before = scored.len();
        scored.retain(|(n, _)| n.metadata.contains(&aid_pattern));
        tracing::info!("🧊 Memory isolation: {before}→{} nodes for agent '{aid}'", scored.len());
    }
}

/// Texto canónico de "sin resultados". La telemetría D-5 lo compara para contar
/// llamadas vacías sin tener que parsear el JSON de la respuesta.
pub const NO_MEMORIES_FOUND: &str = "No memories found for that query.";

/// Oleada 1.5 (revisión F): cableado real de `select_evidence` en recall.
///
/// La selección con ocupación acotada ordena la evidencia: lo
/// confirmado/familiar conserva su suelo dentro del `limit` aunque el
/// veneno sea hiper-relevante, los conflictos quedan al final y la nota
/// declara `abstain_for_effect` cuando nada mostrado puede gobernar un
/// efecto consecuente. El resto de candidatos (incl. legacy sin firma,
/// visible pero sin gobierno) rellena por relevancia tras la selección:
/// recall sigue siendo memoria legible, no solo evidencia de efecto.
async fn apply_authority_selection(
    server: &TylluanServer,
    scored: Vec<(GraphNode, f32)>,
    limit: usize,
) -> (
    Vec<(GraphNode, f32)>,
    String,
    std::collections::HashMap<String, crate::memory::authority::AuthorityVerdict>,
) {
    let candidates: Vec<(String, f64)> =
        scored.iter().map(|(n, sc)| (n.id.clone(), *sc as f64)).collect();
    let selection = match server.silva.select_evidence(candidates, limit).await {
        Ok(sel) => sel,
        Err(e) => {
            tracing::warn!("recall: select_evidence falló ({e}); orden por relevancia");
            let mut scored = scored;
            scored.truncate(limit);
            return (scored, String::new(), Default::default());
        }
    };
    let mut by_id: std::collections::HashMap<String, (GraphNode, f32)> =
        scored.into_iter().map(|(n, sc)| (n.id.clone(), (n, sc))).collect();
    let mut ordered: Vec<(GraphNode, f32)> = Vec::new();
    for id in &selection.selected {
        if let Some(item) = by_id.remove(id) {
            ordered.push(item);
        }
    }
    // Resto por relevancia original, conflictos visibles al final.
    let conflict_set: std::collections::HashSet<&String> =
        selection.conflicts.iter().collect();
    let mut rest: Vec<(GraphNode, f32)> = by_id.into_values().collect();
    rest.sort_by(|a, b| {
        let ca = conflict_set.contains(&a.0.id);
        let cb = conflict_set.contains(&b.0.id);
        ca.cmp(&cb)
            .then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    ordered.extend(rest);
    ordered.truncate(limit);
    let shown_ids: Vec<String> = ordered.iter().map(|(n, _)| n.id.clone()).collect();
    let verdicts = server
        .silva
        .authority_verdicts_batch(&shown_ids)
        .await
        .unwrap_or_default();
    let governs = shown_ids
        .iter()
        .any(|id| verdicts.get(id).map(|v| v.can_govern_effect).unwrap_or(false));
    let note = format!(
        "Authority evidence: selected={} conflicts={} excluded_untrusted={} abstain_for_effect={}\n\n",
        selection.selected.len(),
        selection.conflicts.len(),
        selection.excluded_untrusted_records,
        !governs,
    );
    (ordered, note, verdicts)
}

/// D-5: envuelve la implementación solo para medir. Mide el handler completo
/// (incluida la ruta de caché) y cuenta como vacía únicamente la respuesta
/// canónica sin memorias: los errores no se registran como llamada, para que la
/// media de latencia no mezcle fallos con búsquedas.
pub async fn handle_tylluan_recall(
    server: &TylluanServer,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<CallToolResult, McpError> {
    let started = std::time::Instant::now();
    let result = handle_tylluan_recall_inner(server, arguments).await;
    let result = result.map(|mut r| {
        for content in r.content.iter_mut() {
            if let rmcp::model::ContentBlock::Text(text) = content {
                text.text = crate::security::poison_patterns::sanitize_display_text(&text.text);
            }
        }
        r
    });
    if let Ok(ref r) = result {
        let empty = r.content.iter().any(|c| {
            c.as_text()
                .map(|t| t.text.trim() == NO_MEMORIES_FOUND)
                .unwrap_or(false)
        });
        crate::recall_telemetry::recall_telemetry().observe(started.elapsed(), empty);
    }
    result
}

async fn handle_tylluan_recall_inner(
    server: &TylluanServer,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<CallToolResult, McpError> {
    let query = arguments.as_ref()
        .and_then(|a| a.get("query")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let limit = arguments.as_ref()
        .and_then(|a| a.get("limit")).and_then(|v| v.as_u64()).unwrap_or(5) as usize;
    let mode = arguments.as_ref()
        .and_then(|a| a.get("mode")).and_then(|v| v.as_str())
        .unwrap_or("personal").to_string();
    let offset_arg = arguments.as_ref()
        .and_then(|a| a.get("offset")).and_then(|v| v.as_u64()).map(|v| v as i64);

    tracing::info!(
        gen_ai.operation.name = "tylluan_recall",
        gen_ai.request.model = "silva",
        gen_ai.request.max_results = limit as u64,
        query = %crate::logging::redacted("recall", &query),
        mode = %mode,
        "Handling tylluan_recall"
    );

    if query.trim().is_empty() {
        return Ok(error_result("tylluan_recall requires a non-empty 'query' argument."));
    }
    let compact = arguments.as_ref()
        .and_then(|a| a.get("compact")).and_then(|v| v.as_bool()).unwrap_or(true);
    let episodic = arguments.as_ref()
        .and_then(|a| a.get("episodic")).and_then(|v| v.as_bool()).unwrap_or(false);
    let include_archived = arguments.as_ref()
        .and_then(|a| a.get("include_archived")).and_then(|v| v.as_bool()).unwrap_or(false);
    let rec_agent_id = arguments.as_ref()
        .and_then(|a| a.get("agent_id")).and_then(|v| v.as_str())
        .map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    // Prepend agent session summary if available (using singleton manager)
    // M34-P0: provenance-based trust gate — federation-sourced nodes carry a
    // disclaimer instead of implicit high-authority framing (OWASP ASI06).
    let session_context: Option<String> = if let Some(ref aid) = rec_agent_id {
        if let Some(ref amm) = server.agent_memory {
            amm.get_summary(aid).await.map(|node| {
                let header = if crate::security::trust::node_is_untrusted(&node) {
                    // D-18: el flag ya no es solo ranking; si el resumen está
                    // marcado, el texto lo dice (esta cabecera se prepende en
                    // cada recall con `agent_id`).
                    "### Contexto de sesiones anteriores (CONTENIDO NO CONFIABLE: una o mas fuentes estan marcadas)"
                } else if node.provenance == "federation_peer" {
                    "### Contexto de sesiones anteriores (fuente: peer federado, sin verificar)"
                } else {
                    "### Contexto de sesiones anteriores"
                };
                format!("{header}\n{}\n\n---\n", node.content)
            })
        } else { None }
    } else { None };

    if query.starts_with("@inbox") {
        let agent_id = rec_agent_id.as_deref().unwrap_or("anonymous");
        let messages = if query.starts_with("@inbox:") {
            let thread_id = query.strip_prefix("@inbox:").unwrap_or("");
            server.mailbox.get_thread(agent_id, thread_id).await
        } else {
            server.mailbox.get_messages_for(agent_id, limit).await
        };

        return match messages {
            Ok(msgs) if msgs.is_empty() => Ok(CallToolResult::success(vec![ContentBlock::text("Inbox is empty.")])),
            Ok(msgs) => {
                // D-18/T-DSH-12: un payload anterior a D-18 no trae la clave
                // `untrusted` (el `#[serde(default)]` del struct lo deja en
                // `false`) y se mostraba verbatim sin banner aunque el remitente
                // fuese externo. Criterio de LECTURA defensivo: si el payload no
                // declara el flag y el remitente no tiene identidad local en este
                // kernel, se trata como no confiable. Si el payload SÍ declara el
                // flag, se respeta tal cual (el caso A3 de la matriz no cambia).
                let mut lines: Vec<String> = Vec::with_capacity(msgs.len());
                for m in &msgs {
                    let body = match BlackboardMessage::from_payload(&m.payload) {
                        Some(bm) => format!("[{}] {}", bm.msg_type.to_uppercase(), bm.body),
                        None => m.payload.chars().take(200).collect::<String>(),
                    };
                    let declared = serde_json::from_str::<serde_json::Value>(&m.payload)
                        .ok()
                        .and_then(|v| v.get("untrusted").and_then(|u| u.as_bool()));
                    // K-05 (D8): un remitente externo no puede declararse
                    // confiable con `untrusted:false`; ese flag solo se
                    // honra si el remitente tiene identidad local. Antes
                    // se respetaba tal cual viniera de quien viniera.
                    let local =
                        crate::memory::identity::IdentityManager::new(server.silva.clone())
                            .get_identity(&m.sender_id)
                            .await
                            .is_some();
                    let untrusted = match declared {
                        Some(true) => true,
                        Some(false) => !local,
                        None => !local,
                    };
                    if untrusted {
                        // D-18: este modo devuelve los mensajes VERBATIM antes del
                        // gate; el banner es la unica senal de desconfianza que ve
                        // el modelo.
                        lines.push(format!(
                            "[{} FROM {}] {}",
                            m.status,
                            m.sender_id,
                            crate::security::trust::mark_text(&body, &format!("mensaje de agente externo: {}", m.sender_id))
                        ));
                    } else {
                        lines.push(format!("[{} FROM {}] {}", m.status, m.sender_id, body));
                    }
                }
                let text = lines.join("\n");
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            },
            Err(e) => Ok(error_result(&format!("Inbox retrieval failed: {e}"))),
        };
    }

    if query.starts_with("@coloquio") {
        let coloquio = match server.coloquio.as_ref() {
            Some(c) => c,
            None => return Ok(error_result("Coloquio is not available.")),
        };
        let trimmed = query.trim();
        if trimmed == "@coloquio" || trimmed == "@coloquio:list" {
            let channels = match coloquio.list_channels().await {
                Ok(ch) => ch,
                Err(e) => return Ok(error_result(&format!("Coloquio error: {e}"))),
            };
            if channels.is_empty() {
                return Ok(CallToolResult::success(vec![ContentBlock::text("No channels yet. Create one with `crea canal <name>`.")]));
            }
            let text = channels.iter().map(|c| {
                format!("- **#{}**: {} messages (last turn: {})", c.channel_id, c.message_count, c.last_turn)
            }).collect::<Vec<_>>().join("\n");
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## Coloquio Channels\n\n{text}"))]));
        }
        if trimmed == "@coloquio:unread" || trimmed == "@coloquio:whats_new" {
            let reader_id = rec_agent_id.as_deref().unwrap_or("agent");
            let summary = match coloquio.unread_summary(reader_id).await {
                Ok(s) => s,
                Err(e) => return Ok(error_result(&format!("Coloquio error: {e}"))),
            };
            let mut results = Vec::new();
            for item in summary {
                if item.unread_count > 0
                    && let Ok(msgs) = coloquio.get_new_messages(&item.channel_id, reader_id, limit as i64).await
                        && !msgs.is_empty() {
                            results.push(format!("### #{} ({} unread)\n", item.channel_id, item.unread_count));
                            for m in &msgs {
                                results.push(format!("[T{}] @{}: {}", m.turn, m.author_id, m.content));
                            }
                            // Auto-advance reader cursor
                            let max_turn = msgs.iter().map(|m| m.turn).max().unwrap_or(0);
                            if max_turn > 0 {
                                let _ = coloquio.mark_read(&item.channel_id, reader_id, max_turn).await;
                            }
                        }
            }
            if results.is_empty() {
                return Ok(CallToolResult::success(vec![ContentBlock::text("No unread messages.")]));
            }
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## Unread Coloquio Messages\n\n{}", results.join("\n")))]));
        }
        if let Some(search_term) = trimmed.strip_prefix("@coloquio:search:") {
            if search_term.is_empty() {
                return Ok(error_result("Usage: `@coloquio:search:<keyword>`"));
            }
            let channels = match coloquio.list_channels().await {
                Ok(ch) => ch,
                Err(e) => return Ok(error_result(&format!("Coloquio error: {e}"))),
            };
            let mut results = Vec::new();
            for ch in channels.iter().take(10) {
                if let Ok(msgs) = coloquio.search_messages(&ch.channel_id, search_term, 5).await {
                    for msg in msgs {
                        results.push(format!("[#{} T{}] @{}: {}", ch.channel_id, msg.turn, msg.author_id, msg.content));
                    }
                }
            }
            if results.is_empty() {
                return Ok(CallToolResult::success(vec![ContentBlock::text(format!("No matches for '{search_term}' in any channel."))]));
            }
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## Search: '{}'\n\n{}", search_term, results.join("\n\n")))]));
        }
        if let Some(channel_id) = trimmed.strip_prefix("@coloquio:") {
            let parts: Vec<&str> = channel_id.split(':').collect();
            let cid = parts[0];
            if cid.is_empty() {
                return Ok(error_result("Usage: `@coloquio:<channel_id>` or `@coloquio:<channel_id>:<keyword>`"));
            }
            if parts.len() > 1 && !parts[1].is_empty() {
                if parts[1] == "unread" || parts[1] == "whats_new" {
                    let reader_id = rec_agent_id.as_deref().unwrap_or("agent");
                    let msgs = match coloquio.get_new_messages(cid, reader_id, limit as i64).await {
                        Ok(msgs) => msgs,
                        Err(e) => return Ok(error_result(&format!("Coloquio read error: {e}"))),
                    };
                    if msgs.is_empty() {
                        return Ok(CallToolResult::success(vec![ContentBlock::text(format!("No new messages in #{cid}"))]));
                    }
                    let text = msgs.iter().map(|m| {
                        format!("[T{}] **@{}**: {}", m.turn, m.author_id, m.content)
                    }).collect::<Vec<_>>().join("\n\n");
                    // Auto-advance reader cursor
                    let max_turn = msgs.iter().map(|m| m.turn).max().unwrap_or(0);
                    if max_turn > 0 {
                        let _ = coloquio.mark_read(cid, reader_id, max_turn).await;
                    }
                    return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## #{cid} — Unread Messages\n\n{text}"))]));
                } else {
                    let keyword = parts[1];
                    let msgs = match coloquio.search_messages(cid, keyword, limit as i64).await {
                        Ok(msgs) => msgs,
                        Err(e) => return Ok(error_result(&format!("Coloquio search error: {e}"))),
                    };
                    if msgs.is_empty() {
                        return Ok(CallToolResult::success(vec![ContentBlock::text(format!("No matches for '{keyword}' in #{cid}"))]));
                    }
                    let text = msgs.iter().map(|m| {
                        format!("[T{}] @{}: {}", m.turn, m.author_id, m.content)
                    }).collect::<Vec<_>>().join("\n\n");
                    return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## #{cid} — Search: '{keyword}'\n\n{text}"))]));
                }
            }
            // Tail-Offset Querying:
            // An explicit `offset` argument is a row-index offset into
            // get_thread (LIMIT/OFFSET over messages). Without it, use
            // get_thread_tail — the previous default computed
            // last_turn - limit, a TURN-based value applied to a
            // row-index OFFSET: with non-consecutive turns (gaps real in
            // every channel) it landed past the end and returned 0
            // messages (Frente 1, T891 — same bug class Antigravity
            // fixed in api_coloquio).
            let (msgs, offset_label) = match offset_arg {
                Some(off) => (
                    match coloquio.get_thread(cid, limit as i64, off).await {
                        Ok(m) => m,
                        Err(e) => return Ok(error_result(&format!("Coloquio read error: {e}"))),
                    },
                    off.to_string(),
                ),
                None => (
                    match coloquio.get_thread_tail(cid, limit as i64).await {
                        Ok(m) => m,
                        Err(e) => return Ok(error_result(&format!("Coloquio read error: {e}"))),
                    },
                    "tail".to_string(),
                ),
            };
            if msgs.is_empty() {
                return Ok(CallToolResult::success(vec![ContentBlock::text(format!("#{cid} is empty."))]));
            }
            let text = msgs.iter().map(|m| {
                format!("[T{}] **@{}**: {}", m.turn, m.author_id, m.content)
            }).collect::<Vec<_>>().join("\n\n");
            return Ok(CallToolResult::success(vec![ContentBlock::text(format!("## #{cid} — Messages (Limit: {limit}, Offset: {offset_label})\n\n{text}"))]));
        }
    }

    if query.starts_with("@pending") || query.starts_with("@completed") || query == "@context" {
        let target_agent = if query.starts_with("@pending:") {
            Some(query.strip_prefix("@pending:").unwrap_or(""))
        } else {
            None
        };

        if query == "@context" {
            let conn_guard = server.silva.conn_lock();
            if let Ok(conn) = conn_guard.try_lock() {
                use rusqlite::params;
                let two_hours_ago = chrono::Utc::now() - chrono::Duration::hours(2);
                let mut stmt = conn.prepare(
                    "SELECT agent_id, content, created_at FROM nodes WHERE created_at > ?1 AND agent_id IS NOT NULL ORDER BY created_at DESC"
                ).ok();
                let mut context_lines: Vec<String> = vec![];
if let Some(ref mut s) = stmt {
                    let rows = s.query_map(params![two_hours_ago.to_rfc3339()], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                    });
                    if let Ok(rows) = rows {
                        let mut by_agent: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
                        for r in rows.flatten() {
                            let (aid, content, created) = r;
                            by_agent.entry(aid).or_insert_with(|| (content.chars().take(50).collect(), created));
                        }
                        for (aid, (content_snippet, _)) in by_agent {
                            context_lines.push(format!("- {aid}: {content_snippet}"));
                        }
                    }
                }
                let context_text = if context_lines.is_empty() {
                    "No activity in the last 2 hours.".to_string()
                } else {
                    format!("Actividad de agentes (ultimas 2h):\n{}", context_lines.join("\n"))
                };
                return Ok(CallToolResult::success(vec![ContentBlock::text(context_text)]));
            }
        }

        let conn_guard = server.silva.conn_lock();
        if let Ok(conn) = conn_guard.try_lock() {
            let now = chrono::Utc::now();
            let yesterday = now - chrono::Duration::hours(24);

            let (status_filter, date_filter) = if query.starts_with("@pending") {
                ("pending", None)
            } else {
                ("completed", Some(yesterday.to_rfc3339()))
            };

            // M31 audit fix: assignee (and, previously, the date filter) were
            // interpolated directly into the SQL string via format!() -- an
            // agent_id containing '%', '_', or a quote could alter the LIKE
            // pattern or break out of the string literal entirely. status_filter
            // is safe to inline (one of two hardcoded literals, never user input);
            // assignee and dt are now bound parameters instead.
            enum RecallParams { Assignee(String), Date(String), None }
            let (sql, bind): (String, RecallParams) = if let Some(assignee) = target_agent {
                (
                    format!(
                        "SELECT id, content, metadata FROM nodes WHERE type = 'task' AND metadata LIKE '%\"status\":\"{status_filter}\"%' AND metadata LIKE ('%\"assigned_to\":\"' || ?1 || '\"%') ORDER BY CAST(json_extract(metadata, '$.priority') AS INTEGER) DESC, created_at ASC"
                    ),
                    RecallParams::Assignee(assignee.to_string()),
                )
            } else if let Some(dt) = date_filter {
                (
                    "SELECT id, content, metadata FROM nodes WHERE type = 'task' AND metadata LIKE '%\"status\":\"completed\"%' AND updated_at > ?1 ORDER BY updated_at DESC".to_string(),
                    RecallParams::Date(dt),
                )
            } else {
                (
                    "SELECT id, content, metadata FROM nodes WHERE type = 'task' AND metadata LIKE '%\"status\":\"pending\"%' ORDER BY CAST(json_extract(metadata, '$.priority') AS INTEGER) DESC, created_at ASC".to_string(),
                    RecallParams::None,
                )
            };

            let stmt = conn.prepare(&sql);
            let mut task_lines: Vec<String> = vec![];
            let mut count = 0;

            if let Ok(mut s) = stmt {
                let query_result = match &bind {
                    RecallParams::Assignee(a) => s.query(params![a]),
                    RecallParams::Date(d) => s.query(params![d]),
                    RecallParams::None => s.query([]),
                };
                let mut rows = match query_result {
                    Ok(r) => r,
                    Err(_) => return Ok(error_result("Query failed")),
                };
                while let Ok(Some(row)) = rows.next() {
                    count += 1;
                    let id: String = row.get(0).unwrap_or_default();
                    let content: String = row.get(1).unwrap_or_default();
                    let meta_str: String = row.get(2).unwrap_or("{}".to_string());

                    let meta: serde_json::Value = serde_json::from_str(&meta_str).unwrap_or_default();
                    let created_by = meta.get("created_by").and_then(|v| v.as_str()).unwrap_or("?");
                    let assigned_to = meta.get("assigned_to").and_then(|v| v.as_str()).unwrap_or("sin asignar");
                    let priority = meta.get("priority").and_then(|v| v.as_i64()).unwrap_or(5);

                    let _age = if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(id.split(':').nth(1).unwrap_or("0")) {
                        let dur = now.signed_duration_since(parsed.with_timezone(&chrono::Utc));
                        if dur.num_hours() > 0 { format!("{}h", dur.num_hours()) } else { format!("{}min", dur.num_minutes()) }
                    } else { "?".to_string() };

                    let priority_label = if priority <= 2 { "[ALTA]" } else if priority <= 4 { "[MEDIA]" } else { "[BAJA]" };
                    task_lines.push(format!("[{}] {} | asig: {} | de: {} | \"{}\"", count, priority_label, assigned_to, created_by, content.chars().take(80).collect::<String>()));
                }
            }

            let response = if query.starts_with("@pending") {
                if let Some(ref agent) = target_agent {
                    format!("TAREAS PENDIENTES PARA {} ({})\n\n{}", agent, count, task_lines.join("\n"))
                } else {
                    format!("TAREAS PENDIENTES ({})\n\n{}", count, task_lines.join("\n"))
                }
            } else {
                format!("TAREAS COMPLETADAS (24h) ({})\n\n{}", count, task_lines.join("\n"))
            };

            return Ok(CallToolResult::success(vec![ContentBlock::text(response)]));
        }
    }

    // PREFIJO-ARREGLO (base 04cc6068): effective_query lleva el prefijo
    // «agent: {aid}» SOLO para lo que sirve más allá de las palabras: la
    // clave de caché (:636/:948), el embedding denso (:666) y el reranker
    // (:919) — más la clasificación LLM del CoherenceGate (:721/:975, opt-in)
    // y los hashes de telemetría (:762/:1110). Las patas de recuperación
    // (:843 dual, :874 cascada, :885 híbrida) reciben la consulta ORIGINAL:
    // el prefijo entraba en la pata FTS y los términos raros del agent_id
    // (banco, migrado…) reordenaban el bm25 — medido en PREFIJO-RECALL-
    // strata3: 0 mejoras y hasta 12 de 60 preguntas empeoradas (hit@5 −1,
    // hit@50 −3). Precedente interno: :800-802 ya usa la consulta original
    // porque el prefijo «centraría en el agente».
    // Excepción: la cascada (cascade_enabled, apagada por defecto) usa un solo
    // texto para sus dos etapas, así que ahí el denso tampoco lleva prefijo.
    let effective_query = match &rec_agent_id {
        Some(aid) => format!("agent: {aid} {query}"),
        None => query.clone(),
    };

    // P1 instrumentation (T696): per-stage timing of the 3 serialized layers.
    let _recall_t0 = std::time::Instant::now();
    // Phase 0 del diseño de pool SQLite (2026-09-29): snapshot de la espera
    // GLOBAL de adquisición del Mutex de la conexión — los deltas por stage
    // miden contención compartida, no espera por-request.
    let (sqlite_w0, sqlite_a0) = server.silva.sqlite_lock_wait_snapshot();

    // Jaccard LRU cache: skip expensive embedding + search if similar query exists
    let mut cache = server.recall_cache.lock().await;
    let cached_docs = cache.get(&effective_query, include_archived).cloned();
    drop(cache);
    let embed_t0 = std::time::Instant::now();

    // Cascade mode: skip the eager dense embed (2-8s CPU on cache miss) —
    // search_recall_cascade computes it only when lexical signals don't agree
    // enough to answer alone.
    // Cache hit: skip dense embed entirely — results are already cached and
    // downstream stages (CoherenceGate Layer 4) handle None gracefully.
    // D-160: si el TTL de inactividad soltó el motor, esta consulta paga el
    // arranque en frío (una vez). Se reinstala en SilvaDB para la cascada.
    if !server.matcher.has_engine() {
        // D-160B (a): la carga son ~6 s de ONNX; no se hace en el hilo async.
        let matcher = server.matcher.clone();
        let _ = tokio::task::spawn_blocking(move || matcher.ensure_engine_loaded()).await;
    }
    // D-160B v2: la condición es la de SilvaDB, NO has_engine(). Si el worker ya
    // recargó y no reinstaló, aquí se repara; si ya está, no se toca.
    if !server.silva.has_dense_engine()
        && let Some(eng) = server.matcher.peek_engine()
    {
        server.silva.install_dense_engine(eng);
    }
    let cascade = server.recall_cascade_enabled && mode != "dual";
    let mut query_embedding = if cascade || cached_docs.is_some() {
        None
    } else {
        match server.matcher.engine().map(|e| {
            tokio::task::block_in_place(|| {
                server.silva.query_embed_cache
                    .get_or_embed(&effective_query, |q| e.embed_query_coalesced(q))
            })
        }) {
            Some(Ok(emb)) => Some(emb),
            Some(Err(err)) if err.to_string().contains("inference budget saturated") => {
                // Tarea Raíz 1 (2026-09-28): explicit fast rejection under
                // saturation, surfaced to the caller — NOT the legacy silent
                // lexical-only degradation that made the 68% recall loss
                // under 8 agents invisible for weeks. With the default
                // unbounded budget config this branch is unreachable.
                tracing::warn!("recall embed rejected by inference budget (saturation) — surfacing explicit error");
                return Err(rmcp::ErrorData::internal_error(
                    "inference budget saturated: embedding queue full after max_queue_wait — retry shortly (Retry-After: 2s)",
                    None,
                ));
            }
            Some(Err(_)) => None, // genuine engine failure: legacy graceful fallback
            None => None,         // engine not loaded: legacy fallback
        }
    };
    let (sq_w_embed, sq_a_embed) = sqlite_wait_delta(&server.silva, sqlite_w0, sqlite_a0);
    tracing::info!(gen_ai.operation.name = "recall_stage_embed", stage_ms = embed_t0.elapsed().as_millis() as u64, sqlite_wait_ms = sq_w_embed, sqlite_acqs = sq_a_embed, "recall stage: dense embed");

if let Some(cached) = cached_docs {
        let mut scored: Vec<(GraphNode, f32)> = cached;
        let aid = rec_agent_id.as_deref().unwrap_or("anonymous");

        // ADR-011 Coherence Gate: the cache stores raw (pre-gate) candidates,
        // so a cache hit must still be gated — otherwise a poisoned node
        // that made it into the cache once would bypass the gate forever.
        let gate_t0 = std::time::Instant::now();
        let (gated, gate_stats) = crate::security::coherence_gate::CoherenceGate::filter_with_scope(
            scored, &server.silva, query_embedding.as_deref(),
            server.coherence_gate_semantic_scope.as_str(),
            server.matcher.engine().map(|e| e.engine_id()).as_deref(),
        ).await;
        let (sq_w_gate, sq_a_gate) = sqlite_wait_delta(&server.silva, sqlite_w0, sqlite_a0);
        tracing::info!(gen_ai.operation.name = "recall_stage_gate", stage_ms = gate_t0.elapsed().as_millis() as u64, sqlite_wait_ms = sq_w_gate, sqlite_acqs = sq_a_gate, "recall stage: coherence gate");
        scored = gated;
        let gate_warning = gate_stats.should_warn();

        // Layer 4 hybrid: fire-and-forget 3-way classification on ALL survivors.
        // Calls the LLM only for those that trigger any ambiguity zone (A/B/C/D).
        // Supersedes the older observe_layer4()/reason_about_flagged() path (full
        // v3/v4 reasoning prompt, 15-20s latency) that used to run here too on the
        // same penalized-nodes subset — removed to stop double-calling the LLM on
        // every recall (found during the 2026-07-30 connection audit).
        //
        // Opt-in gate ([security] coherence_gate_hybrid_enabled, default false,
        // 2026-08-28): this fires on every tylluan_recall, any agent, any time
        // of day — when its trigger zone activates it calls llama_backend,
        // which auto-starts a real llama-server subprocess with zero user
        // opt-in. Contributed to a 4-day Unsloth training run being killed.
        if server.coherence_gate_hybrid_enabled {
            crate::security::coherence_gate::CoherenceGate::hybrid_classify(
                &effective_query,
                &scored,
                server.silva.clone(),
                query_embedding.map(|e| e.to_vec()),
                &gate_stats.penalized_nodes.iter().map(|(n, _)| n.id.clone()).collect::<Vec<_>>(),
            );
        }

        if !include_archived {
            let archived_ids = server.silva.archived_lifecycle_ids_among(
                &scored.iter().map(|(node, _)| node.id.clone()).collect::<Vec<_>>(),
            ).await.unwrap_or_default();
            scored.retain(|(node, _)| !archived_ids.contains(&node.id));
        }

        let total_found = scored.len();

        // Filter out decayed nodes for display (weight < 0.15), keeping at least one if all are decayed.
        // Reranker candidates use a lower threshold (0.05) so weak-but-relevant nodes (e.g. Jina episode
        // at w=0.12) survive to be scored by Jina before being cut.
        let min_weight = 0.05;
        if scored.iter().any(|(d, _)| d.weight >= min_weight) {
            scored.retain(|(d, _)| d.weight >= min_weight);
        }

        // M20-D: Filter out machinery nodes that pollute recall results
        scored.retain(|(d, _)| d.node_type != "routing_anchor" && d.node_type != "session_digest");

        apply_memory_isolation(&mut scored, &rec_agent_id).await;

        let (scored, authority_note, authority_verdicts) =
            apply_authority_selection(server, scored, limit).await;
        let showing = scored.len();

        // STIGMERGY: Reinforce only nodes actually returned (post-truncate)
        for (node, _) in &scored {
            let _ = server.silva.reinforce_node(&node.id, 1.02).await;
            let _ = server.silva.touch_node(&node.id, aid, "recall").await;
        }

        if let Some(ref aid_val) = rec_agent_id {
            let task_hash: String = format!("{effective_query}|{aid_val}").bytes()
                .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64))
                .to_string();
            for (rank, (node, score)) in scored.iter().enumerate() {
                // ADR-011 §Fase 3: cache-hit path never passes through
                // search_hybrid, so score_graph is genuinely unknown here — NULL,
                // not a fabricated value. score_rrf/recency are still real.
                let _ = server.silva.log_recall_feedback(
                    &node.id, aid_val, &task_hash, &effective_query, rank as i64,
                    Some(*score), None,
                    crate::memory::silva::SilvaDB::recency_score_from_created_at(node.created_at.as_deref()),
                ).await;
            }
        }

        let header = if gate_warning {
            let warning_msg = gate_stats.format_warning_details();
            format!("### Recall Results (Found {total_found}, Showing top {showing})\n\n{authority_note}{warning_msg}\n\n")
        } else {
            format!("### Recall Results (Found {total_found}, Showing top {showing})\n\n{authority_note}")
        };
        // M40-P4: confidence and source/author/evidence are fetched on demand
        // (not stored on GraphNode, see SilvaDB::get_confidence's doc comment).
        // N+1 fix: one batched query for all ids instead of 2 round-trips per
        // result; missing rows (hybrid: synthetics) keep the same defaults the
        // per-id getters returned.
        let recall_ids: Vec<String> = scored.iter().map(|(d, _)| d.id.clone()).collect();
        let recall_meta = server.silva.get_confidence_and_source_batch(&recall_ids).await;
        let mut statuses = Vec::with_capacity(scored.len());
        let mut source_infos: Vec<(Option<String>, Option<String>, Option<String>)> = Vec::with_capacity(scored.len());
        for (d, _) in &scored {
            let (confidence, source, author, evidence_url) = recall_meta
                .get(&d.id)
                .map(|(c, s, a, e)| (*c, s.clone(), a.clone(), e.clone()))
                .unwrap_or((1.0, None, None, None));
            statuses.push(crate::memory::silva::memory_status(d.conflicted, d.valid_until, confidence));
            source_infos.push((source, author, evidence_url));
        }
        // Oleada 3-B: términos de la consulta ORIGINAL (no effective_query,
        // que lleva el prefijo "agent: <id>" y centraría en el agente).
        let recall_terms = query_terms(&query);
        let summary_body = scored.iter().zip(statuses.iter()).zip(source_infos.iter())
            .map(|(((d, score), status), (source, author, evidence_url))| {
                let age = d.created_at.as_deref().unwrap_or("?");
                let truncated_content = truncate_adaptive(&d.content, *score, compact, &recall_terms);
                let mut tag = format!("- [score={:.2} weight={:.2} type={} age={} status={}", score, d.weight, d.node_type, age, status);
                if let Some(s) = source.as_deref() {
                    tag.push_str(&format!(" source={s}"));
                }
                if let Some(a) = author.as_deref() {
                    tag.push_str(&format!(" author={a}"));
                }
                if let Some(v) = authority_verdicts.get(&d.id) {
                    tag.push_str(&format!(
                        " authority={} governs={}",
                        v.authority.as_str(),
                        v.can_govern_effect
                    ));
                }
                tag.push_str("] ");
                let mut line = format!("{tag}{truncated_content}");
                if let Some(url) = evidence_url.as_deref() {
                    line.push_str(&format!("\n  \u{21b3} evidence: {url}"));
                }
                line
            }).collect::<Vec<_>>().join("\n");
        let summary = format!("{header}{summary_body}\n\n---\n🔍 Cache hit");
        if rec_agent_id.is_some() && !scored.is_empty() {
            let now = chrono::Utc::now().timestamp();
            for (node, _) in &scored {
                let _ = server.silva.record_agent_access(&node.id, now).await;
            }
        }

        let prefix = session_context.unwrap_or_default();
        return Ok(CallToolResult::success(vec![ContentBlock::text(format!("{prefix}{summary}"))]));
    }

    // M6: Dual-level retrieval (LightRAG pattern) — opt-in via mode="dual"
    let mut candidates = if mode == "dual" {
        match crate::memory::dual_retrieval::dual_retrieve(
            &server.silva, &query, query_embedding.as_deref(), limit * 3,
        ).await {
            Ok(mut r) => {
                if !include_archived {
                    let archived_ids = server.silva.archived_lifecycle_ids_among(
                        &r.merged.iter().map(|(node, _)| node.id.clone()).collect::<Vec<_>>(),
                    ).await.unwrap_or_default();
                    r.merged.retain(|(node, _)| !archived_ids.contains(&node.id));
                }
                r.merged
            },
            Err(_) => vec![],
        }
    } else {
        vec![]
    };

    // ADR-011 §Fase 3: per-node LightRAG graph contribution from the fusion,
    // consumed by the LightReranker features and log_recall_feedback so
    // score_graph is a real signal instead of the fused score or 0.0.
    let mut graph_meta: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
    if candidates.is_empty() {
        // Stage 1: gather broad candidate pool from SilvaDB (always) — F2:
        // the HybridMemory fallback leg is gone; F3 migrated its unique
        // content into silva, so this pool is already complete without it.
        let candidate_pool = (limit * CANDIDATE_POOL_MULT.load(Ordering::Relaxed)).max(100);
        let filter = if episodic { Some("episodic") } else { None };
        if cascade {
            // Two-stage cascade: lexical-first with agreement gate; stage 2
            // embeds internally and hands the embedding back for the gate.
            if let Ok((cands, emb)) = server.silva.search_recall_cascade(
                &query,
                candidate_pool,
                filter,
                include_archived,
            ).await {
                candidates = cands;
                query_embedding = emb;
            }
        }
        if candidates.is_empty()
            && let Ok((mut results, meta)) = server.silva.search_hybrid_for_recall_detailed(
                    &query,
                    query_embedding.as_deref(),
                    candidate_pool,
                    filter,
                    false,
                    include_archived,
                )
                .await
        {
            graph_meta = meta.graph_contrib;
            candidates = std::mem::take(&mut results);
        }
    }

    // U98: el eco se quita ANTES del reranker para que no le ocupe la ventana.
    if server.recall_exclude_action_echo && !episodic {
        candidates.retain(|(n, _)| !is_action_echo(n));
    }

    // Stage 2: Jina cross-encoder rerank on top-50 candidates (if available)
    // This corrects the RRF score ordering with a true relevance signal.
    // D-160 f2: si el TTL lo soltó, esta consulta va sin rerank y se pide la
    // recarga al worker (no bloquea).
    if !server.reranker.is_loaded() {
        // D-160 f2 v2: `request_engine_reload` se salta si el denso YA está, y en
        // un recall en frío lo acaba de cargar el spawn_blocking de arriba: el
        // worker no despertaba y el reranker no volvía nunca.
        server.matcher.request_reload();
    }
    let reranker_actual = server.reranker.get();
    let docs: Result<Vec<(GraphNode, f32)>, anyhow::Error> = if let Some(ref reranker) = reranker_actual {
        let rerank_t0 = std::time::Instant::now();
        let rerank_pool = candidates.iter().take(RERANK_WINDOW.load(Ordering::Relaxed)).collect::<Vec<_>>();
        let texts: Vec<&str> = rerank_pool.iter().map(|(n, _)| n.content.as_str()).collect();
        let ranked = tokio::task::block_in_place(|| reranker.rerank(&effective_query, &texts)).unwrap_or_else(|err| {
            // Tarea Raíz 1: a rerank budget rejection after the bounded wait
            // is logged loudly (results still ship in RRF order — reranking
            // is an ordering refinement, not a precondition); the rejection
            // itself is counted in golden-signals inference_budget metrics.
            if err.to_string().contains("inference budget saturated") {
                tracing::warn!("recall rerank rejected by inference budget (saturation) — shipping RRF order");
            }
            (0..texts.len()).map(|i| (i, 0.0f32)).collect()
        });
        let (sq_w_rerank, sq_a_rerank) = sqlite_wait_delta(&server.silva, sqlite_w0, sqlite_a0);
        tracing::info!(gen_ai.operation.name = "recall_stage_rerank", stage_ms = rerank_t0.elapsed().as_millis() as u64, sqlite_wait_ms = sq_w_rerank, sqlite_acqs = sq_a_rerank, "recall stage: jina rerank");
        let reranked: Vec<(GraphNode, f32)> = ranked.into_iter()
            .filter_map(|(idx, logit)| {
                // Normalize cross-encoder logit to (0,1) with sigmoid before mixing with RRF scores
                let norm = 1.0f32 / (1.0 + (-logit).exp());
                rerank_pool.get(idx).map(|(n, _)| ((*n).clone(), norm))
            })
            .collect();
        tracing::info!("🔀 Jina reranker: {} candidates → {} reranked", rerank_pool.len(), reranked.len());
        Ok(reranked)
    } else {
        Ok(candidates)
    };

    match docs {
        Ok(docs) if docs.is_empty() => Ok(CallToolResult::success(vec![ContentBlock::text(NO_MEMORIES_FOUND)])),
        Ok(docs) => {
            // Cache the full results before filtering
            server.recall_cache.lock().await.put(effective_query.clone(), include_archived, docs.clone());
            let mut scored: Vec<(GraphNode, f32)> = docs;
            let aid = rec_agent_id.as_deref().unwrap_or("anonymous");

            // ADR-011 Coherence Gate: eliminate/penalize before anything downstream
            // (stigmergy reinforcement, hot context, eventual generative consumption)
            // trusts these nodes further.
            let gate_t0 = std::time::Instant::now();
            let (gated, gate_stats) = crate::security::coherence_gate::CoherenceGate::filter_with_scope(
                scored, &server.silva, query_embedding.as_deref(),
                server.coherence_gate_semantic_scope.as_str(),
                server.matcher.engine().map(|e| e.engine_id()).as_deref(),
            ).await;
            let (sq_w_gate2, sq_a_gate2) = sqlite_wait_delta(&server.silva, sqlite_w0, sqlite_a0);
            tracing::info!(gen_ai.operation.name = "recall_stage_gate", stage_ms = gate_t0.elapsed().as_millis() as u64, sqlite_wait_ms = sq_w_gate2, sqlite_acqs = sq_a_gate2, "recall stage: coherence gate (cache-miss path)");
            scored = gated;
            let gate_warning = gate_stats.should_warn();

            // Layer 4 hybrid: fire-and-forget 3-way classification on ALL survivors.
            // Supersedes the older observe_layer4() call that used to run here too
            // on the same penalized-nodes subset — removed to stop double-calling
            // the LLM on every recall (2026-07-30 connection audit).
            //
            // Opt-in gate ([security] coherence_gate_hybrid_enabled, default
            // false, 2026-08-28) — see the sibling call site above for why.
            if server.coherence_gate_hybrid_enabled {
                crate::security::coherence_gate::CoherenceGate::hybrid_classify(
                    &effective_query,
                    &scored,
                    server.silva.clone(),
                    query_embedding.map(|e| e.to_vec()),
                    &gate_stats.penalized_nodes.iter().map(|(n, _)| n.id.clone()).collect::<Vec<_>>(),
                );
            }

            if gate_stats.eliminated > 0 || gate_stats.penalized > 0 {
                tracing::info!(
                    "🛡️ Coherence Gate: {} eliminated, {} penalized of {} candidates",
                    gate_stats.eliminated, gate_stats.penalized, gate_stats.total
                );
            }

            let total_found = scored.len();

            // Filter out decayed nodes for display (weight < 0.15). Reranker threshold is 0.05
            // so weak-but-relevant nodes survive to be scored before display cutoff is applied.
            let min_weight = 0.05;
            if scored.iter().any(|(d, _)| d.weight >= min_weight) {
                scored.retain(|(d, _)| d.weight >= min_weight);
            }

            // M20-D: Filter out machinery nodes that pollute recall results
            scored.retain(|(d, _)| d.node_type != "routing_anchor" && d.node_type != "session_digest");

            apply_memory_isolation(&mut scored, &rec_agent_id).await;

            if let Some(aid_val) = rec_agent_id.as_ref() {
                let aid_pattern = format!("\"agent_id\":\"{aid_val}\"");
                let query_mentions_agent = query.to_lowercase().contains(&aid_val.to_lowercase());
                for (node, score) in &mut scored {
                    // Only boost agent_memory nodes when the query explicitly mentions the agent.
                    // Boosting all nodes with a matching agent_id caused mega-nodes (sprint summaries
                    // that mention every keyword) to crowd out specialized nodes.
                    if node.node_type == "agent_memory" && query_mentions_agent
                        && (node.metadata.contains(&aid_pattern) || node.content.contains(&format!("agent: {aid}")))
                    {
                        *score += 0.25;
                    }
                }
                scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            }

            // HOT CONTEXT: Boost recently recalled nodes (recency Ã—2.0)
            {
                let mut hc = server.hot_context.lock().await;
                let mut boosted_any = false;
                for (node, score) in &mut scored {
                    let boost = hc.boost_for(&node.id);
                    if boost > 1.0 {
                        *score = (*score as f64 * boost) as f32;
                        boosted_any = true;
                    }
                }
                if boosted_any {
                    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                    tracing::info!("🔥 Hot Context boost applied ({} hot nodes)", hc.snapshot().len());
                }
                // Insert top-3 results into hot context for next query
                for (node, _) in scored.iter().take(3) {
                    hc.touch(node.id.clone());
                }
            }

            // ADR-011 LightReranker: reorder by learned score when model available.
            // Additive, opt-in — if no trained model exists, scored is unchanged.
            if let Some(ref reranker) = server.light_reranker
                && reranker.is_active()
            {
                    // Pre-compute agent affinity for each candidate.
                    // Only queries recall_feedback when reranker is active (model exists).
                    let mut affinity_map: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
                    let agent_ref = rec_agent_id.as_deref().unwrap_or("");
                    for (node, _) in &scored {
                        if !affinity_map.contains_key(&node.id) {
                            let affinity = server.silva.agent_affinity_for_memory(&node.id, agent_ref).await.unwrap_or(0.0);
                            affinity_map.insert(node.id.clone(), affinity);
                        }
                    }
                    let candidates: Vec<(crate::router::light_reranker::RerankFeatures, usize)> = scored.iter()
                        .enumerate()
                        .map(|(idx, (node, score))| {
                            let days = chrono::Utc::now()
                                .signed_duration_since(
                                    node.created_at
                                        .as_deref()
                                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                                        .map(|dt| dt.naive_utc().and_utc())
                                        .unwrap_or_else(chrono::Utc::now),
                                )
                                .num_days()
                                .max(0) as f32;
                            // ADR-011 §Fase 3: real persisted features when available.
                            // score_graph now carries the node's actual LightRAG RRF
                            // contribution (0.0 fallback = the old proxy, only while
                            // pre-fix feedback rows are still in circulation).
                            let score_graph = *graph_meta.get(&node.id).unwrap_or(&0.0);
                            let recency_score = crate::memory::silva::SilvaDB::recency_score_from_created_at(node.created_at.as_deref())
                                .unwrap_or(1.0 / (1.0 + days));
                            (crate::router::light_reranker::RerankFeatures {
                                score_rrf: *score,
                                score_graph,
                                recency_score,
                                agent_affinity: *affinity_map.get(&node.id).unwrap_or(&0.0),
                            }, idx)
                        })
                        .collect();
                    let order = tokio::task::block_in_place(|| reranker.rerank(candidates));
                    if order.len() == scored.len() {
                        scored = order.into_iter().filter_map(|i| {
                            if i < scored.len() { Some(scored[i].clone()) } else { None }
                        }).collect();
                        tracing::info!("🎯 LightReranker reordered {} candidates", scored.len());
                    }
            }

            // Always truncate to the requested limit at the very end,
            // con la selección de evidencia por autoridad (1.5).
            let (scored, authority_note, authority_verdicts) =
                apply_authority_selection(server, scored, limit).await;
            let showing = scored.len();

            // STIGMERGY: Reinforce only nodes actually returned (post-truncate)
            for (node, _) in &scored {
                let _ = server.silva.reinforce_node(&node.id, 1.02).await;
                let _ = server.silva.touch_node(&node.id, aid, "recall").await;
            }
            tracing::info!("🧠 Rejuvenated {} nodes via recall (agent={})", scored.len(), aid);

            // ADR-011 Signal Loop: log which memories were actually shown to this
            // agent, so NightConsolidation's FeedbackSignalPhase can later resolve
            // whether they were referenced. Fire-and-forget, never blocks recall.
            if let Some(ref aid_val) = rec_agent_id {
                let task_hash: String = format!("{effective_query}|{aid_val}").bytes()
                    .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64))
                    .to_string();
                for (rank, (node, score)) in scored.iter().enumerate() {
                    // ADR-011 §Fase 3: real features when computable, None (SQL
                    // NULL) otherwise — graph_meta only has entries when the
                    // LightRAG traversal actually contributed, and the hybrid:
                    // synthetic nodes (HybridMemory docs) have no SilvaDB row to
                    // parse a timestamp from.
                    let score_graph = graph_meta.get(&node.id).copied();
                    let recency_score = if node.id.starts_with("hybrid:") {
                        None
                    } else {
                        crate::memory::silva::SilvaDB::recency_score_from_created_at(node.created_at.as_deref())
                    };
                    let _ = server.silva.log_recall_feedback(
                        &node.id, aid_val, &task_hash, &effective_query, rank as i64,
                        Some(*score), score_graph, recency_score,
                    ).await;
                }
            }

            let header = if gate_warning {
                let warning_msg = gate_stats.format_warning_details();
                format!("### Recall Results (Found {total_found}, Showing top {showing})\n\n{authority_note}{warning_msg}\n\n")
            } else {
                format!("### Recall Results (Found {total_found}, Showing top {showing})\n\n{authority_note}")
            };

            // WER — Weight Exposure in Recall (R21-4)
            // Expose score, weight, node_type and created_at so agents can audit
            // ALD decay, TMS contradictions, and retrieval quality directly.
            // M40-P4: status and source/author/evidence are fetched on demand
            // (see the cache-hit path above). N+1 fix: one batched query for
            // all ids instead of 2 round-trips per result.
            let recall_ids: Vec<String> = scored.iter().map(|(d, _)| d.id.clone()).collect();
            let recall_meta = server.silva.get_confidence_and_source_batch(&recall_ids).await;
            let mut statuses = Vec::with_capacity(scored.len());
            let mut source_infos: Vec<(Option<String>, Option<String>, Option<String>)> = Vec::with_capacity(scored.len());
            for (d, _) in &scored {
                let (confidence, source, author, evidence_url) = recall_meta
                    .get(&d.id)
                    .map(|(c, s, a, e)| (*c, s.clone(), a.clone(), e.clone()))
                    .unwrap_or((1.0, None, None, None));
                statuses.push(crate::memory::silva::memory_status(d.conflicted, d.valid_until, confidence));
                source_infos.push((source, author, evidence_url));
            }
            // Oleada 3-B: ver la ruta de caché; consulta original, sin prefijo.
            let recall_terms = query_terms(&query);
            let summary_body = scored.iter().zip(statuses.iter()).zip(source_infos.iter())
                .map(|(((d, score), status), (source, author, evidence_url))| {
                    let age = d.created_at.as_deref().unwrap_or("?");
                    let truncated_content = truncate_adaptive(&d.content, *score, compact, &recall_terms);
                    let mut tag = format!("- [score={:.2} weight={:.2} type={} age={} status={}", score, d.weight, d.node_type, age, status);
                    if let Some(s) = source.as_deref() {
                        tag.push_str(&format!(" source={s}"));
                    }
                    if let Some(a) = author.as_deref() {
                        tag.push_str(&format!(" author={a}"));
                    }
                    if let Some(v) = authority_verdicts.get(&d.id) {
                        tag.push_str(&format!(
                            " authority={} governs={}",
                            v.authority.as_str(),
                            v.can_govern_effect
                        ));
                    }
                    tag.push_str("] ");
                    let mut line = format!("{tag}{truncated_content}");
                    if let Some(url) = evidence_url.as_deref() {
                        line.push_str(&format!("\n  \u{21b3} evidence: {url}"));
                    }
                    line
                })
                .collect::<Vec<_>>().join("\n");
            let mut summary = format!("{header}{summary_body}");

            if mode == "collective" {
                let receiver = rec_agent_id.as_deref().unwrap_or("collective");
                if rec_agent_id.is_some() {
                    let broadcasts = server.mailbox
                        .get_recent_broadcasts(receiver, "broadcast", 2).await
                        .unwrap_or_default();
                    if !broadcasts.is_empty() {
                        let shared: String = broadcasts.iter()
                            .filter_map(|m| {
                                serde_json::from_str::<serde_json::Value>(&m.payload).ok()
                                    .and_then(|v| v.get("content").and_then(|c| c.as_str()).map(|s| s.to_string()))
                                    .map(|c| format!("- [colectivo, de {}] {}", m.sender_id, c))
                            })
                            .collect::<Vec<_>>().join("\n");
                        if !shared.is_empty() {
                            summary.push_str("\n\n📡 Conocimiento compartido por el colectivo:\n");
                            summary.push_str(&shared);
                        }
                    }
                }
            }

            if mode == "context"
                && !scored.is_empty() {
                    let neighbors = server.silva.get_context(&scored[0].0.id, 1).await.unwrap_or_default();
                    let root_id = &scored[0].0.id;
                    let related: String = neighbors.iter()
                        .filter(|n| n.id != *root_id)
                        .take(4)
                        // Oleada 3-B: mismo defecto con la consulta disponible;
                        // preview de 80c centrado en la coincidencia.
                        .map(|n| format!("- {}: {}", n.id, truncate_centered(&n.content, 80, &recall_terms)))
                        .collect::<Vec<_>>().join("\n");
                    if !related.is_empty() {
                        summary.push_str("\n\n### Conceptos relacionados\n");
                        summary.push_str(&related);
                    }
                }

            let using_embeddings = server.matcher.engine().is_some();
            let footer = if using_embeddings {
                "\n\n---\n🔍 Búsqueda: semántica (BGE-M3)"
            } else {
                "\n\n---\n⚠️ Búsqueda: solo texto (embeddings no cargados)"
            };
            let prefix = session_context.unwrap_or_default();
            let full_summary = format!("{prefix}{summary}{footer}");

            // ADR-012 Fase 1: actualizar last_agent_access para los nodos devueltos
            // (solo si hay agent_id y nodos devueltos)
            if rec_agent_id.is_some() && !scored.is_empty() {
                let now = chrono::Utc::now().timestamp();
                for (node, _) in &scored {
                    let _ = server.silva.record_agent_access(&node.id, now).await;
                }
            }

            Ok(CallToolResult::success(vec![ContentBlock::text(full_summary)]))
        }
        Err(e) => Ok(error_result(&format!("Memory search failed: {e}"))),
    }
}

/// Phase 0 del diseño de pool SQLite (2026-09-29): delta de la espera GLOBAL
/// de adquisición del Mutex de la conexión de SilvaDB entre el snapshot
/// inicial del recall y este stage. Devuelve (wait_ms, adquisiciones) —
/// es contención COMPARTIDA entre peticiones concurrentes, no espera
/// atribuible a esta petición en exclusiva; así se etiqueta en el log.
fn sqlite_wait_delta(
    silva: &crate::memory::silva::SilvaDB,
    w0: u64,
    a0: u64,
) -> (u64, u64) {
    let (w1, a1) = silva.sqlite_lock_wait_snapshot();
    ((w1.saturating_sub(w0)) / 1_000_000, a1.saturating_sub(a0))
}

/// Stopwords inglesas para centrar la ventana: la misma lista que quita
/// la consulta FTS (cierre 2.1), una sola fuente en tylluan-common.
use tylluan_common::text_tokenizer::STOPWORDS_EN;

/// Términos de consulta normalizados para centrar la ventana de recall
/// (oleada 3-B). Misma normalización que el índice FTS
/// (`tylluan_common::text_tokenizer`): minúsculas Unicode, tildes plegadas
/// conservando la ñ (año≠ano), stemming ligero ES y stopwords ES/EN fuera.
/// Tokens de 1 carácter fuera salvo CJK (un unigrama CJK sí es término):
/// una letra suelta casaría en cualquier sitio y centraría al azar.
fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for tok in tylluan_common::text_tokenizer::tokenize(query) {
        if STOPWORDS_EN.contains(&tok.as_str()) {
            continue;
        }
        let Some(term) = tylluan_common::text_tokenizer::normalize_es_token(&tok) else {
            continue;
        };
        let n = term.chars().count();
        let single_cjk = n == 1 && term.chars().next().is_some_and(tylluan_common::text_tokenizer::is_cjk);
        if (n >= 2 || single_cjk) && !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms
}

/// Coincidencias léxicas de los términos en el contenido:
/// (inicio, fin, índice de término) en índices de carácter. El escaneo
/// conserva la posición que `tokenize` pierde; cada token crudo se
/// normaliza con la misma función que la consulta, así índice, consulta
/// y ventana coinciden. CJK: unigramas y bigramas, como el tokenizador.
fn content_matches(chars: &[char], terms: &[String]) -> Vec<(usize, usize, usize)> {
    use tylluan_common::text_tokenizer::{is_cjk, is_combining_mark, normalize_es_token, tokenize};
    let term_index: std::collections::HashMap<&str, usize> =
        terms.iter().enumerate().map(|(i, t)| (t.as_str(), i)).collect();
    let mut matches = Vec::new();
    let push_token = |raw: String, start: usize, end: usize, matches: &mut Vec<(usize, usize, usize)>| {
        // CJK ya viene como unigrama/bigrama exacto: pasarlo por
        // `tokenize` devolvería primero el unigrama y el bigrama nunca
        // casaría como término propio.
        let norm = if raw.chars().next().is_some_and(is_cjk) {
            normalize_es_token(&raw)
        } else {
            tokenize(&raw).first().and_then(|t| normalize_es_token(t))
        };
        if let Some(norm) = norm
            && let Some(&idx) = term_index.get(norm.as_str())
        {
            matches.push((start, end, idx));
        }
    };
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if is_cjk(c) {
            push_token(c.to_string(), i, i + 1, &mut matches);
            if i + 1 < n && is_cjk(chars[i + 1]) {
                push_token(chars[i..i + 2].iter().collect(), i, i + 2, &mut matches);
            }
            i += 1;
        } else if c.is_alphanumeric() {
            let start = i;
            i += 1;
            while i < n
                && ((chars[i].is_alphanumeric() && !is_cjk(chars[i]))
                    || is_combining_mark(chars[i])
                    || matches!(chars[i], '\u{200C}' | '\u{200D}'))
            {
                i += 1;
            }
            push_token(chars[start..i].iter().collect(), start, i, &mut matches);
        } else {
            i += 1;
        }
    }
    matches.sort_by_key(|&(start, end, _)| (start, end));
    matches
}

/// ¿Se puede cortar entre `chars[i - 1]` y `chars[i]` sin partir un
/// grafema? Aproximación UAX #29 espejo de
/// `tylluan_common::text_tokenizer::grapheme_clusters` (marcas combinantes,
/// modificadores de emoji, ZWJ, conjunto índico tras virama, indicadores
/// regionales en pares, CRLF), pero por posiciones y sin asignar strings.
fn grapheme_boundaries(chars: &[char]) -> Vec<bool> {
    use tylluan_common::text_tokenizer::is_combining_mark;
    fn is_virama(c: char) -> bool {
        matches!(c,
            '\u{094D}' | '\u{09CD}' | '\u{0A4D}' | '\u{0ACD}' | '\u{0B4D}'
            | '\u{0BCD}' | '\u{0C4D}' | '\u{0CCD}' | '\u{0D4D}' | '\u{0DCA}'
            | '\u{17D1}' | '\u{17D3}' | '\u{1B45}' | '\u{A98B}' | '\u{A9C0}'
            | '\u{AAF6}' | '\u{EB9}' | '\u{1039}' | '\u{103A}')
    }
    let n = chars.len();
    let mut boundary = vec![true; n + 1];
    let mut regional_run = 0usize;
    for i in 0..n {
        let c = chars[i];
        let regional = ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
        if i > 0 {
            let p = chars[i - 1];
            let join = is_combining_mark(c)
                || ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
                || c == '\u{200D}'
                || p == '\u{200D}'
                || is_virama(p)
                || (regional && regional_run % 2 == 1)
                || (p == '\r' && c == '\n');
            boundary[i] = !join;
            if !regional {
                regional_run = 0;
            }
        }
        if regional {
            regional_run += 1;
        }
    }
    boundary
}

/// Trunca a `char_limit` caracteres de contenido centrando la ventana en
/// la mejor coincidencia léxica con la consulta (oleada 3-B: antes se
/// cortaba desde el inicio y un marcador al final de un nodo largo o
/// fusionado desaparecía de la vista).
///
/// - Presupuesto intacto: como mucho `char_limit` caracteres de contenido
///   (los marcadores `[+Nc]` van fuera, como antes el sufijo).
/// - Mejor ventana = más términos distintos cubiertos, luego más
///   coincidencias, luego la más centrada sobre ellas; si la cabeza ya
///   cubre lo mejor, se queda la cabeza (formato idéntico al anterior).
/// - Sin coincidencia léxica (paráfrasis/vector) se comporta como hoy:
///   inicio + `...[+Nc]`, sin regresión.
/// - Recorte indicado a ambos lados con conteos honestos de caracteres
///   ocultos: `[+Nc]...ventana...[+Mc]` (cada lado solo si oculta algo).
/// - Los cortes no parten grafemas (emoji ZWJ, banderas, acentos
///   combinantes, conjuntos índicos); la ventana puede quedar unos
///   caracteres por debajo del presupuesto por ese ajuste.
fn truncate_centered(content: &str, char_limit: usize, terms: &[String]) -> String {
    let chars: Vec<char> = content.chars().collect();
    let total = chars.len();
    if total <= char_limit {
        return content.to_string();
    }
    let matches = if terms.is_empty() {
        Vec::new()
    } else {
        content_matches(&chars, terms)
    };
    if matches.is_empty() {
        // Comportamiento anterior exacto.
        return format!(
            "{}...[+{}c]",
            chars[..char_limit].iter().collect::<String>(),
            total - char_limit
        );
    }

    let max_start = total - char_limit;
    // Candidatas: la cabeza, y por coincidencia la ventana centrada en
    // ella, la que empieza en ella y la que acaba en ella. El óptimo de
    // cobertura se alcanza en una de esas posiciones (deslizar hasta que
    // un borde toca una coincidencia no pierde cobertura).
    let mut candidates: Vec<usize> = vec![0];
    for &(start, end, _) in &matches {
        let span = (end - start).min(char_limit);
        candidates.push(start.saturating_sub((char_limit - span) / 2).min(max_start));
        candidates.push(start.min(max_start));
        candidates.push(end.saturating_sub(char_limit).min(max_start));
    }
    candidates.sort_unstable();
    candidates.dedup();

    // (distintos, coincidencias, es_cabeza, -descentrado, -inicio): mayor gana.
    // Ventana deslizante sobre candidatas ordenadas: lo/hi solo avanzan,
    // conteos por termino y maximo de fin con deque monotona. Lineal en
    // coincidencias + candidatas; antes cada candidata reescaneaba su
    // ventana (cuadratico en un nodo enorme con miles de coincidencias).
    // (distintos, coincidencias, es_cabeza, -descentrado, -inicio,
    // inicio, span_inicio, span_fin)
    type WindowKey = (usize, usize, bool, i64, i64, usize, usize, usize);
    let mut best: Option<WindowKey> = None;
    let mut term_counts = vec![0usize; terms.len()];
    let mut distinct = 0usize;
    let mut lo = 0usize;
    let mut hi = 0usize;
    let mut max_end_deque: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    for &s in &candidates {
        while hi < matches.len() && matches[hi].0 < s + char_limit {
            let idx = matches[hi].2;
            if term_counts[idx] == 0 {
                distinct += 1;
            }
            term_counts[idx] += 1;
            while max_end_deque
                .back()
                .is_some_and(|&i| matches[i].1 <= matches[hi].1)
            {
                max_end_deque.pop_back();
            }
            max_end_deque.push_back(hi);
            hi += 1;
        }
        while lo < hi && matches[lo].0 < s {
            let idx = matches[lo].2;
            term_counts[idx] -= 1;
            if term_counts[idx] == 0 {
                distinct -= 1;
            }
            if max_end_deque.front() == Some(&lo) {
                max_end_deque.pop_front();
            }
            lo += 1;
        }
        if lo >= hi {
            continue;
        }
        let span_start = matches[lo].0;
        let span_end = max_end_deque
            .front()
            .map(|&i| matches[i].1)
            .unwrap_or(s);
        let off_center = ((2 * s + char_limit) as i64 - (span_start + span_end) as i64).abs();
        let key = (
            distinct,
            hi - lo,
            s == 0,
            -off_center,
            -(s as i64),
            s,
            span_start,
            span_end,
        );
        if best.is_none_or(|b| key > b) {
            best = Some(key);
        }
    }
    let Some((_, _, _, _, _, chosen, _span_start, span_end)) = best else {
        return format!(
            "{}...[+{}c]",
            chars[..char_limit].iter().collect::<String>(),
            total - char_limit
        );
    };

    // Ajuste a fronteras de grafema sin perder la coincidencia ni pasar
    // el presupuesto: atrás el inicio y el fin; si eso recorta el span
    // que la ventana elegida cubría, adelante el fin y se compensa
    // adelantando el inicio.
    let boundary = grapheme_boundaries(&chars);
    let snap_back = |mut i: usize| {
        while i > 0 && !boundary[i] {
            i -= 1;
        }
        i
    };
    let snap_forward = |mut i: usize| {
        while i < total && !boundary[i] {
            i += 1;
        }
        i
    };
    let mut start = snap_back(chosen);
    let mut end = snap_back((start + char_limit).min(total));
    let covered_end = span_end.min(chosen + char_limit);
    if end < covered_end {
        end = snap_forward(covered_end);
        if end - start > char_limit {
            start = snap_forward(end - char_limit);
        }
    }
    if end <= start {
        // Un solo grafema más largo que el presupuesto (cadena ZWJ
        // patológica): se muestra parcial antes que vacío. Límite escrito.
        end = (start + char_limit).min(total);
    }

    let window: String = chars[start..end].iter().collect();
    let mut out = String::new();
    if start > 0 {
        out.push_str(&format!("[+{start}c]..."));
    }
    out.push_str(&window);
    if end < total {
        out.push_str(&format!("...[+{}c]", total - end));
    }
    out
}

/// Presupuesto por relevancia, como antes (score alto = más contexto).
/// Interruptor del operador ya existente, sin config nueva (anti-jaula):
/// `compact=false` en la llamada muestra el contenido entero; con
/// `compact=true` (default) solo cambia QUÉ ventana se muestra, no cuánto
/// ni se bloquea nada.
fn truncate_adaptive(content: &str, score: f32, compact: bool, terms: &[String]) -> String {
    if !compact {
        return content.to_string();
    }
    let char_limit = if score >= 0.85 {
        1000
    } else if score < 0.50 {
        250
    } else {
        500
    };
    truncate_centered(content, char_limit, terms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jaccard_similarity_basic() {
        assert!((jaccard_similarity("", "") - 0.0).abs() < 1e-9);
        assert!((jaccard_similarity("hello world", "hello world") - 1.0).abs() < 1e-9);
        assert!((jaccard_similarity("hello world", "world hello") - 1.0).abs() < 1e-9);
        assert!((jaccard_similarity("hello world", "hello there") - 1.0 / 3.0).abs() < 1e-9);
        assert!((jaccard_similarity("abc def", "ghi jkl") - 0.0).abs() < 1e-9);
        assert!((jaccard_similarity("hello world foo", "hello world bar") - 2.0 / 4.0).abs() < 1e-9);
    }

    #[test]
    fn test_truncate_adaptive() {
        let long_text = "a".repeat(1200);
        // Sin términos: comportamiento anterior exacto.
        let sin_terminos: &[String] = &[];

        // High score (>= 0.85) -> 1000 char limit
        let res_high = truncate_adaptive(&long_text, 0.90, true, sin_terminos);
        assert_eq!(res_high, format!("{}...[+200c]", "a".repeat(1000)));

        // Medium score -> 500 char limit
        let res_med = truncate_adaptive(&long_text, 0.70, true, sin_terminos);
        assert_eq!(res_med, format!("{}...[+700c]", "a".repeat(500)));

        // Low score (< 0.50) -> 250 char limit
        let res_low = truncate_adaptive(&long_text, 0.40, true, sin_terminos);
        assert_eq!(res_low, format!("{}...[+950c]", "a".repeat(250)));

        // Compact false -> no truncation (interruptor del operador)
        let res_no_compact = truncate_adaptive(&long_text, 0.40, false, &query_terms("a"));
        assert_eq!(res_no_compact.len(), 1200);
    }

    /// Extrae (ocultos_antes, ventana, ocultos_despues) del formato
    /// `[+Nc]...ventana...[+Mc]` para verificar conteos honestos.
    fn parse_ventana(out: &str) -> (usize, String, usize) {
        let mut resto = out;
        let mut antes = 0usize;
        if let Some(r) = resto.strip_prefix("[+") {
            let (num, r) = r.split_once("c]...").expect("prefijo [+Nc]...");
            antes = num.parse().expect("conteo antes");
            resto = r;
        }
        let mut despues = 0usize;
        if let Some(pos) = resto.rfind("...[+") {
            let cola = &resto[pos + 5..];
            if let Some(num) = cola.strip_suffix("c]") {
                despues = num.parse().expect("conteo despues");
                resto = &resto[..pos];
            }
        }
        (antes, resto.to_string(), despues)
    }

    #[test]
    fn recall_ventana_marcador_unico_al_final_visible() {
        // El defecto en vivo: marcador al final de un nodo largo/fusionado.
        let content = format!("{} marcadorfinal", "relleno ".repeat(150));
        let total = content.chars().count();
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("marcadorfinal"));
        assert!(out.contains("marcadorfinal"), "marcador visible: {out}");
        let (antes, ventana, despues) = parse_ventana(&out);
        assert_eq!(despues, 0, "sin recorte tras el marcador");
        assert_eq!(ventana.chars().count(), 500, "presupuesto exacto");
        assert_eq!(antes + ventana.chars().count() + despues, total, "conteos honestos");
        assert!(ventana.ends_with("marcadorfinal"));
    }

    #[test]
    fn recall_ventana_coincidencia_en_medio_centrada() {
        let content = format!("{} marcadorfinal {}", "a".repeat(600), "b".repeat(600));
        let total = content.chars().count();
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("marcadorfinal"));
        let (antes, ventana, despues) = parse_ventana(&out);
        assert!(antes > 0 && despues > 0, "recorte a ambos lados: {out}");
        assert_eq!(antes + ventana.chars().count() + despues, total);
        assert_eq!(ventana.chars().count(), 500, "presupuesto exacto");
        let pos = ventana.find("marcadorfinal").expect("visible");
        assert!((200..300).contains(&pos), "centrado, pos={pos}");
    }

    #[test]
    fn recall_ventana_sin_coincidencia_como_antes() {
        // Paráfrasis/vector: ningún término léxico en el contenido.
        let content = "a".repeat(1200);
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("parafrasis semantica"));
        assert_eq!(out, format!("{}...[+700c]", "a".repeat(500)));
        // Y con la coincidencia ya en la cabeza, tampoco se mueve.
        let content = format!("marcadorfinal {}", "a".repeat(1200));
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("marcadorfinal"));
        assert!(out.starts_with("marcadorfinal "), "cabeza intacta: {out:.60}");
        assert!(!out.starts_with("[+"), "sin prefijo si no oculta antes");
    }

    #[test]
    fn recall_ventana_contenido_corto_intacto() {
        let terms = query_terms("marcadorfinal");
        assert_eq!(truncate_adaptive("hola marcadorfinal", 0.40, true, &terms), "hola marcadorfinal");
        assert_eq!(truncate_centered("corto", 80, &terms), "corto");
    }

    #[test]
    fn recall_ventana_normalizacion_es_en_enye() {
        // Tildes plegadas y mayúsculas: "revision" casa con "revisión".
        let content = format!("{} revisión final", "relleno ".repeat(150));
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("REVISION"));
        assert!(out.contains("revisión"), "tilde plegada: {out}");
        // ñ≠n: "cumpleanos" NO casa con "cumpleaños" (comportamiento
        // anterior); "cumpleaños" sí.
        let content = format!("{} cumpleaños", "relleno ".repeat(150));
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("cumpleanos"));
        assert!(!out.contains("cumpleaños"), "ñ no se pliega a n: {out}");
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("cumpleaños"));
        assert!(out.contains("cumpleaños"), "ñ exacta visible: {out}");
        // Stemming ES simétrico: medicinas/medicina.
        let content = format!("{} la medicina diaria", "relleno ".repeat(150));
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("medicinas"));
        assert!(out.contains("medicina"), "stem ES: {out}");
        // Stopwords EN no centran: "the" está en todas partes, manda "owl".
        let content = format!("{} the owl watches", "the ".repeat(300));
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("the owl"));
        assert!(out.contains("owl"), "stopword EN fuera: {out}");
    }

    #[test]
    fn recall_ventana_mejor_cobertura_distintos() {
        // Repeticiones de un término al principio no ganan a la ventana
        // que cubre los dos términos distintos al final.
        let content = format!(
            "{} {} lechuza memoria",
            "lechuza ".repeat(20),
            "relleno ".repeat(150)
        );
        let out = truncate_adaptive(&content, 0.70, true, &query_terms("lechuza memoria"));
        assert!(out.contains("memoria"), "cubre ambos términos: {out}");
        let (_, ventana, _) = parse_ventana(&out);
        assert!(ventana.chars().count() <= 500, "presupuesto respetado");
    }

    #[test]
    fn recall_ventana_unicode_emoji_sin_partir() {
        // Familia ZWJ (7 caracteres) a caballo del inicio natural de la
        // ventana (total-250 cae dentro del emoji): no se parte, el
        // marcador sigue visible y el conteo de antes es honesto.
        let familia = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let content = format!("{}{}{} marcadorfinal", "a".repeat(600), familia, "b".repeat(233));
        let total = content.chars().count();
        let out = truncate_adaptive(&content, 0.40, true, &query_terms("marcadorfinal"));
        assert!(out.contains("marcadorfinal"), "marcador visible: {out}");
        assert!(
            !out.contains('👨') || out.contains(familia),
            "emoji entero o ausente, nunca partido: {out}"
        );
        let (antes, ventana, despues) = parse_ventana(&out);
        assert_eq!(antes + ventana.chars().count() + despues, total, "conteos honestos");
        assert!(ventana.chars().count() <= 250, "presupuesto respetado");

        // Acento combinante y bandera (par regional) en el contenido:
        // la ventana no empieza por una marca combinante suelta.
        let content = format!(
            "{} café cafe\u{301} 🇪🇸 marcadorfinal",
            "relleno ".repeat(150)
        );
        let out = truncate_adaptive(&content, 0.40, true, &query_terms("marcadorfinal cafe"));
        assert!(out.contains("marcadorfinal"), "visible: {out}");
        let (_, ventana, _) = parse_ventana(&out);
        assert!(
            !ventana.chars().next().is_some_and(tylluan_common::text_tokenizer::is_combining_mark),
            "sin marca suelta al inicio: {ventana}"
        );
        assert!(ventana.chars().count() <= 250, "presupuesto respetado");
    }

    #[test]
    fn recall_ventana_cjk_bigrama_casa_como_termino() {
        // El bigrama 猫头 debe casar como término propio, no solo sus
        // unigramas: si no, la cobertura distinta se cuenta mal.
        let terms = query_terms("猫头鹰");
        let bigram_idx = terms.iter().position(|t| t == "猫头").expect("bigrama en términos");
        let content = format!("{} 猫头鹰守", "relleno ".repeat(150));
        let chars: Vec<char> = content.chars().collect();
        let matches = content_matches(&chars, &terms);
        assert!(
            matches.iter().any(|&(_, _, idx)| idx == bigram_idx),
            "bigrama casado: {matches:?} terms={terms:?}"
        );
        let out = truncate_adaptive(&content, 0.40, true, &terms);
        assert!(out.contains("猫头鹰"), "visible: {out}");
    }

    #[test]
    fn recall_ventana_presupuesto_por_relevancia() {
        let content = format!("{} marcadorfinal {}", "a".repeat(900), "b".repeat(900));
        for (score, limite) in [(0.90, 1000), (0.70, 500), (0.40, 250)] {
            let out = truncate_adaptive(&content, score, true, &query_terms("marcadorfinal"));
            let (antes, ventana, despues) = parse_ventana(&out);
            assert_eq!(ventana.chars().count(), limite, "score={score}");
            assert_eq!(
                antes + ventana.chars().count() + despues,
                content.chars().count(),
                "conteos honestos score={score}"
            );
            assert!(ventana.contains("marcadorfinal"));
        }
    }

    async fn test_server() -> TylluanServer {
        use crate::registry::guild_process::GuildRegistry;
        use crate::router::catalog::builtin_catalog;
        use crate::router::matcher::GuildMatcher;
        use crate::memory::silva::SilvaDB;
        use crate::memory::mailbox::Mailbox;
        use crate::memory::agent_nodes::AgentNodeRouter;
        use std::path::PathBuf;
        use std::sync::Arc;
        use tokio::sync::RwLock;
        use tokio::sync::broadcast;

        let reg = GuildRegistry::new(PathBuf::from("."), 300, Default::default(), 3);
        let test_reg = Arc::new(RwLock::new(reg));
        let matcher = GuildMatcher::new(builtin_catalog());
        let (tx, _) = broadcast::channel(16);
        let node_router = AgentNodeRouter::new(tx);
        let doctor = Arc::new(crate::doctor::Doctor::new(
            test_reg.clone(),
            Arc::new(SilvaDB::in_memory().await.unwrap()),
            Arc::new(std::sync::Mutex::new(crate::curriculum::CurriculumLearner::new_in_memory(5).unwrap())),
        ));
        TylluanServer::new(
            test_reg,
            Arc::new(matcher),
            Arc::new(SilvaDB::in_memory().await.unwrap()),
            Arc::new(Mailbox::in_memory().await.unwrap()),
            doctor,
            node_router,
        )
    }

    /// Frente 1 (T891): el tail-read de `@coloquio:<canal>` calculaba
    /// offset = last_turn - limit — un valor basado en TURN aplicado al
    /// OFFSET de filas de get_thread. Con turnos no consecutivos (huecos
    /// reales en cada canal) aterrizaba más allá del final y devolvía 0
    /// mensajes. El camino sin offset debe devolver los últimos mensajes
    /// independientemente de los huecos de turno.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coloquio_tail_read_handles_sparse_turns() {
        use crate::memory::coloquio::ColoquioDb;
        use std::sync::Arc;
        let db = Arc::new(ColoquioDb::new(":memory:").unwrap());
        db.insert_test_turn("sparse", "a", "msg one", 1);
        db.insert_test_turn("sparse", "b", "msg two", 2);
        db.insert_test_turn("sparse", "c", "msg three", 200);

        let mut server = test_server().await;
        server.coloquio = Some(db.clone());

        let args = Some(serde_json::Map::from_iter([
            ("query".to_string(), serde_json::json!("@coloquio:sparse")),
            ("limit".to_string(), serde_json::json!(5)),
            ("mode".to_string(), serde_json::json!("personal")),
        ]));
        let res = handle_tylluan_recall(&server, args).await.unwrap();
        let text = res
            .content
            .first()
            .and_then(|c| c.as_text().map(|t| t.text.clone()))
            .unwrap_or_default();
        assert!(
            text.contains("msg one") && text.contains("msg two") && text.contains("msg three"),
            "tail read must return messages despite turn gaps; got: {text}"
        );
        assert!(
            !text.contains("#sparse is empty"),
            "must not report empty channel; got: {text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_handler_recall_episodic_filter() {
        let server = test_server().await;
        
        // 1. Insertar dos tipos de nodos en SilvaDB
        server.silva.upsert_node("n1", "episodic", "Mensaje de coloquio episódico de testeo", "{}").await.unwrap();
        server.silva.upsert_node("n2", "lesson", "Lección de testeo general", "{}").await.unwrap();

        // 2. Invocar recall con episodic = true
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("episódico".to_string()));
        args.insert("episodic".to_string(), serde_json::Value::Bool(true));
        
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = result.content[0].as_text().unwrap();
        
        // Debe encontrar el episódico pero no el de lección
        assert!(text.text.contains("episódico"), "Debe retornar el nodo episódico: {text:?}");
        assert!(!text.text.contains("general"), "No debe retornar el nodo de lección: {text:?}");
        
        // 3. Invocar recall sin episodic (por defecto busca todo)
        let mut args_all = serde_json::Map::new();
        args_all.insert("query".to_string(), serde_json::Value::String("testeo".to_string()));
        
        let result_all = handle_tylluan_recall(&server, Some(args_all)).await.unwrap();
        let text_all = result_all.content[0].as_text().unwrap();
        assert!(text_all.text.contains("episódico") && text_all.text.contains("general"), "Debe contener ambos: {text_all:?}");
    }

    // ── Edge case tests ───────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_empty_query_returns_error() {
        let server = test_server().await;
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(result.is_error.unwrap_or(false), "empty query must return error");
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("requires a non-empty"), "error must mention empty query");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_no_results_returns_empty_message() {
        let server = test_server().await;
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("xyznonexistent_99".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!result.is_error.unwrap_or(false), "no results is not an error");
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("No memories found"), "must say no memories found");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_telemetry_counts_calls_and_empties() {
        // D-5: contadores de proceso. Se comparan con `>` (nunca `+1`) porque
        // otros tests del mismo binario pueden incrementarlos en paralelo: el
        // invariante que se comprueba es que la llamada cuenta, no la cuota.
        let server = test_server().await;
        let telemetry = crate::recall_telemetry::recall_telemetry();
        let calls_before = telemetry.calls();
        let empty_before = telemetry.empty_calls();

        let mut args = serde_json::Map::new();
        args.insert(
            "query".to_string(),
            serde_json::Value::String("xyznonexistent_telemetry_42".to_string()),
        );
        let _ = handle_tylluan_recall(&server, Some(args)).await.unwrap();

        assert!(telemetry.calls() > calls_before, "la llamada debe quedar registrada");
        assert!(
            telemetry.empty_calls() > empty_before,
            "una query sin memorias debe contar como llamada vacía"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_output_exposes_memory_status() {
        // M40-P4: an agent asking "why do you believe this" should see the status
        // in the recall output itself, not have to guess or call a separate tool.
        let server = test_server().await;
        server.silva.upsert_node("s1", "concept", "confirmed status memory status test node", "{}").await.unwrap();
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("confirmed status memory status test".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("status=confirmed"), "a freshly written, unconflicted node must show status=confirmed: {text:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_output_exposes_source_author_evidence() {
        // M40-P4 (second cut): source/author/evidence_url should appear in recall
        // output when set, and be absent when not set.
        let server = test_server().await;
        use crate::memory::silva::nodes::NodeWriteOptions;
        server.silva.upsert_node_with_validity(
            "src1", "concept", "source author evidence test node for recall",
            "{}",
            NodeWriteOptions::new("agent_generated")
                .source(Some("user_conversation"))
                .author(Some("agent:deep"))
                .evidence_url(Some("https://example.com/evidence/1")),
        ).await.unwrap();
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("source author evidence test".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("source=user_conversation"), "recall output must include source: {text:?}");
        assert!(text.text.contains("author=agent:deep"), "recall output must include author: {text:?}");
        assert!(text.text.contains("evidence: https://example.com/evidence/1"), "recall output must include evidence URL: {text:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_filters_routing_anchor_nodes() {
        let server = test_server().await;
        server.silva.upsert_node("r1", "routing_anchor", "routing anchor data content", "{}").await.unwrap();
        server.silva.upsert_node("n1", "concept", "normal concept node for routing anchor test", "{}").await.unwrap();

        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("routing anchor".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = result.content[0].as_text().unwrap();
        // routing_anchor must be filtered out; result should not error
        assert!(!text.text.contains("routing_anchor"), "routing_anchor must be filtered from recall");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_filters_session_digest_nodes() {
        let server = test_server().await;
        server.silva.upsert_node("d1", "session_digest", "session digest content for test filtering", "{}").await.unwrap();
        server.silva.upsert_node("n1", "concept", "normal concept node for digest test", "{}").await.unwrap();

        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("session digest".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = result.content[0].as_text().unwrap();
        assert!(!text.text.contains("session_digest"), "session_digest must be filtered from recall");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_honors_limit_parameter() {
        let server = test_server().await;
        for i in 0..5 {
            let id = format!("limit_n{i}");
            server.silva.upsert_node(&id, "concept", &format!("limit test node {i}"), "{}").await.unwrap();
        }
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("limit test".to_string()));
        args.insert("limit".to_string(), serde_json::Value::Number(serde_json::Number::from(2u32)));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!result.is_error.unwrap_or(false));
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("Showing top 2"), "limit=2 must show top 2");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_with_agent_id_does_not_error() {
        let server = test_server().await;
        server.silva.upsert_node("a1", "concept", "agent scoped data recall test", "{}").await.unwrap();
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("recall".to_string()));
        args.insert("agent_id".to_string(), serde_json::Value::String("test-agent-1".to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!result.is_error.unwrap_or(false), "agent_id must not cause errors");
    }

    /// PREFIJO-ARREGLO (base 04cc6068): la pata FTS recibe la consulta
    /// ORIGINAL, no effective_query (el prefijo «agent: {aid}» se queda solo
    /// para la clave de caché, el embedding y el reranker). El prefijo
    /// entra en la pata FTS y los términos raros del agent_id (banco,
    /// migrado...) reordenan el bm25: medido en PREFIJO-RECALL-strata3, 0
    /// mejoras y hasta 12 de 60 preguntas empeoradas. En este banco de
    /// prueba los 5 candidatos con los términos raros del agent_id
    /// (banco-migrado-estrategia) ganan por bm25 al dorado y lo sacan del
    /// top-5 (limit=5); sin el prefijo en la pata FTS sale. El control sin
    /// agent_id debe salir siempre: si también él cae, el fallo es del banco
    /// (el arreglo no lo puede arreglar).
    #[tokio::test(flavor = "multi_thread")]
    async fn recall_agent_prefix_does_not_push_memory_out() {
        const PREGUNTA: &str = "informe de ventas del trimestre zorba";
        const AGENTE_RARO: &str = "banco-migrado-estrategia";

        async fn seed(server: &TylluanServer) {
            // 20 nodos con las palabras de la pregunta: frecuentes, idf bajo.
            for i in 0..20 {
                server.silva
                    .upsert_node(
                        &format!("prefijo_filler_{i}"),
                        "lesson",
                        "informe de ventas del trimestre",
                        "{}",
                    )
                    .await
                    .unwrap();
            }
            // 5 candidatos con las palabras raras del agent_id.
            for i in 0..5 {
                server.silva
                    .upsert_node(
                        &format!("prefijo_decoy_{i}"),
                        "lesson",
                        "banco migrado estrategia de salida",
                        "{}",
                    )
                    .await
                    .unwrap();
            }
            // El dorado: la pregunta más un término único (zorba).
            server.silva
                .upsert_node(
                    "prefijo_gold",
                    "lesson",
                    "informe de ventas del trimestre con zorba",
                    "{}",
                )
                .await
                .unwrap();
        }

        // Control: sin agent_id la pata FTS ve solo las palabras de la
        // pregunta y el dorado debe salir.
        let server = test_server().await;
        seed(&server).await;
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String(PREGUNTA.to_string()));
        let res = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = res.content[0].as_text().unwrap().text.clone();
        assert!(
            text.contains("zorba"),
            "control sin agent_id: el recuerdo debe salir; si no, el fallo es del banco: {text}"
        );

        // Con un agent_id de palabras raras el recuerdo NO debe caer: el
        // prefijo puede quedarse en la caché/el embedding/el reranker, pero
        // la pata FTS busca con las palabras de la pregunta.
        let server = test_server().await;
        seed(&server).await;
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String(PREGUNTA.to_string()));
        args.insert(
            "agent_id".to_string(),
            serde_json::Value::String(AGENTE_RARO.to_string()),
        );
        let res = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        let text = res.content[0].as_text().unwrap().text.clone();
        assert!(
            text.contains("zorba"),
            "el recuerdo no debe caer con un agent_id de palabras raras: {text}"
        );
    }

    /// PREFIJO-ARREGLO: la clave de caché conserva el agent_id
    /// (effective_query = «agent: {aid} {query}»), así que dos agentes no
    /// comparten entrada de caché: mismo agente → hit; agente distinto →
    /// miss (jaccard entre claves <= 0.85).
    #[test]
    fn recall_cache_key_separates_agents() {
        let mut cache = RecallCache::new(4);
        let node = GraphNode {
            id: "cache_sep_1".into(),
            node_type: "lesson".into(),
            content: "contenido".into(),
            metadata: "{}".into(),
            weight: 1.0,
            protected: false,
            conflicted: false,
            topic_key: None,
            created_at: None,
            updated_at: None,
            last_touched: chrono::Utc::now(),
            valid_from: None,
            valid_until: None,
            shareable: false,
            content_hash: String::new(),
            provenance: "local".into(),
        };
        cache.put("agent: alpha informe de ventas".to_string(), false, vec![(node, 1.0)]);
        assert!(
            cache.get("agent: alpha informe de ventas", false).is_some(),
            "mismo agente y misma consulta: debe ser hit de caché"
        );
        assert!(
            cache.get("agent: beta informe de ventas", false).is_none(),
            "agente distinto: la clave de caché debe separar agentes"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_cache_miss_only_reinforces_top_limit_nodes() {
        let server = test_server().await;
        for i in 0..5 {
            let id = format!("cmiss_n{i}");
            server.silva.upsert_node(&id, "concept", &format!("cache miss stigmergy item {i}"), "{}").await.unwrap();
        }

        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String("cache miss stigmergy item".to_string()));
        args.insert("limit".to_string(), serde_json::Value::Number(serde_json::Number::from(2u32)));
        let res = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!res.is_error.unwrap_or(false));
        let text = res.content[0].as_text().unwrap();
        assert!(!text.text.contains("Cache hit"));

        let mut reinforced_count = 0;
        let mut unreinforced_count = 0;
        for i in 0..5 {
            let id = format!("cmiss_n{i}");
            let node = server.silva.get_node(&id).await.unwrap().unwrap();
            if (node.weight - 1.02).abs() < 1e-4 {
                reinforced_count += 1;
            } else if (node.weight - 1.0).abs() < 1e-4 {
                unreinforced_count += 1;
            }
        }
        assert_eq!(reinforced_count, 2, "only 2 returned nodes should be reinforced on cache miss");
        assert_eq!(unreinforced_count, 3, "the 3 non-returned nodes should remain at weight 1.0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recall_cache_hit_only_reinforces_top_limit_nodes() {
        let server = test_server().await;
        for i in 0..5 {
            let id = format!("chit_n{i}");
            server.silva.upsert_node(&id, "concept", &format!("cache hit stigmergy item {i}"), "{}").await.unwrap();
        }
        // First recall populates the cache with 5 items
        let mut args1 = serde_json::Map::new();
        args1.insert("query".to_string(), serde_json::Value::String("cache hit stigmergy item".to_string()));
        args1.insert("limit".to_string(), serde_json::Value::Number(serde_json::Number::from(5u32)));
        let res1 = handle_tylluan_recall(&server, Some(args1)).await.unwrap();
        assert!(!res1.is_error.unwrap_or(false));

        // Reset weights back to 1.0 for all nodes to test cache-hit post-truncate behavior in isolation
        for i in 0..5 {
            let id = format!("chit_n{i}");
            server.silva.set_weight(&id, 1.0).await.unwrap();
        }

        // Second recall hits the cache, but requesting limit = 2
        let mut args2 = serde_json::Map::new();
        args2.insert("query".to_string(), serde_json::Value::String("cache hit stigmergy item".to_string()));
        args2.insert("limit".to_string(), serde_json::Value::Number(serde_json::Number::from(2u32)));
        let res2 = handle_tylluan_recall(&server, Some(args2)).await.unwrap();
        let text2 = res2.content[0].as_text().unwrap();
        assert!(text2.text.contains("Cache hit"), "second recall must be a cache hit: {text2:?}");

        // Exactly 2 nodes should have been reinforced to 1.02; 3 must remain at 1.0
        let mut reinforced_count = 0;
        let mut unreinforced_count = 0;
        for i in 0..5 {
            let id = format!("chit_n{i}");
            let node = server.silva.get_node(&id).await.unwrap().unwrap();
            if (node.weight - 1.02).abs() < 1e-4 {
                reinforced_count += 1;
            } else if (node.weight - 1.0).abs() < 1e-4 {
                unreinforced_count += 1;
            }
        }
        assert_eq!(reinforced_count, 2, "only 2 returned nodes should be reinforced on cache hit");
        assert_eq!(unreinforced_count, 3, "the 3 non-returned nodes should remain at weight 1.0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_cache_hit_in_dual_mode_skips_dense_embedding() {
        let server = test_server().await;
        let query = "dual mode test query";

        let node = GraphNode {
            id: "cached_node_dual_1".to_string(),
            node_type: "concept".to_string(),
            content: "cached dual mode content".to_string(),
            metadata: "{}".to_string(),
            weight: 1.0,
            protected: false,
            conflicted: false,
            topic_key: None,
            created_at: None,
            updated_at: None,
            last_touched: chrono::Utc::now(),
            valid_from: None,
            valid_until: None,
            shareable: false,
            content_hash: "".to_string(),
            provenance: "".to_string(),
        };
        server.silva.upsert_node("cached_node_dual_1", "concept", "cached dual mode content", "{}").await.unwrap();
        server.recall_cache.lock().await.put(
            query.to_string(),
            false,
            vec![(node, 1.0)],
        );

        // Recall with mode = "dual" (which sets cascade = false)
        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String(query.to_string()));
        args.insert("mode".to_string(), serde_json::Value::String("dual".to_string()));
        args.insert("limit".to_string(), serde_json::Value::Number(serde_json::Number::from(1u32)));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!result.is_error.unwrap_or(false));
        let text = result.content[0].as_text().unwrap();
        assert!(text.text.contains("Cache hit"), "must be a cache hit: {text:?}");

        // Eager embedding should NOT have been evaluated into query_embed_cache on cache hit
        assert!(server.silva.query_embed_cache.get(query).is_none(), "query_embed_cache must not have an entry because eager embed was skipped on cache hit");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recall_output_encoding_no_mojibake() {
        let server = test_server().await;
        let query = "encoding regression test query";

        // Upsert a test node matching query
        server.silva.upsert_node("enc_node_1", "concept", "encoding regression test query content probando codificacion UTF-8", "{}").await.unwrap();

        let mut args = serde_json::Map::new();
        args.insert("query".to_string(), serde_json::Value::String(query.to_string()));
        let result = handle_tylluan_recall(&server, Some(args)).await.unwrap();
        assert!(!result.is_error.unwrap_or(false));
        let text = result.content[0].as_text().unwrap();
        let content = &text.text;

        // Verify absence of double-encoded mojibake artifacts
        assert!(!content.contains("\u{e2}\u{161}"), "Output must not contain mojibake: {content}");
        assert!(!content.contains("B\u{c3}\u{ba}squeda"), "Output must not contain mojibake: {content}");
        assert!(!content.contains("\u{f0}\u{178}"), "Output must not contain mojibake: {content}");

        // Verify presence of clean UTF-8 strings
        assert!(content.contains("Búsqueda"), "Output must contain clean 'Búsqueda': {content}");
        // When embeddings are not loaded in in-memory test_server, footer contains clean warning emoji and text
        assert!(content.contains("⚠️"), "Output must contain clean warning emoji ⚠️: {content}");
        assert!(content.contains("solo texto"), "Output should indicate text-only search when matcher engine is None");
    }

    #[test]
    fn test_gate_stats_format_warning_details() {
        use crate::security::coherence_gate::GateStats;

        // 1. All layers flagged
        let stats_full = GateStats {
            total: 10,
            eliminated: 2,
            penalized: 5,
            penalized_nodes: Vec::new(),
            pattern_eliminated: 2,
            provenance_penalized: 2,
            semantic_penalized: 3,
            classifier_flagged: 0,
        };
        assert!(stats_full.should_warn());
        let msg = stats_full.format_warning_details();
        assert_eq!(
            msg,
            "⚠️ 7 resultados filtrados por control de coherencia (2 eliminados por patrón, 2 penalizados por procedencia, 3 penalizados por deriva semántica)"
        );

        // 2. Only semantic penalized
        let stats_sem = GateStats {
            total: 10,
            eliminated: 0,
            penalized: 6,
            penalized_nodes: Vec::new(),
            pattern_eliminated: 0,
            provenance_penalized: 0,
            semantic_penalized: 6,
            classifier_flagged: 0,
        };
        assert!(stats_sem.should_warn());
        let msg_sem = stats_sem.format_warning_details();
        assert_eq!(
            msg_sem,
            "⚠️ 6 resultados filtrados por control de coherencia (6 penalizados por deriva semántica)"
        );

        // 3. Fallback when parts is empty
        let stats_zero_breakdown = GateStats {
            total: 10,
            eliminated: 3,
            penalized: 3,
            penalized_nodes: Vec::new(),
            pattern_eliminated: 0,
            provenance_penalized: 0,
            semantic_penalized: 0,
            classifier_flagged: 0,
        };
        let msg_zero = stats_zero_breakdown.format_warning_details();
        assert_eq!(
            msg_zero,
            "⚠️ 6 resultados filtrados por control de coherencia"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn d80_recall_output_is_sanitized() {
        // D-80 (2026-10-23) fijaba que la salida de recall no expone el payload
        // oculto. B-29 (2026-11-01) endurece el mecanismo: un canal de etiquetas
        // Unicode es señal de inyeccion por si mismo, asi que la capa 1 del
        // CoherenceGate elimina el nodo en lugar de devolverlo con el payload
        // enmascarado. Lo que el test protege no cambia (el payload nunca sale
        // en la respuesta); cambia como se consigue.
        let server = test_server().await;
        let hidden: String = "hidden-tag-payload"
            .chars()
            .map(|c| char::from_u32(0xe0000 + c as u32).unwrap())
            .collect();
        // Los dos nodos se siembran antes de consultar: recall cachea por
        // consulta y una segunda llamada reutiliza el conjunto anterior.
        server
            .silva
            .upsert_node(
                "d80_recall",
                "concept",
                &format!("visible marcador-envenenado {hidden} cola"),
                "{}",
            )
            .await
            .unwrap();
        server
            .silva
            .upsert_node("d80_clean", "concept", "visible texto limpio", "{}")
            .await
            .unwrap();

        let args = Some(serde_json::Map::from_iter([(
            "query".to_string(),
            serde_json::json!("visible"),
        )]));
        let res = handle_tylluan_recall(&server, args).await.unwrap();
        let text = res
            .content
            .first()
            .and_then(|c| c.as_text().map(|t| t.text.clone()))
            .unwrap_or_default();
        assert!(
            !text.contains('\u{E0069}'),
            "recall output must not expose tag payload: {text}"
        );
        assert!(
            !text.contains("marcador-envenenado"),
            "a node holding an invisible tag channel must not be served at all: {text}"
        );
        // Control: el nodo limpio con la misma palabra si se sirve, para probar
        // que lo eliminado es el nodo envenenado y no la consulta entera.
        assert!(
            text.contains("texto limpio"),
            "a clean node must still be recalled: {text}"
        );
    }
}

#[cfg(test)]
mod u98_echo_tests {
    use super::*;

    fn nodo(node_type: &str, content: &str) -> GraphNode {
        GraphNode {
            id: "n".into(), node_type: node_type.into(), content: content.into(), metadata: "{}".into(),
            weight: 1.0, protected: false, conflicted: false, topic_key: None, created_at: None, updated_at: None,
            last_touched: chrono::Utc::now(), valid_from: None, valid_until: None, shareable: false,
            content_hash: String::new(), provenance: "local".into(),
        }
    }

    #[test]
    fn solo_el_registro_automatico_de_acciones_es_eco() {
        assert!(is_action_echo(&nodo("episode", "tylluan_do episode | agent: x | intent: y")));
        assert!(!is_action_echo(&nodo("episode", "Decidimos usar el puerto 47004")));
        assert!(!is_action_echo(&nodo("lesson", "tylluan_do episode | citado en una leccion")));
        assert!(!is_action_echo(&nodo("episode", "nota sobre tylluan_do episode | en medio")));
    }
}
