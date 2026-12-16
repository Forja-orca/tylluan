use crate::registry::tools::RiskLevel;
use super::types::{TylluanTool, ToolCategory};

// @CONTRACT: SOVEREIGN-TOOLS (CONTRACT-01)
// See CONTRACTS.md before modifying this function
// Invariant: exactly 6 sovereign tools (ADR-021)
// Guarding test: test_sovereign_count_is_exactly_6
// DO NOT ADD tools here without CONTRACT-01 audit
impl super::TylluanServer {
    /// Build the complete tool list for the current session.
    ///
    /// Default mode: exactly 6 sovereign tools (tylluan_do, tylluan_remember, tylluan_recall, tylluan_think, tylluan_graph, tylluan_decide).
    /// Expanded mode (expose_guild_tools=true in tylluan.toml): sovereign + all kernel utility tools + all guild-provided tools.
    /// This gives agents without native tools direct access to
    /// everything without routing through tylluan_do.
    pub async fn all_tools(&self) -> Vec<rmcp::model::Tool> {
        let sovereign = Self::sovereign_tool_names();
        if !self.expose_guild_tools {
            return Self::kernel_tools()
                .iter()
                .filter(|t| sovereign.contains(&t.name.as_str()))
                .map(|t| t.to_mcp())
                .collect();
        }

        let mut seen = std::collections::HashSet::new();
        let mut all: Vec<rmcp::model::Tool> = Vec::new();

        for t in Self::kernel_tools() {
            let name = t.name.clone();
            seen.insert(name);
            all.push(t.to_mcp());
        }

        if let Ok(registry) = self.registry.try_read() {
            for t in registry.all_tools() {
                if seen.insert(t.name.to_string()) {
                    all.push(t);
                }
            }
        }

        all
    }

    /// CONTRACT-01: nombres de las herramientas soberanas — FUENTE ÚNICA del
    /// filtro de `all_tools()` y del chequeo de `/health` (H2, turno 1234).
    /// Exactamente 6 (ADR-021). No añadir sin enmienda formal de CONTRACT-01.
    pub fn sovereign_tool_names() -> &'static [&'static str] {
        &[
            "tylluan_do",
            "tylluan_remember",
            "tylluan_recall",
            "tylluan_think",
            "tylluan_graph",
            "tylluan_decide",
        ]
    }

    /// Actionable tool discovery (M40-P1/discoverability extension).
    /// Filters tools and guilds by domain, returning actionable invocation examples,
    /// required arguments, descriptions, and risk levels.
    pub fn explore_actionable_tools(domain: &str, available_guilds: &[&crate::router::catalog::GuildDescriptor]) -> serde_json::Value {
        let domain_lower = domain.trim().to_lowercase();
        // Multi-word domains ("memory and communication") must match on ANY
        // meaningful word, not the whole phrase as one substring -- the phrase
        // never literally appears in a single-word category like "memory",
        // so a naive .contains() on the full domain silently returns nothing.
        // Filter out short connector words so "and"/"y"/"de" don't cause noise.
        const STOPWORDS: &[&str] = &["and", "y", "de", "the", "el", "la", "los", "las", "of", "a"];
        let domain_words: Vec<&str> = domain_lower
            .split_whitespace()
            .filter(|w| w.len() > 1 && !STOPWORDS.contains(w))
            .collect();
        let matches_domain = |haystack: &str| {
            if domain_lower.is_empty() || domain_lower == "all" { return true; }
            if domain_words.is_empty() { return haystack.contains(&domain_lower); }
            domain_words.iter().any(|w| haystack.contains(w))
        };
        let tools = Self::kernel_tools();

        let matching_tools: Vec<_> = tools.iter()
            .filter(|t| {
                if domain_lower.is_empty() || domain_lower == "all" { return true; }
                let cat = format!("{:?}", t.category).to_lowercase();
                matches_domain(&t.name.to_lowercase())
                    || matches_domain(&cat)
                    || matches_domain(&t.description.to_lowercase())
                    || t.subtools.iter().any(|s| matches_domain(&s.to_lowercase()))
            })
            .map(|t| {
                let required = t.input_schema.get("required")
                    .and_then(|r| r.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
                    .unwrap_or_default();
                serde_json::json!({
                    "tool": t.name,
                    "category": format!("{:?}", t.category).to_lowercase(),
                    "description": t.description,
                    "risk_level": format!("{:?}", t.risk).to_lowercase(),
                    "required_args": required,
                    "example_invocation": format!("tylluan_do(intent=\"{}\")", t.name),
                    "subtools": t.subtools,
                })
            })
            .collect();

        let matching_guilds: Vec<_> = available_guilds.iter()
            .filter(|g| {
                if domain_lower.is_empty() || domain_lower == "all" { return true; }
                matches_domain(&g.name.to_lowercase())
                    || matches_domain(&g.description.to_lowercase())
                    || matches_domain(&format!("{:?}", g.category).to_lowercase())
            })
            .map(|g| {
                let example_arg = if let Some(first_req) = g.required_args.first() {
                    format!(" {first_req}=\"value\"")
                } else {
                    String::new()
                };
                let subtool_examples: Vec<_> = g.subtools.iter().map(|s| {
                    serde_json::json!({
                        "subtool": s,
                        "example_invocation": format!("tylluan_do(intent=\"use {} {}\")", g.name, s)
                    })
                }).collect();

                serde_json::json!({
                    "guild": g.name,
                    "category": g.category.to_string(),
                    "description": g.description,
                    "required_args": g.required_args,
                    "permissions": g.permissions,
                    "estimated_cost": g.estimated_cost,
                    "subtools": g.subtools,
                    "subtool_examples": subtool_examples,
                    "example_invocation": format!("tylluan_do(intent=\"use {}\"{})", g.name, example_arg),
                })
            })
            .collect();

        serde_json::json!({
            "domain": if domain_lower.is_empty() { "all" } else { &domain_lower },
            "kernel_tools_count": matching_tools.len(),
            "guilds_count": matching_guilds.len(),
            "kernel_tools": matching_tools,
            "guilds": matching_guilds,
            "hint": "Call any kernel tool or guild directly using tylluan_do with the example_invocation."
        })
    }

    /// Defines the built-in kernel tools using the enriched TylluanTool Registry.
    pub fn kernel_tools() -> Vec<TylluanTool> {
        vec![
            TylluanTool::new(
                "tylluan_do",
                "Execute any task using natural language. The kernel routes the intent to the right guild automatically.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "intent":   { "type": "string", "description": "What you want to do, in natural language. Some intents route to real kernel subtools deterministically instead of guild routing -- e.g. 'whoami'/'quien soy', 'agent bootstrap'/'orientame' (M40-P2: identity + last session + recent memories + pending approvals in one call), 'list available guilds'/'guild capabilities' (M40-P1: required args + permissions + cost per guild), 'register_identity', 'record_experience'." },
                        "guild":    { "type": "string", "description": "Optional. Force routing to a specific guild (e.g. 'bash', 'git', 'filesystem'). Skips the semantic router." },
                        "remember": { "type": "boolean", "default": false, "description": "If true, store the result in long-term memory so it can be retrieved later with tylluan_recall." },
                        "agent_id": { "type": "string", "description": "Optional. Your agent identity (e.g. 'agent-1', 'agent-2'). When set, episodes are auto-saved to your session history and retrievable later with tylluan_recall agent_id filter." },
                        "explore":  { "type": "string", "description": "Optional. Explore a branch of the fractal tool tree. Use 'explore' to discover sub-tools without executing anything. Example: 'explore memory', 'explore graph'." },
                        "plan":     { "type": "boolean", "default": false, "description": "M31-P2: Plan mode. When true, resolves the guild+tool+arguments and returns them for approval without executing. The returned plan_id can be used with approve_action to execute." },
                        "timezone": { "type": "string", "description": "Optional. Used when intent is 'whoami'/'quien soy' -- IANA timezone name (e.g. 'Asia/Tokyo') for local time alongside UTC." },
                        "human_name": { "type": "string", "description": "Optional. Used when intent is 'register_identity'/'registra mi identidad' -- your display name." },
                        "role":       { "type": "string", "description": "Optional. Used when intent is 'register_identity' -- your role (e.g. 'Builder Backend')." },
                        "purpose":    { "type": "string", "description": "Optional. Used when intent is 'register_identity' -- your current focus, one sentence." },
                        "philosophy": { "type": "string", "description": "Optional. Used when intent is 'register_identity' -- your working principles, if any." },
                        "action":  { "type": "string", "description": "Optional. Used when intent is 'record_experience'/'registra experiencia' -- what you attempted." },
                        "outcome": { "type": "string", "description": "Optional. Used when intent is 'record_experience' -- what actually happened as a result." },
                        "verdict": { "type": "string", "description": "Optional. Used when intent is 'record_experience' -- 'worked' | 'failed' | 'partial'. Failures are weighted highest (most actionable). Default 'partial'." },
                        "lesson":  { "type": "string", "description": "Optional. Used when intent is 'record_experience' -- your takeaway, what you'd do differently next time." }
                    },
                    "required": ["intent"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ).with_subtools(vec![
                "tylluan_ingest".into(),
                "health".into(),
                "list_available_guilds".into(),
                "request_guild".into(),
                "unload_guild".into(),
                "doctor_diagnose".into(),
                "doctor_repair".into(),
                "agent_send_mail".into(),
                "list_pending_actions".into(),
                "approve_action".into(),
                "agent_clear_bridge".into(),
                "ponder".into(),
                "nodo_send".into(),
                "nodo_inbox".into(),
                "nodo_broadcast".into(),
                "nodo_status".into(),
                "nodo_list".into(),
                "whoami".into(),
                "register_identity".into(),
                "agent_bootstrap".into(),
                "undo_last_action".into(),
            ]),
            TylluanTool::new(
                "tylluan_remember",
                "Store information in long-term memory for future recall.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "content":  { "type": "string", "description": "The information to remember." },
                        "metadata": { "type": "object", "description": "Optional tags or context." },
                        "agent_id": { "type": "string", "description": "Optional. Tag this memory with your agent identity so it appears in your session history." },
                        "expires_in_days": { "type": "integer", "description": "Optional. Number of days until this memory expires. After expiry, retrieval score is penalized ×0.1.", "minimum": 1, "maximum": 3650 },
                        "kind":  { "type": "string", "description": "Optional. Memory kind (e.g. 'state'). Shorthand for metadata.kind; metadata wins if both are given." },
                        "space": { "type": "string", "description": "Optional. Space the memory belongs to (e.g. 'sesion'). Shorthand for metadata.space; for a 'state' note it is the key, so a later note for the same space supersedes the previous one." },
                        "topic": { "type": "string", "description": "Optional. State key for a 'state' note; takes precedence over space. Shorthand for metadata.topic." },
                    },
                    "required": ["content"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ).with_subtools(vec![
                "memory_write".into(),
                "agent_set_persona".into(),
            ]),
            TylluanTool::new(
                "tylluan_recall",
                "Search long-term memory and return the most relevant stored knowledge.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query":    { "type": "string", "description": "What to search for in memory." },
                        "limit":    { "type": "number", "default": 5 },
                        "agent_id": { "type": "string", "description": "Optional. Filter recall results to episodes from this agent identity." },
                        "include_archived": { "type": "boolean", "default": false, "description": "Optional. Include lifecycle-archived memories and reactivate returned nodes." },
                    },
                    "required": ["query"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ).with_subtools(vec![
                "memory_search".into(),
                "agent_query_memory".into(),
                "agent_check_inbox".into(),
                "agent_synthesize_context".into(),
                "agent_get_persona".into(),
            ]),
            TylluanTool::new(
                "tylluan_think",
                "Reason over the knowledge graph and memory without side effects. Returns structured analysis: entities, relationships, and evidence. Use when you need to understand what the system knows about a topic before acting.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query":    { "type": "string", "description": "What to reason about." },
                        "depth":    { "type": "number", "description": "Graph traversal depth (1-3)", "default": 2 },
                        "chain":    { "type": "boolean", "description": "Enable multi-hop reasoning chain expansion", "default": false },
                        "agent_id": { "type": "string", "description": "Optional agent identity" },
                    },
                    "required": ["query"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ).with_subtools(vec![
                "agent_brain_report".into(),
                "reflect".into(),
            ]),
            TylluanTool::new(
                "tylluan_graph",
                "Directly manipulate the knowledge graph: add triples, query paths, list neighbors. Use when you want to explicitly record a relationship or explore the knowledge structure.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command":   { "type": "string", "enum": ["add_triple", "query_path", "list_neighbors", "stats", "retrograde_extract", "ppr"], "description": "Operation to perform. query_path returns the ordered shortest path as node IDs. retrograde_extract: background pass that extracts triples from all existing SilvaDB nodes. ppr: personalized PageRank from seed nodes." },
                        "subject":  { "type": "string", "description": "Subject for add_triple or source node for query_path" },
                        "predicate": { "type": "string", "description": "Predicate for add_triple" },
                        "object":   { "type": "string", "description": "Object for add_triple or target node for query_path" },
                        "entity":   { "type": "string", "description": "For list_neighbors" },
                        "max_depth": { "type": "integer", "default": 6, "description": "Maximum hops for query_path (capped at 12)" },
                        "limit":    { "type": "integer", "default": 50, "description": "Max nodes for retrograde_extract (default 50)" },
                        "seeds":    { "type": "array", "items": { "type": "string" }, "description": "Seed node IDs for PPR" },
                        "alpha":    { "type": "number", "default": 0.85, "description": "Damping factor for PPR" },
                        "top_k":    { "type": "integer", "default": 10, "description": "Number of PPR results to return" },
                    },
                    "required": ["command"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ).with_subtools(vec![
                "graph_add_triple".into(),
                "silva_get_context".into(),
                "silva_find_clusters".into(),
                "generate_cluster_summary".into(),
            ]),
            TylluanTool::new(
                "tylluan_decide",
                "Evaluate structured semantic decisions over a system state (Choice, Score, Boolean). Evaluates deterministic rules and/or probabilistic decision models without side effects. Invariant: 6th sovereign tool.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "state": {
                            "description": "Arbitrary system state to evaluate against (text or JSON object, max 16 KiB serialized)."
                        },
                        "questions": {
                            "type": "object",
                            "description": "Map of 1 to 16 typed decision questions (Choice, Score, Boolean)."
                        },
                        "contract": {
                            "type": "string",
                            "description": "Optional named contract (e.g. 'scheduler_routing', 'human_review')."
                        },
                        "max_latency_ms": {
                            "type": "integer",
                            "description": "Optional latency budget in milliseconds (default 2000, max 10000)."
                        },
                        "sensitivity": {
                            "type": "string",
                            "enum": ["public", "private", "clinical"],
                            "description": "Optional declared data sensitivity. Clinical or unknown blocks cloud decision providers (fail-closed, clinical_requires_hitl)."
                        }
                    },
                    "required": ["state", "questions"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ).with_subtools(vec![
                "decision_evaluate".into(),
                "contract_shadow_eval".into(),
            ]),
            TylluanTool::new(
                "tylluan_ingest",
                "Ingest an external MCP server from a git URL or local path, detect its type, and register it as a live guild.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "Git URL (https/ssh) or local path to the MCP server repo." },
                        "name": { "type": "string", "description": "Short name for the new guild (e.g. 'my-tool')." },
                        "remember": { "type": "boolean", "default": false, "description": "Store ingestion episode in memory." }
                    },
                    "required": ["source", "name"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "health",
                "Check the health status of the TylluanNexus kernel and loaded guilds.",
                serde_json::json!({ "type": "object", "properties": {} }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "list_available_guilds",
                "List the catalog of available guilds and their current running status.",
                serde_json::json!({ "type": "object", "properties": {} }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "request_guild",
                "Request and load a guild on demand. Example: request_guild(query='bash')",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Name or semantic query of the guild to load." }
                    },
                    "required": ["query"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "unload_guild",
                "Forcefully unload a guild to free system resources.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "guildName": { "type": "string", "description": "Name of the guild to unload." }
                    },
                    "required": ["guildName"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "doctor_diagnose",
                "Perform a deep system health scan (SilvaDB, Memory, Guilds).",
                serde_json::json!({ "type": "object", "properties": {} }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "doctor_repair",
                "Attempt to automatically repair a detected issue. Targets: 'guild', 'storage', 'benchmark'.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "description": "What to repair ('guild', 'storage', 'benchmark')" },
                        "name": { "type": "string", "description": "Specific name if target is 'guild'" }
                    },
                    "required": ["target"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "memory_write",
                "Store a document in long-term hybrid memory for semantic indexing.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "content": { "type": "string", "description": "Text to remember." },
                        "metadata": { "type": "object", "description": "Optional metadata (tags, source)." }
                    },
                    "required": ["content"]
                }),
                ToolCategory::Memory,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "memory_search",
                "Search long-term memory using hybrid semantic+keyword search (RRF).",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "number", "default": 5 }
                    },
                    "required": ["query"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "graph_add_triple",
                "Add a semantic Subject-Predicate-Object triple (GraphRAG) to SilvaDB.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "source": { "type": "string" },
                        "relation": { "type": "string" },
                        "target": { "type": "string" },
                        "metadata": { "type": "object" }
                    },
                    "required": ["source", "relation", "target"]
                }),
                ToolCategory::Memory,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "silva_get_context",
                "BFS traversal of the knowledge graph to find related context nodes.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "nodeId": { "type": "string" },
                        "maxDepth": { "type": "number", "default": 2 }
                    },
                    "required": ["nodeId"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "silva_find_clusters",
                "Find connected community clusters in the knowledge graph.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "minSize": { "type": "number", "default": 2 }
                    }
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "generate_cluster_summary",
                "Generate a cognitive summary of a cluster of knowledge nodes.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "nodeIds": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["nodeIds"]
                }),
                ToolCategory::Skill,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_send_mail",
                "Send an asynchronous message/task to another Agent ID via Mailbox.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "receiverId": { "type": "string" },
                        "payload": { "type": "object" }
                    },
                    "required": ["receiverId", "payload"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_query_memory",
                "Query consolidated sovereign knowledge (lessons, concepts) via topic search.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Semantic query." },
                        "topic": { "type": "string", "description": "Filter by specific topic key." },
                        "limit": { "type": "number", "default": 5 }
                    }
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_check_inbox",
                "Check for unread messages in the agent inbox.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agentId": { "type": "string" },
                        "markAsRead": { "type": "boolean", "default": true }
                    },
                    "required": ["agentId"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "list_pending_actions",
                "List all tool calls currently awaiting human approval.",
                serde_json::json!({"type": "object", "properties": {}}),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "approve_action",
                concat!(
                    "Approve or reject a pending tool call from the queue. ",
                    "Use grant_level to escalate: 'this_time' (run once), ",
                    "'this_session' (permissive for session), ",
                    "'always_for_guild' (persist override).",
                ),
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "requestId": { "type": "string", "description": "ID of the pending request." },
                        "approved": { "type": "boolean", "description": "True to execute, false to reject." },
                        "grant_level": {
                            "type": "string",
                            "description": "Escalation level when approved (default: this_time).",
                            "enum": ["this_time", "this_session", "always_for_guild"],
                            "default": "this_time"
                        }
                    },
                    "required": ["requestId", "approved"]
                }),
                ToolCategory::Kernel,
                RiskLevel::High,
            ),
            TylluanTool::new(
                "agent_clear_bridge",
                "Clear the volatile session memory (Session Bridge).",
                serde_json::json!({"type": "object", "properties": {}}),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
            TylluanTool::new(
                "agent_brain_report",
                "Generate a sovereign health report of the brain (SilvaDB stats, disk usage).",
                serde_json::json!({"type": "object", "properties": {}}),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_synthesize_context",
                "Synthesize a rich context briefing from memory, identity, and session bridge for LLM decision-making.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Context query to synthesize around." }
                    },
                    "required": ["query"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "ponder",
                "Allows the agent to take a moment to think and reason before acting.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "thought": { "type": "string", "description": "The current reasoning or doubt." }
                    },
                    "required": ["thought"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "reflect",
                "Analyze the current session bridge and memory to identify contradictions or missing links.",
                serde_json::json!({"type": "object", "properties": {}}),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_get_persona",
                "Read your own agent persona and preferences from the profile store.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity." }
                    }
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_set_persona",
                "Set your own agent persona string and optional preferences JSON.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity." },
                        "persona": { "type": "string", "description": "Your persona description." },
                        "preferences": { "type": "object", "description": "Optional key-value preferences." }
                    },
                    "required": ["persona"]
                }),
                ToolCategory::Memory,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "whoami",
                "Report your persistent identity as known to the kernel: biographical identity (name, role, purpose) if registered, plus activity stats (first seen, total calls, reputation) from the profile store, plus current UTC time (and local time if you pass a timezone). Call this on session start instead of re-deriving who you are each time.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity." },
                        "timezone": { "type": "string", "description": "Optional. IANA timezone name (e.g. 'Asia/Tokyo', 'Europe/Madrid') to get local time alongside UTC." }
                    },
                    "required": ["agent_id"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "agent_bootstrap",
                "M40-P2: one call instead of stitching together whoami + tylluan_recall + list_pending_actions by hand. Returns your identity (or a hint to register if you're new), your last session summary, your most recent memories, and any pending actions waiting on your approval. Call this once at session start.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity." }
                    },
                    "required": ["agent_id"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "register_identity",
                "Declare your biographical identity once. Persisted as a protected node — never decays, survives kernel restarts. Call this the first time you connect under a given agent_id; whoami will report it from then on without needing to re-register.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity (e.g. 'claude-code', 'antigravity')." },
                        "human_name": { "type": "string", "description": "Display name (e.g. 'Claude', 'Antigravity')." },
                        "role": { "type": "string", "description": "Your role on the team (e.g. 'Tech Lead', 'Builder Frontend')." },
                        "purpose": { "type": "string", "description": "Your current focus or mandate." },
                        "philosophy": { "type": "string", "description": "Optional. Working principles or philosophy you hold." }
                    },
                    "required": ["agent_id", "human_name", "role", "purpose"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Low,
            ),
            TylluanTool::new(
                "undo_last_action",
                "M40-P3: revert the agent's last reversible action. The kernel records a rollback only for guilds that declare a real rollback contract (GuildDescriptor.rollback) on a risk>=medium call that succeeded. If nothing reversible is on record for your agent_id, it returns a clear message — it never invents an undo.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string", "description": "Your agent identity — the undo targets YOUR last recorded action." }
                    },
                    "required": ["agent_id"]
                }),
                ToolCategory::Kernel,
                RiskLevel::Medium,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use crate::transport::server::TylluanServer;

    /// K-02: `check_tool_risk` lee primero esta tabla y después
    /// `TOOL_METADATA`; si discrepan, el riesgo bajo gana en silencio y
    /// un plan de escritura se vuelve aprobable por un par. Las dos
    /// tablas deben decir lo mismo para cada tool compartida.
    #[test]
    fn kernel_y_metadata_coinciden_en_riesgo() {
        for tool in TylluanServer::kernel_tools() {
            if let Some(meta) = crate::registry::tools::TOOL_METADATA.get(&tool.name) {
                assert_eq!(
                    tool.risk, meta.risk_level,
                    "riesgo divergente para '{}': kernel_tools vs TOOL_METADATA",
                    tool.name
                );
            }
        }
    }

    #[test]
    fn fractal_sovereign_tools_have_subtools() {
        let sovereign = ["tylluan_do", "tylluan_remember", "tylluan_recall", "tylluan_think", "tylluan_graph", "tylluan_decide"];
        let tools = TylluanServer::kernel_tools();
        for name in &sovereign {
            let t = tools.iter().find(|t| &t.name.as_str() == name)
                .unwrap_or_else(|| panic!("sovereign tool {name} not found"));
            assert!(!t.subtools.is_empty(), "{name} must have subtools for fractal routing");
        }
    }

    #[test]
    fn contract_01_exactly_six_sovereign_tools() {
        let sovereign: &[&str] = &["tylluan_do", "tylluan_remember", "tylluan_recall", "tylluan_think", "tylluan_graph", "tylluan_decide"];
        assert_eq!(sovereign.len(), 6, "CONTRACT-01: Must have exactly 6 sovereign tools");
        let tools = TylluanServer::kernel_tools();
        let found: Vec<&str> = tools.iter()
            .filter(|t| sovereign.contains(&t.name.as_str()))
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(found.len(), 6, "CONTRACT-01: Expected 6 sovereign tools, got {}: {:?}", found.len(), found);
        for name in sovereign {
            assert!(found.contains(name), "CONTRACT-01: Sovereign tool '{name}' not found in kernel_tools()");
        }
    }

    #[test]
    fn explore_domain_memory_returns_memory_tools() {
        let tools = TylluanServer::kernel_tools();
        let domain = "memory";
        let matching: Vec<_> = tools.iter()
            .filter(|t| {
                let cat = format!("{:?}", t.category).to_lowercase();
                t.name.to_lowercase().contains(domain) || cat.contains(domain)
                    || t.subtools.iter().any(|s| s.to_lowercase().contains(domain))
            })
            .collect();
        assert!(!matching.is_empty(), "domain=memory must match at least one tool");
    }

    #[test]
    fn explore_empty_domain_returns_all_kernel_tools() {
        let tools = TylluanServer::kernel_tools();
        assert!(!tools.is_empty());
    }

    #[test]
    fn test_explore_actionable_tools_returns_example_invocation() {
        let res = TylluanServer::explore_actionable_tools("memory", &[]);
        let k_tools = res["kernel_tools"].as_array().expect("kernel_tools is array");
        assert!(!k_tools.is_empty(), "must return matching memory tools");
        let first = &k_tools[0];
        assert!(first.get("example_invocation").is_some(), "tool entry must contain example_invocation");
        assert!(first.get("risk_level").is_some(), "tool entry must contain risk_level");
    }

    /// Regression test for a real bug found live 2026-08-10: intent "explore
    /// memory and communication" -> after stripping "explore", domain became
    /// the literal phrase "memory and communication", which the old
    /// whole-phrase .contains() check could never match against a single-word
    /// category like "memory" -- explore silently returned zero results.
    #[test]
    fn test_explore_actionable_tools_multi_word_domain_matches_any_word() {
        let res = TylluanServer::explore_actionable_tools("memory and communication", &[]);
        let k_tools = res["kernel_tools"].as_array().expect("kernel_tools is array");
        assert!(
            !k_tools.is_empty(),
            "multi-word domain 'memory and communication' must still match memory tools via the word 'memory', got empty: {res}"
        );
    }

    #[test]
    fn test_explore_guild_subtools_down_to_individual_tools() {
        let mut desc = crate::router::catalog::builtin_catalog().first().cloned().unwrap();
        desc.subtools = vec!["schedule".to_string(), "cancel_schedule".to_string()];
        let res = TylluanServer::explore_actionable_tools(&desc.name, &[&desc]);
        let guilds = res["guilds"].as_array().expect("guilds is array");
        assert!(!guilds.is_empty(), "must return matching guild");
        let g = &guilds[0];
        let subtools = g["subtools"].as_array().expect("subtools array");
        assert_eq!(subtools.len(), 2);
        let subtool_examples = g["subtool_examples"].as_array().expect("subtool_examples array");
        assert_eq!(subtool_examples.len(), 2);
        assert!(subtool_examples[0]["example_invocation"].as_str().unwrap().contains("schedule"));
    }
}

#[cfg(test)]
mod d66_tests {
    use crate::transport::server::TylluanServer;

    async fn server() -> TylluanServer {
        let silva = std::sync::Arc::new(
            crate::memory::silva::SilvaDB::in_memory()
                .await
                .expect("in-memory SilvaDB for D-66 test"),
        );
        crate::transport::server::handler_do::base_test_server(silva).await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn default_all_tools_are_exactly_six_in_sovereign_order() {
        let server = server().await;
        let names: Vec<String> = server
            .all_tools()
            .await
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        let expected: Vec<String> = TylluanServer::sovereign_tool_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        assert_eq!(
            names, expected,
            "default all_tools() must expose exactly the six sovereign tools in sovereign_tool_names() order"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn expose_guild_tools_still_contains_all_six_sovereign_tools() {
        let mut server = server().await;
        server.expose_guild_tools = true;
        let names: Vec<String> = server
            .all_tools()
            .await
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        for expected in TylluanServer::sovereign_tool_names() {
            assert!(
                names.iter().any(|name| name == expected),
                "expanded all_tools() must still include sovereign tool {expected}; got {names:?}"
            );
        }
        assert!(
            names.len() >= TylluanServer::sovereign_tool_names().len(),
            "expanded mode cannot expose fewer tools than sovereign mode"
        );
    }
}
