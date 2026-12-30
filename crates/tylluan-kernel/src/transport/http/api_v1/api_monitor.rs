use axum::{
    Json,
    extract::State,
    response::IntoResponse,
};
use std::sync::Arc;
use crate::transport::http::HttpState;

/// GET /api/v1/dream/status
/// Returns live graph health + NightConsolidation observability metrics.
pub async fn dream_status_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    use std::collections::HashMap;

    let stats = state.silva.get_detailed_stats().await.unwrap_or_else(|_| serde_json::json!({}));
    let total_nodes = stats.get("node_count").and_then(|v| v.as_i64()).unwrap_or(0) as usize;
    let nodes_by_type = stats.get("by_type").cloned().unwrap_or(serde_json::json!({}));

    let all_edges = state.silva.get_all_edges().await.unwrap_or_default();
    let total_edges = all_edges.len();
    let mut edges_by_type: HashMap<String, usize> = HashMap::new();
    let mut edge_node_ids: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(total_edges * 2);
    let mut contradictions: usize = 0;
    for e in &all_edges {
        let etype = e.get("type").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        if etype == "contradicts" || etype == "contradiction" { contradictions += 1; }
        *edges_by_type.entry(etype).or_insert(0) += 1;
        if let Some(s) = e.get("source").and_then(|v| v.as_str()) { edge_node_ids.insert(s.to_string()); }
        if let Some(t) = e.get("target").and_then(|v| v.as_str()) { edge_node_ids.insert(t.to_string()); }
    }

    let connected = edge_node_ids.len();
    let orphans = total_nodes.saturating_sub(connected);
    // Terminal node types: legitimately isolated by design, never expected to
    // carry edges. Counting them as "orphans" made the canary fail with 36%
    // while real drift was hidden underneath (evidence 2026-08-30, live DB:
    // of 2284 knowledge orphans, 95.8% were code_entity 965 + coloquio_memory
    // 650 + agent_summary 574).
    //   - routing_anchor: structural routing entries (already excluded before)
    //   - code_entity: symbol-catalog entries; they get a 'references' edge
    //     only when some memory node actually references them — unreferenced
    //     catalog entries are terminals, not drift
    //   - coloquio_memory: archival chat-log records of team channels
    //   - agent_summary: durable end-of-session summaries (same rationale as
    //     DURABLE_SUMMARY_EXCLUSION for deletion)
    // auto_link's retrolink_orphans already tries to connect everything else
    // (500/run, sim 0.15); what remains orphaned AFTER this exclusion is the
    // real signal the canary must track.
    const TERMINAL_TYPES: [&str; 4] = ["routing_anchor", "code_entity", "coloquio_memory", "agent_summary"];
    let terminal_total: usize = TERMINAL_TYPES.iter()
        .map(|t| nodes_by_type.get(*t).and_then(|v| v.as_i64()).unwrap_or(0) as usize)
        .sum();
    let orphan_terminal: usize = tokio::task::block_in_place(|| {
        let conn = state.silva.conn.blocking_lock();
        conn.query_row(
            "SELECT COUNT(*) FROM nodes n
             WHERE n.type IN ('routing_anchor','code_entity','coloquio_memory','agent_summary')
               AND NOT EXISTS(SELECT 1 FROM edges e WHERE e.source=n.id OR e.target=n.id)",
            [],
            |r| r.get::<_, i64>(0),
        ).unwrap_or(0) as usize
    });
    let knowledge_nodes = total_nodes.saturating_sub(terminal_total);
    let knowledge_orphans = orphans.saturating_sub(orphan_terminal);
    let orphan_pct = (100 * knowledge_orphans).checked_div(knowledge_nodes).unwrap_or(0);

    let nodes_with_embedding = state.silva.count_nodes_with_embedding().await.unwrap_or(0);
    let nodes_with_topic = state.silva.count_nodes_with_topic_key().await.unwrap_or(0);

    let contradiction_pct = (100 * contradictions).checked_div(total_edges).unwrap_or(0);
    // REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada): la cobertura dividia por
    // TODOS los nodos, archivados incluidos; el mantenimiento purga sus
    // vectores en cada ciclo, asi que el porcentaje salia mas bajo que el del
    // endpoint de re-embed y los dos numeros no cuadran. Ahora es la misma
    // funcion embedding_coverage (excluye archivados): cuadran por
    // construccion, igual que el endpoint D3 de mod.rs.
    let skip_types = state
        .config
        .try_read()
        .map(|c| c.memory.reindex_skip_types.clone())
        .unwrap_or_default();
    let embedding_coverage = state
        .silva
        .embedding_coverage(&skip_types)
        .await
        .map(|c| (100 * c.con_vector).checked_div(c.total).unwrap_or(0))
        .unwrap_or(0);
    let topic_key_coverage = (100 * nodes_with_topic).checked_div(total_nodes).unwrap_or(0);

    let canary_assertions = serde_json::json!({
        "orphan_pct_ok": orphan_pct < 35,
        "contradiction_pct_ok": contradiction_pct < 15,
        "embedding_coverage_ok": embedding_coverage > 50,
        "overall_health": orphan_pct < 35 && contradiction_pct < 15 && embedding_coverage > 50
    });

    let summaries_created_24h = tokio::task::block_in_place(|| {
        let conn = state.silva.conn.blocking_lock();
        conn.query_row(
            "SELECT COUNT(*) FROM cluster_summaries WHERE created_at > strftime('%s','now','-1 day')",
            [],
            |r| r.get::<_, i64>(0),
        ).unwrap_or(0) as usize
    });

    let uptime_secs = state.start_time.elapsed().as_secs();
    let next_run_in_secs = 3600u64.saturating_sub(uptime_secs % 3600);
    let runs_completed = uptime_secs / 3600;

    Json(serde_json::json!({
        "status": "ok",
        "graph": {
            "nodes": total_nodes,
            "edges": total_edges,
            "orphans": orphans,
            "orphan_pct": orphan_pct,
            "orphans_terminal_excluded": orphan_terminal,
            "orphans_knowledge": knowledge_orphans,
            "knowledge_nodes": knowledge_nodes,
            "contradiction_pct": contradiction_pct,
            "embedding_coverage": embedding_coverage,
            "nodes_with_embedding": nodes_with_embedding,
            "topic_key_coverage": topic_key_coverage,
            "nodes_with_topic_key": nodes_with_topic,
            "nodes_by_type": nodes_by_type,
            "edges_by_type": edges_by_type,
        },
        "canary_assertions": canary_assertions,
        "summaries_created_24h": summaries_created_24h,
        "canary_summary_inflation": {
            "summaries_24h": summaries_created_24h,
            "threshold": 100,
            "alert": summaries_created_24h > 100
        },
        "night_consolidation": {
            "schedule_secs": 3600,
            "uptime_secs": uptime_secs,
            "runs_completed": runs_completed,
            "next_run_in_secs": next_run_in_secs,
            "components": [
                "dream_cycle (dedup cosine>0.92, decay 30d idle, flag contradictions)",
                "auto_link (file_ref, tool_ref, same_topic, orphan_links, semantic_similarity)",
                "graph_rag (cluster summaries via deep_analysis)",
                "selective_decay",
                "agent_consolidation"
            ]
        }
    }))
}

/// GET /api/v1/dashboard/summary
/// Returns consolidated system telemetry, interoception, hormones, and silva stats in a single call.
pub async fn dashboard_summary_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {

    let diag = state.doctor.diagnose().await;
    let statuses = crate::transport::http::registro_con_limite(
        state.registry.status_all(),
        crate::transport::http::REGISTRO_TIMEOUT,
        "monitor",
    )
    .await
    .unwrap_or_default();

    let online = statuses.iter().filter(|s| s.running).count();
    let total_tools: usize = statuses.iter().map(|s| s.tools_count).sum();
    let edge_count = state.silva.edge_count().await.unwrap_or(0);
    let node_count = state.silva.node_count().await.unwrap_or(0);

    // MD-4: real error counters from guild_audit_log + measured SLO
    // availability (same semantic as /api/v1/slo/summary) instead of the
    // former hardcoded rate_percent/total_errors/slo_target placeholders.
    let mut errors_block = super::api_audit::golden_errors_block().await;
    if let Some(obj) = errors_block.as_object_mut() {
        obj.insert("critical".into(), serde_json::json!(diag.status == "critical"));
    }
    // TC-03: objetivo SLO desde `[observability]` (era el literal 99.9).
    let slo_target = state.config.read().await.observability.slo_target;
    let always_on_count = statuses.iter().filter(|s| s.always_on).count() as f64;
    let online_always_on = statuses.iter().filter(|s| s.always_on && s.running).count() as f64;
    let slo_availability = if always_on_count > 0.0 {
        (online_always_on / always_on_count * 100.0).round() as i64
    } else {
        100
    };

    let golden_signals = serde_json::json!({
        "traffic": {
            "active_guilds": online,
            "total_guilds": statuses.len(),
            "active_tools": total_tools
        },
        "errors": errors_block,
        "saturation": {
            "memory_percent": diag.system.memory_percent.round(),
            "storage_percent": 0,
            "node_count": node_count,
            "edge_count": edge_count
        },
        "uptime_seconds": state.start_time.elapsed().as_secs(),
        "slo_target": slo_target,
        "slo_availability_percent": slo_availability,
        "status": {
            "guilds_online": online,
            "guilds_total": statuses.len(),
            "nodes": node_count,
            "edges": edge_count
        }
    });

    let graph_density = if node_count > 1 { (edge_count as f64) / ((node_count as f64) * ((node_count - 1) as f64)) } else { 0.0 };
    let (homeostasis, stress_level, active_pheromones, capabilities) = if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        let cap = serde_json::json!({
            "embeddings_loaded": srv.matcher.peek_engine().is_some(),
            // D-160B v2: si es false, la etapa densa de la cascada sale sin embeber.
            "dense_stage_ready": srv.silva.has_dense_engine(),
            "reranker_loaded": srv.reranker.is_loaded(),
            "embedding_model": srv.matcher.peek_engine().map(|e| e.engine_id()).unwrap_or_else(|| "none".to_string()),
            "reranker_model": if srv.reranker.is_loaded() { "jina-reranker-v1-turbo-en" } else { "none" },
        });
        if let Ok(h) = srv.hormones.lock() {
            let stress = h.stress_level().max(0.0);
            let homeo = (1.0 - stress).max(0.0);
            (homeo, stress, h.active_signals().len(), cap)
        } else {
            (1.0, 0.0, 0, cap)
        }
    } else {
        (1.0, 0.0, 0, serde_json::json!({}))
    };

    let sessions = state.sessions.read().await;
    let knowledge_hunger = if sessions.is_empty() { 0.5_f64 } else {
        (1.0 - ((node_count as f64) / 10000.0_f64).min(1.0)).max(0.0)
    };

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let agent_rhythms = {
        let rhythms: serde_json::Map<String, serde_json::Value> = sessions.values()
            .filter(|s| now_unix.saturating_sub(s.last_active_unix) < 3600)
            .map(|s| {
                let agent_key = s.agent_id.as_deref()
                    .unwrap_or(&s.client_name)
                    .to_string();
                (agent_key, serde_json::json!({
                    "tool_calls": s.tool_count,
                    "last_active_secs_ago": now_unix.saturating_sub(s.last_active_unix),
                    "client": s.client_name,
                }))
            })
            .collect();
        serde_json::Value::Object(rhythms)
    };

    let mut recommendations = vec![];
    if stress_level > 0.5 { recommendations.push("High stress detected — check guild errors"); }
    if knowledge_hunger > 0.7 { recommendations.push("Low knowledge density — consider ingesting more data"); }
    if graph_density < 0.001 { recommendations.push("Sparse knowledge graph — connections are low"); }

    let interoception = serde_json::json!({
        "homeostasis": homeostasis,
        "stress_level": stress_level,
        "knowledge_hunger": knowledge_hunger,
        "graph_density": graph_density,
        "active_pheromones": active_pheromones,
        "agent_rhythms": agent_rhythms,
        "recommendations": recommendations,
        "capabilities": capabilities
    });

    let (h_signals, h_stress, h_novelty, h_saturation, h_energy) = if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        if let Ok(h) = srv.hormones.lock() {
            (
                h.active_signals(),
                h.get_intensity("stress"),
                h.get_intensity("novelty"),
                h.get_intensity("saturation"),
                h.energy_level()
            )
        } else {
            (vec![], 0.0, 0.0, 0.0, 1.0)
        }
    } else {
        (vec![], 0.0, 0.0, 0.0, 1.0)
    };
    let hormones = serde_json::json!({
        "signals": h_signals,
        "count": h_signals.len(),
        "stress":     (h_stress * 100.0).round() / 100.0,
        "novelty":    (h_novelty * 100.0).round() / 100.0,
        "saturation": (h_saturation * 100.0).round() / 100.0,
        "energy":     (h_energy * 100.0).round() / 100.0,
        "homeostasis": ((1.0 - h_stress - h_saturation * 0.5).max(0.0) * 100.0).round() / 100.0
    });

    let silva_stats = state.silva.get_detailed_stats().await.unwrap_or_else(|_| {
        serde_json::json!({
            "node_count": node_count,
            "edge_count": edge_count,
            "orphan_pct": 0,
            "orphans": 0,
            "by_type": {}
        })
    });

    let curr_count = {
        let curr_learner = state.doctor.curriculum();
        let curr = curr_learner.lock().unwrap_or_else(|e| e.into_inner());
        curr.get_stats()["total_entries"].as_u64().unwrap_or(0)
    };
    let system_status = serde_json::json!({
        "status": if diag.status == "healthy" { "ok" } else { diag.status.as_str() },
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": state.start_time.elapsed().as_secs(),
        "guilds_online": online,
        "guilds_total": statuses.len(),
        "silva_healthy": diag.storage.silva_db_ok,
        "mailbox_healthy": state.mailbox.health_check().await.is_ok(),
        "curriculum_entries": curr_count,
        "embeddings_loaded": true,
        "score": if diag.status == "healthy" { 100u32 } else if diag.status == "degraded" { 65 } else { 30 },
        "system": {
            "cpu_usage": diag.system.cpu_usage_percent,
            "memory_percent": diag.system.memory_percent,
            "used_memory_mb": diag.system.used_memory_mb,
            "total_memory_mb": diag.system.total_memory_mb,
            "process_count": diag.system.process_count,
        }
    });

    Json(serde_json::json!({
        "golden_signals": golden_signals,
        "interoception": interoception,
        "hormones": hormones,
        "silva_stats": silva_stats,
        "system_status": system_status
    }))
}

pub(crate) fn build_skill_sovereign_tools() -> serde_json::Value {
    serde_json::json!([
        {
            "name": "tylluan_do",
            "description": "Execute any task using natural language. The kernel routes the intent to the right guild automatically.",
            "when_to_use": "Bash commands, git ops, file operations, posting to coloquio, web search, code analysis — anything that maps to a guild.",
            "examples": [
                "tylluan_do('publica en coloquio mision-activa: [STATUS] task complete')",
                "tylluan_do('run cargo test -p tylluan-kernel --lib')",
                "tylluan_do('lee el canal mision-activa ultimos 5 mensajes', guild='coloquio')",
                "tylluan_do('list files in crates/tylluan-kernel/src/')"
            ],
            "tip": "Use the `guild` parameter to force routing when intent is ambiguous."
        },
        {
            "name": "tylluan_remember",
            "description": "Store information in long-term memory (SilvaDB knowledge graph).",
            "when_to_use": "Decisions, findings, facts, conclusions, architectural choices, anything that should survive context resets."
        },
        {
            "name": "tylluan_recall",
            "description": "Search long-term memory using hybrid retrieval: BM25 + BGE-M3 vector + Jina Reranker.",
            "when_to_use": "Any time you need context about the project, past decisions, or what other agents have done."
        },
        {
            "name": "tylluan_think",
            "description": "Deep reasoning over the knowledge graph. Runs PageRank + gap analysis + GraphRAG cluster summaries.",
            "when_to_use": "Strategic analysis, gap detection, cross-domain synthesis, when you need the system to reason about what it knows."
        },
        {
            "name": "tylluan_graph",
            "description": "Inspect and manipulate the SilvaDB knowledge graph directly.",
            "when_to_use": "Graph visualization, node inspection, edge queries, community detection."
        },
        {
            "name": "tylluan_decide",
            "description": "Answer a bounded, typed question (choice, score or boolean) from a closed set, or return an explicit abstention. Never a permission gate.",
            "when_to_use": "Structured routing, risk-tier classification, or bounded semantic decisions over a system state without side effects."
        }
    ])
}

/// GET /api/v1/skill
/// Universal skill document for any agent connecting to TylluanNexus via MCP.
pub async fn skill_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let config = state.config.read().await;
    let port = config.nexus.port;
    let host = config.nexus.host.clone();
    drop(config);

    let guild_count = crate::transport::http::registro_con_limite(
        state.registry.status_all(),
        crate::transport::http::REGISTRO_TIMEOUT,
        "monitor/status",
    )
    .await
    .unwrap_or_default()
    .len();
    let sovereign_tools = build_skill_sovereign_tools();

    let skill = serde_json::json!({
        "schema_version": "1.0",
        "system": {
            "name": "TylluanNexus o3",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Sovereign cognitive memory kernel. Local CPU-only. No cloud. No OpenAI. BGE-M3 embeddings + Jina Reranker. 90% Recall@5 on LongMemEval-S (frontier tier).",
            "endpoint": format!("http://{}:{}", host, port),
            "mcp_transports": {
                "http_streamable": format!("http://{}:{}/messages", host, port)
            },
            "protocol": "MCP 2024-11-05 / 2025-06-18 (auto-negotiated)"
        },
        "sovereign_tools": sovereign_tools,
        "active_guilds": {
            "count": guild_count,
            "always_on": ["bash", "git", "filesystem", "monitor", "docker", "code", "coloquio", "memory", "knowledge", "web", "sequential_thinking"],
            "specialised": ["vision", "deep_analysis", "ingest", "scrapling_web", "code_graph"],
            "note": "Full guild list at GET /api/v1/guilds. Guild health at GET /api/v1/guilds/health."
        },
        "key_endpoints": {
            "health": "GET /health",
            "skill": "GET /api/v1/skill (this document)",
            "tools": "GET /api/v1/tools",
            "guilds": "GET /api/v1/guilds",
            "silva_stats": "GET /api/v1/silva/stats",
            "graph_viz": "GET /api/v1/silva/graph",
            "coloquio_channels": "GET /api/v1/coloquio/channels",
            "system_status": "GET /api/v1/system/status",
            "do": "POST /api/v1/do  {intent, guild?, agent_id?, remember?}",
            "decide": "POST /api/v1/decide  {state, questions, contract?, max_latency_ms?}",
            "memory_search": "POST /api/v1/memory/search  {query, limit?}"
        },
        "collaboration_protocol": {
            "shared_memory": "SilvaDB (silva.db) is shared across all agents. Write with tylluan_remember, read with tylluan_recall.",
            "coloquio": "Multi-agent mailbox at data/mailbox.db. Channel 'mision-activa' is the main coordination channel. Post decisions, progress, and blockers there.",
            "agent_identity": "Set agent_id on every tylluan_remember/tylluan_recall call so your contributions are attributable.",
            "night_consolidation": "NightConsolidation runs hourly: DreamCycle (dedup+decay) + AutoLinker + GraphRAG + Leiden clustering.",
            "sovereignty": "Never call external APIs. All embeddings are BGE-M3 local (ONNX). All reranking is Jina local."
        },
        "benchmarks": {
            "longmemeval_s_50q": {"recall_at_1": "66%", "recall_at_5": "90%", "recall_at_10": "98%"},
            "vs_zep_graphiti": "90.2% R@5 (requires Neo4j) vs TylluanNexus 90.0% (SQLite, CPU-only)",
            "vs_mem0_oss": "32.4% R@5 vs TylluanNexus 90.0% — 58pp advantage with local BGE-M3",
            "note": "Frontier tier without cloud, GPU, or OpenAI dependency."
        }
    });

    Json(skill).into_response()
}

pub async fn canary_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let mut probe_results = Vec::new();
    let mut passed = 0u32;
    let mut total = 0u32;

    // 1. SilvaDB probe: nodes and edges must exist, orphans tolerable
    {
        total += 1;
        let ncount = state.silva.node_count().await.unwrap_or(0);
        let ecount = state.silva.edge_count().await.unwrap_or(0);
        let routing_anchors = state.silva.count_by_type("routing_anchor").await.unwrap_or(0);
        let knowledge_nodes = ncount.saturating_sub(routing_anchors);
        let orphan_pct = if knowledge_nodes > 0 {
            let edges = state.silva.get_all_edges().await.unwrap_or_default();
            let mut connected = std::collections::HashSet::new();
            for e in &edges {
                if let Some(s) = e.get("source").and_then(|v| v.as_str()) { connected.insert(s.to_string()); }
                if let Some(t) = e.get("target").and_then(|v| v.as_str()) { connected.insert(t.to_string()); }
            }
            let orphans = ncount.saturating_sub(connected.len());
            let knowledge_orphans = orphans.saturating_sub(routing_anchors);
            (100 * knowledge_orphans).checked_div(knowledge_nodes).unwrap_or(100)
        } else { 100 };
        let ok = ncount > 0 && orphan_pct < 35;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "silva_db",
            "pass": ok,
            "detail": format!("{} nodes, {} edges, {}% orphans (routing_anchors excluded)", ncount, ecount, orphan_pct)
        }));
    }

    // 2. MCP tools probe: exactly 6 sovereign tools
    {
        total += 1;
        let tool_count = if let Some(ref srv_arc) = state.server {
            let srv = srv_arc.read().await;
            srv.all_tools().await.len()
        } else { 0 };
        let ok = tool_count == 6;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "mcp_tools",
            "pass": ok,
            "detail": format!("{} sovereign tools registered (expected 6)", tool_count)
        }));
    }

    // 3. Guilds probe: at least one guild active
    {
        total += 1;
        let (_, active) = crate::transport::http::stats_con_limite(
            state.registry.guild_stats(),
            crate::transport::http::REGISTRO_TIMEOUT,
        )
        .await
        .unwrap_or((0, 0));
        let ok = active > 0;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "guilds",
            "pass": ok,
            "detail": format!("{} active guilds", active)
        }));
    }

    // 4. Embeddings probe: BGE-M3 loaded
    {
        total += 1;
        let loaded = if let Some(ref srv_arc) = state.server {
            if let Ok(srv) = srv_arc.try_read() {
                srv.matcher.peek_engine().is_some()
            } else { false }
        } else { false };
        if loaded { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "embeddings",
            "pass": loaded,
            "detail": if loaded { "BGE-M3 loaded" } else { "embedding engine unavailable" }
        }));
    }

    // 5. Coloquio probe: at least 1 channel
    {
        total += 1;
        let channels = state.coloquio.list_channels().await.unwrap_or_default();
        let ok = !channels.is_empty();
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "coloquio",
            "pass": ok,
            "detail": format!("{} channels", channels.len())
        }));
    }

    // 6. Job queue probe: no job stuck in claimed state > 5 min
    {
        total += 1;
        let stuck = state.jobs.count_stuck().unwrap_or(0);
        let ok = stuck == 0;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "job_queue",
            "pass": ok,
            "detail": format!("{} stuck jobs", stuck)
        }));
    }

    // 7. Drift Guard probe: measures ratio of auto-generated summary nodes vs factual episodic nodes.
    //    High ratio indicates "drift de consolidación" — risk of hallucination feedback loops.
    {
        total += 1;
        let summary_count = state.silva.count_by_type("summary").await.unwrap_or(0);
        let synthesis_count = state.silva.count_by_type("synthesis").await.unwrap_or(0);
        let agent_summary_count = state.silva.count_active_by_type("agent_summary").await.unwrap_or(0);
        let episode_count = state.silva.count_by_type("episode").await.unwrap_or(0);
        let agent_memory_count = state.silva.count_by_type("agent_memory").await.unwrap_or(0);
        let doc_count = state.silva.count_by_type("document").await.unwrap_or(0);
        let factual_total = episode_count + agent_memory_count + doc_count;
        let synthetic_total = summary_count + synthesis_count + agent_summary_count;
        let drift_ratio = if factual_total > 0 {
            synthetic_total as f64 / factual_total as f64
        } else { 0.0 };
        let ok = drift_ratio < 1.0;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "drift_guard",
            "pass": ok,
            "detail": format!(
                "drift_ratio={:.2} ({} synthetic / {} factual). summary={} synthesis={} agent_summary={} episode={} agent_memory={} document={}",
                drift_ratio, synthetic_total, factual_total,
                summary_count, synthesis_count, agent_summary_count,
                episode_count, agent_memory_count, doc_count
            )
        }));
    }

    // 8. Uptime probe: kernel has been running > 30 seconds (avoids false negatives during startup)
    {
        total += 1;
        let uptime = state.start_time.elapsed().as_secs();
        let ok = uptime > 30;
        if ok { passed += 1; }
        probe_results.push(serde_json::json!({
            "name": "uptime",
            "pass": ok,
            "detail": format!("{}s since start", uptime)
        }));
    }

    let score = if total > 0 { (passed as f64 / total as f64) * 100.0 } else { 0.0 };
    let status = if score >= 85.0 { "healthy" }
                 else if score >= 50.0 { "degraded" }
                 else { "critical" };

    Json(serde_json::json!({
        "status": status,
        "score": score,
        "passed": passed,
        "total": total,
        "probes": probe_results,
        "version": state.version
    }))
}

// ── hormones_handler ────────────────────────────────────────────────────────
pub async fn hormones_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let (signals, stress, novelty, saturation, energy) = if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        if let Ok(h) = srv.hormones.lock() {
            let sigs = h.active_signals();
            let s = h.get_intensity("stress");
            let n = h.get_intensity("novelty");
            let sat = h.get_intensity("saturation");
            let e = h.energy_level();
            (sigs, s, n, sat, e)
        } else {
            (vec![], 0.0, 0.0, 0.0, 1.0)
        }
    } else {
        (vec![], 0.0, 0.0, 0.0, 1.0)
    };

    Json(serde_json::json!({
        "signals": signals,
        "count": signals.len(),
        "stress":     (stress * 100.0).round() / 100.0,
        "novelty":    (novelty * 100.0).round() / 100.0,
        "saturation": (saturation * 100.0).round() / 100.0,
        "energy":     (energy * 100.0).round() / 100.0,
        "homeostasis": ((1.0 - stress - saturation * 0.5).max(0.0) * 100.0).round() / 100.0
    })).into_response()
}

/// Revisión ciclo 2 (enumeración): `agent-profiles` devolvía los
/// perfiles enteros a cualquier reader —`last_intent`, `persona` y
/// `preferences` ajenos— saltándose la redacción de flota. Lo propio,
/// el operador y el interruptor «flota visible» ven el perfil entero;
/// el resto ve el roster (quién hay, rol, competencias) sin el detalle
/// privado. Redactar, no ocultar que el agente existe: en casa ver la
/// flota viva sigue siendo útil.
fn redact_agent_profiles(
    profiles: &[crate::memory::agent_profile::AgentProfile],
    principal: &crate::transport::http::auth::Principal,
    fleet_visible: bool,
) -> Vec<serde_json::Value> {
    use crate::transport::http::auth::principal::{
        can_see_fleet_detail, same_agent_id, visible_last_intent,
    };
    let own = principal
        .bound_canonical()
        .unwrap_or_else(|| principal.canonical_agent_id());
    let fleet = can_see_fleet_detail(principal, fleet_visible);
    profiles
        .iter()
        .map(|profile| {
            let mut value =
                serde_json::to_value(profile).unwrap_or_else(|_| serde_json::json!({}));
            if !fleet
                && !same_agent_id(&profile.agent_id, &own)
                && let Some(obj) = value.as_object_mut()
            {
                obj.insert(
                    "last_intent".to_string(),
                    serde_json::json!(visible_last_intent(
                        principal,
                        fleet_visible,
                        Some(&profile.agent_id),
                        &profile.last_intent,
                    )),
                );
                obj.insert("persona".to_string(), serde_json::json!(""));
                obj.insert("preferences".to_string(), serde_json::json!({}));
            }
            value
        })
        .collect()
}

// ── agent_profiles_handler ──────────────────────────────────────────────────
pub async fn agent_profiles_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    use axum::http::StatusCode;

    let profiles = if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        if let Some(ref ap) = srv.agent_profiles {
            ap.lock().map(|p| p.list_profiles().unwrap_or_default()).unwrap_or_default()
        } else {
            vec![]
        }
    } else {
        vec![]
    };

    // Persist reputation scores to SilvaDB in background (idempotent upsert)
    {
        let profiles = profiles.clone();
        let silva = state.silva.clone();
        tokio::spawn(async move {
            crate::memory::agent_profile::sync_agent_reputation_to_silva(&silva, &profiles).await;
        });
    }

    let principal = crate::transport::http::auth::Principal::capture();
    let fleet_visible = state.config.read().await.security.fleet_visible_to_agents;
    let profiles = redact_agent_profiles(&profiles, &principal, fleet_visible);
    (StatusCode::OK, Json(serde_json::json!({ "profiles": profiles }))).into_response()
}

// ── interoception_handler ───────────────────────────────────────────────────
pub async fn interoception_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    use axum::http::StatusCode;

    let silva = state.silva.clone();
    let node_count = silva.node_count().await.unwrap_or(0) as f64;
    let edge_count = silva.edge_count().await.unwrap_or(0) as f64;
    let graph_density = if node_count > 1.0 { edge_count / (node_count * (node_count - 1.0)) } else { 0.0 };

    let (homeostasis, stress_level, active_pheromones, _agent_rhythms, capabilities) = if let Some(ref srv_arc) = state.server {
        let srv = srv_arc.read().await;
        let cap = serde_json::json!({
            "embeddings_loaded": srv.matcher.peek_engine().is_some(),
            // D-160B v2: si es false, la etapa densa de la cascada sale sin embeber.
            "dense_stage_ready": srv.silva.has_dense_engine(),
            "reranker_loaded": srv.reranker.is_loaded(),
            "embedding_model": srv.matcher.peek_engine().map(|e| e.engine_id()).unwrap_or_else(|| "none".to_string()),
            "reranker_model": if srv.reranker.is_loaded() { "jina-reranker-v1-turbo-en" } else { "none" },
        });
        if let Ok(h) = srv.hormones.lock() {
            let signals = h.active_signals();
            let stress = h.stress_level().max(0.0);
            let homeo = (1.0 - stress).max(0.0);
            (homeo, stress, signals.len(), serde_json::json!({}), cap)
        } else {
            (1.0, 0.0, 0, serde_json::json!({}), cap)
        }
    } else {
        (1.0, 0.0, 0, serde_json::json!({}), serde_json::json!({}))
    };

    let sessions = state.sessions.read().await;
    let knowledge_hunger = if sessions.is_empty() { 0.5_f64 } else {
        (1.0 - (node_count / 10000.0_f64).min(1.0)).max(0.0)
    };

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let agent_rhythms = {
        let rhythms: serde_json::Map<String, serde_json::Value> = sessions.values()
            .filter(|s| now_unix.saturating_sub(s.last_active_unix) < 3600)
            .map(|s| {
                let agent_key = s.agent_id.as_deref()
                    .unwrap_or(&s.client_name)
                    .to_string();
                (agent_key, serde_json::json!({
                    "tool_calls": s.tool_count,
                    "last_active_secs_ago": now_unix.saturating_sub(s.last_active_unix),
                    "client": s.client_name,
                }))
            })
            .collect();
        serde_json::Value::Object(rhythms)
    };

    let mut recommendations = vec![];
    if stress_level > 0.5 { recommendations.push("High stress detected \u{2014} check guild errors"); }
    if knowledge_hunger > 0.7 { recommendations.push("Low knowledge density \u{2014} consider ingesting more data"); }
    if graph_density < 0.001 { recommendations.push("Sparse knowledge graph \u{2014} connections are low"); }

    (StatusCode::OK, Json(serde_json::json!({
        "homeostasis": homeostasis,
        "stress_level": stress_level,
        "knowledge_hunger": knowledge_hunger,
        "graph_density": graph_density,
        "active_pheromones": active_pheromones,
        "agent_rhythms": agent_rhythms,
        "recommendations": recommendations,
        "capabilities": capabilities,
        "tunnel": {
            "enabled": state.tunnel_wsl_url.is_some(),
            "wsl_bridge_active": state.tunnel_wsl_url.is_some(),
            "wsl_url": state.tunnel_wsl_url
        }
    }))).into_response()
}

// ── metrics_history_handler ─────────────────────────────────────────────────
pub async fn metrics_history_handler(
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    use axum::http::StatusCode;

    let ring = state.metrics_ring.read().await;
    let snapshots: Vec<_> = ring.snapshots().into_iter().cloned().collect();
    (
        StatusCode::OK,
        crate::transport::http::Utf8Json(serde_json::json!({
            "snapshots": snapshots,
            "interval_secs": 5,
            "capacity": 60,
        })),
    )
        .into_response()
}

/// POST /api/v1/silva/graphrag-trigger
/// Manually run one GraphRAG pass and return detailed results.
pub async fn graphrag_trigger_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    use axum::http::StatusCode;

    let t0 = std::time::Instant::now();
    let rag = crate::memory::graph_rag::GraphRagManager::new(state.silva.clone());

    let targets = match rag.identify_summarization_targets(3).await {
        Ok(t) => t,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("identify_summarization_targets failed: {}", e)
        }))).into_response(),
    };

    let target_count = targets.len();
    let mut saved = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for target in &targets {
        let member_ids: Vec<String> = target.nodes.iter().map(|n| n.id.clone()).collect();
        let summary: String = target.nodes.iter()
            .map(|n| n.content.chars().take(150).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n---\n");

        if summary.len() > 20 {
            match rag.save_summary(&target.cluster_id, &summary, member_ids).await {
                Ok(_) => saved += 1,
                Err(e) => errors.push(format!("cluster {}: {}", crate::security::limits::truncate_bytes(&target.cluster_id, 8), e)),
            }
        }
    }

    let elapsed = t0.elapsed().as_millis();
    (StatusCode::OK, Json(serde_json::json!({
        "targets_found": target_count,
        "summaries_saved": saved,
        "errors": errors,
        "elapsed_ms": elapsed
    }))).into_response()
}

/// GET /api/v1/autoresearch/summary
/// Returns the current state of the AutoResearch background loops, including active mutations, metrics, and calibration lineage.
pub async fn autoresearch_summary_handler(State(_state): State<Arc<HttpState>>) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    use crate::memory::idle_lab::{CANDIDATE_POOL_MULT, RERANK_WINDOW, SEMANTIC_WEIGHT, DEDUP_COSINE};

    let active = crate::memory::autoresearch::AUTORESEARCH_ACTIVE.load(Ordering::Relaxed);

    let pool_mult = CANDIDATE_POOL_MULT.load(Ordering::Relaxed);
    let rerank_win = RERANK_WINDOW.load(Ordering::Relaxed);
    let sem_weight = SEMANTIC_WEIGHT.load(Ordering::Relaxed);
    let dedup_cos = DEDUP_COSINE.load(Ordering::Relaxed);

    // Parse TSV history to build lineage and current metrics
    // D4980: sigue al DATA_DIR efectivo, no al cwd.
    let tsv = std::fs::read_to_string(crate::config::data_file("idle_lab_results.tsv")).unwrap_or_default();
    let mut lineage: Vec<serde_json::Value> = Vec::new();
    let mut best_r1 = 0.65f64;
    let mut best_r5 = 0.90f64;
    for (step, line) in tsv.lines().filter(|l| !l.starts_with("timestamp")).enumerate() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 8 {
            let r1: f64 = cols[5].parse().unwrap_or(0.0);
            let r5: f64 = cols[6].parse().unwrap_or(0.0);
            let kept = cols[7] == "KEPT";
            if kept { best_r1 = r1; best_r5 = r5; }
            lineage.push(serde_json::json!({
                "step": step + 1,
                "target": format!("pool_mult={} rerank_win={}", cols[1], cols[2]),
                "val": cols[1].parse::<f64>().unwrap_or(0.0),
                "recall_1": r1,
                "status": if kept { "Committed" } else { "Reverted" }
            }));
        }
    }
    lineage.reverse(); // most recent first
    lineage.truncate(8);

    let summary = serde_json::json!({
        "status": if active { "Running" } else { "Idle" },
        "current_mutation": serde_json::Value::Null,
        "progress": {
            "current_step": lineage.len(),
            "total_steps": 100,
            "last_improvement_at": 0
        },
        "metrics": {
            "baseline": { "recall_1": 0.65, "recall_5": 0.90, "latency_ms": 202.0 },
            "current": { "recall_1": best_r1, "recall_5": best_r5, "latency_ms": 202.0 }
        },
        "lineage": lineage,
        "active": active,
        "current_params": {
            "candidate_pool_mult": pool_mult,
            "rerank_window": rerank_win,
            "semantic_weight": sem_weight,
            "dedup_cosine": dedup_cos,
        },
        "note": "IdleLab runs during NightConsolidation (hourly). Activate via POST /api/v1/autoresearch/start"
    });
    Json(summary)
}

/// POST /api/v1/autoresearch/start
/// Enables the AutoResearch daemon.
pub async fn autoresearch_start_handler(State(_state): State<Arc<HttpState>>) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    crate::memory::autoresearch::AUTORESEARCH_ACTIVE.store(true, Ordering::Relaxed);
    Json(serde_json::json!({ "status": "Started", "active": true }))
}

/// POST /api/v1/autoresearch/stop
/// Disables the AutoResearch daemon.
pub async fn autoresearch_stop_handler(State(_state): State<Arc<HttpState>>) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    crate::memory::autoresearch::AUTORESEARCH_ACTIVE.store(false, Ordering::Relaxed);
    Json(serde_json::json!({ "status": "Stopped", "active": false }))
}

/// POST /api/v1/autoresearch/evaluate
/// Runs a single organic optimization experiment on demand and returns the status.
pub async fn autoresearch_evaluate_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let data_dir = std::path::PathBuf::from("data");
    let idle_lab = crate::memory::idle_lab::IdleLab::new(state.silva.clone(), &data_dir);
    let engine = state.matcher.engine();
    let reranker_arc = if let Some(ref s) = state.server {
        let s_read = s.read().await;
        s_read.reranker.get()
    } else {
        None
    };

    // Run exactly 1 experiment. It will mutate the atomic parameters and log to the TSV file.
    idle_lab.run_experiments(engine.as_deref(), reranker_arc.as_deref(), 1).await;

    Json(serde_json::json!({
        "status": "Success",
        "experiment_run": true
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::http::a2a::build_skills_list;
    use crate::transport::server::TylluanServer;
    use std::collections::BTreeSet;

    #[test]
    fn test_skill_handler_and_agent_card_match_kernel_tools() {
        let expected: BTreeSet<&str> = [
            "tylluan_do",
            "tylluan_remember",
            "tylluan_recall",
            "tylluan_think",
            "tylluan_graph",
            "tylluan_decide",
        ]
        .into_iter()
        .collect();

        let kernel_set: BTreeSet<String> = TylluanServer::kernel_tools()
            .into_iter()
            .filter(|t| expected.contains(t.name.as_str()))
            .map(|t| t.name)
            .collect();
        assert_eq!(
            kernel_set.len(),
            6,
            "TylluanServer::kernel_tools() must contain all 6 sovereign tools"
        );

        let skill_tools = build_skill_sovereign_tools();
        let skill_set: BTreeSet<String> = skill_tools
            .as_array()
            .expect("sovereign_tools must be a JSON array")
            .iter()
            .map(|t| t["name"].as_str().expect("each entry must have a name").to_string())
            .collect();
        assert_eq!(
            skill_set, kernel_set,
            "skill_handler sovereign_tools must match TylluanServer::kernel_tools()"
        );

        let card_set: BTreeSet<String> = build_skills_list()
            .into_iter()
            .filter(|s| s.id != "guild_dispatch")
            .map(|s| s.id)
            .collect();
        assert_eq!(
            card_set, kernel_set,
            "A2A Agent Card sovereign skills must match TylluanServer::kernel_tools()"
        );
    }

    #[test]
    fn flota_agent_profiles_redacta_detalle_ajeno_y_respeta_propio_e_interruptor() {
        use crate::memory::agent_profile::AgentProfile;
        use crate::transport::http::auth::Principal;
        let perfil = |id: &str| AgentProfile {
            agent_id: id.to_string(),
            first_seen: "2026-01-01".to_string(),
            total_calls: 3,
            competencies: serde_json::json!({"code": 0.9}),
            last_intent: Some(format!("encargo privado de {id}")),
            role: "generalist".to_string(),
            reputation_score: 0.5,
            domain_scores: Default::default(),
            persona: format!("persona privada de {id}"),
            preferences: serde_json::json!({"idioma": "es", "secreto": id}),
        };
        let profiles = vec![perfil("victima"), perfil("lector")];
        let reader = Principal {
            role: Some("reader".to_string()),
            auth_kind: None,
            bound_agent_id: Some("lector".to_string()),
            principal_key: Some("token:r".to_string()),
            context: None,
        };
        // Ataque: reader enumerando perfiles con el interruptor apagado.
        let vistos = redact_agent_profiles(&profiles, &reader, false);
        assert!(vistos[0]["last_intent"].is_null(), "intent ajeno redactado");
        assert_eq!(vistos[0]["persona"], "");
        assert_eq!(vistos[0]["preferences"], serde_json::json!({}));
        // El roster sigue visible (quién hay y qué sabe hacer).
        assert_eq!(vistos[0]["agent_id"], "victima");
        assert_eq!(vistos[0]["competencies"]["code"], 0.9);
        // Lo propio entero, sin fricción.
        assert_eq!(vistos[1]["last_intent"], "encargo privado de lector");
        assert_eq!(vistos[1]["persona"], "persona privada de lector");
        // Interruptor del operador encendido: flota visible en casa.
        let flota = redact_agent_profiles(&profiles, &reader, true);
        assert_eq!(flota[0]["last_intent"], "encargo privado de victima");
        assert_eq!(flota[0]["persona"], "persona privada de victima");
        // Operador siempre entero aunque el interruptor esté apagado.
        let op = redact_agent_profiles(&profiles, &Principal::internal(), false);
        assert_eq!(op[0]["preferences"]["secreto"], "victima");
    }
}
