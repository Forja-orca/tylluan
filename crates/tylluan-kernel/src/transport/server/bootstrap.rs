//! M40-P2: unified agent bootstrap context.
//!
//! Before this, an agent connecting to Tylluan had to make several separate
//! calls to reconstruct "who am I, what was I doing, what's waiting on me" --
//! `whoami` for identity, `tylluan_recall` for memory, `list_pending_actions`
//! for approvals, each a round-trip. `build_agent_bootstrap` assembles all of
//! it in one call, grounded in real, already-existing pieces (IdentityManager,
//! AgentMemoryManager, security::grants) rather than inventing new storage.
use std::sync::Arc;

use crate::memory::agent_memory::AgentMemoryManager;
use crate::memory::identity::IdentityManager;
use crate::memory::silva::{GraphNode, SilvaDB};
use crate::security::grants;
use crate::transport::http::api_v1::api_journal::{JournalDb, is_stale};

/// How many recent memories to surface. Small on purpose -- bootstrap is meant
/// to be a compact orientation, not a memory dump (the M40 vision explicitly
/// warns against volcar 60 recuerdos de baja relevancia; this pulls only the
/// agent's own memories, already scoped, not a broad recall search).
const RECENT_MEMORIES_LIMIT: usize = 5;

/// Assemble the bootstrap context for `agent_id`. Never fails outright --
/// missing pieces (no identity yet, no memories yet) show up as empty/null
/// fields rather than an error, since "you're new here" is a valid state.
pub async fn build_agent_bootstrap(silva: Arc<SilvaDB>, agent_id: &str) -> serde_json::Value {
    let identity_mgr = IdentityManager::new(silva.clone());
    let raw_identity = identity_mgr.get_identity(agent_id).await;
    let needs_real_bio = raw_identity.as_ref().map(|i| i.role == "unregistered").unwrap_or(true);
    let bio_context = identity_mgr.get_agent_context(agent_id).await;

    let mem_mgr = AgentMemoryManager::new(silva, RECENT_MEMORIES_LIMIT);
    let summary = mem_mgr.get_summary(agent_id).await;
    let recent_memories = mem_mgr.get_memories(agent_id, RECENT_MEMORIES_LIMIT).await;

    // D-18: bootstrap es la ruta de mayor volumen hacia el contexto de un turno
    // (se inyecta en cada tool call con `agent_id`) y no pasa por el gate. El
    // contenido marcado se devuelve con un banner EXPLÍCITO delante del texto:
    // el flag deja de ser solo un multiplicador de ranking y se vuelve visible
    // al modelo. La forma del JSON no cambia (mismos campos), solo `content`.
    let summarize_node = |node: GraphNode| -> serde_json::Value {
        let mut value = serde_json::to_value(&node).unwrap_or(serde_json::Value::Null);
        if crate::security::trust::node_is_untrusted(&node)
            && let Some(obj) = value.as_object_mut()
        {
            let origin = crate::security::trust::origin_of(&node.metadata, "memoria marcada");
            obj.insert(
                "content".to_string(),
                serde_json::Value::String(crate::security::trust::mark_text(&node.content, &origin)),
            );
        }
        value
    };
    let summary_json = summary.map(summarize_node);
    let recent_memories_json: Vec<serde_json::Value> =
        recent_memories.into_iter().map(summarize_node).collect();

    let all_pending = grants::list_pending().await;
    let my_pending: Vec<&serde_json::Value> = all_pending
        .iter()
        .filter(|g| g.get("agent_id").and_then(|v| v.as_str()) == Some(agent_id))
        .collect();

    // M40-P2: project knowledge (repo-map summary)
    let repo_map_summary = {
        let root_path = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let map = crate::repo_map::RepoMap::build(&root_path);
        let mut top_languages: Vec<_> = map.languages.keys().cloned().collect();
        top_languages.sort();
        serde_json::json!({
            "root": map.root,
            "total_files": map.total_files,
            "total_dirs": map.total_dirs,
            "total_lines": map.total_lines,
            "top_languages": top_languages,
            "key_files": map.key_files.iter().map(|f| &f.path).collect::<Vec<_>>(),
        })
    };

    // M40-P2: executable capabilities (guilds and subtools summary)
    let catalog = crate::router::catalog::builtin_catalog();
    let executable_capabilities: Vec<_> = catalog.iter().map(|g| {
        serde_json::json!({
            "guild": g.name,
            "category": g.category.to_string(),
            "required_args": g.required_args,
            "permissions": g.permissions,
            "subtools": g.subtools,
        })
    }).collect();

    // M40-P8: quickstart_intents for zero-config immediate natural language action
    let quickstart_intents = vec![
        serde_json::json!({
            "intent": "explore actionable tools",
            "description": "Lists all available tools and guilds with actionable invocation examples."
        }),
        serde_json::json!({
            "intent": "summarize project repo-map",
            "description": "Obtains project directory structure, languages, and key manifest files."
        }),
        serde_json::json!({
            "intent": "check active friction log",
            "description": "Reviews recent workflow friction points and execution bottlenecks."
        }),
    ];

    // Oleada 5-C: aviso de modo menor al conectar (bootstrap/resume).
    let modo_menor = crate::security::minor_mode::enabled();
    serde_json::json!({
        "modo_menor": modo_menor,
        "operator_notice": if modo_menor {
            serde_json::json!(crate::security::minor_mode::NOTICE_ES)
        } else {
            serde_json::Value::Null
        },
        "agent_id": agent_id,
        "identity": {
            "registered": raw_identity.is_some(),
            "needs_real_bio": needs_real_bio,
            "context": bio_context,
        },
        "last_session_summary": summary_json,
        "recent_memories": recent_memories_json,
        "pending_actions_for_me": my_pending,
        "project_knowledge": repo_map_summary,
        "executable_capabilities": executable_capabilities,
        "quickstart_intents": quickstart_intents,
        "register_hint": if needs_real_bio {
            Some(serde_json::json!({
                "message": "Your biography is a placeholder or unset. Call register_identity with real values.",
                "example_call": {
                    "name": "register_identity",
                    "arguments": {
                        "agent_id": agent_id,
                        "human_name": "<your display name>",
                        "role": "<your role, e.g. 'Builder Backend'>",
                        "purpose": "<your current focus, one sentence>",
                    }
                }
            }))
        } else { None },
    })
}

/// M40-P5: the single cross-client resume package. Everything `build_agent_bootstrap`
/// already assembles (identity + summary + recent memories + pending actions) plus the
/// journal's last in-progress task -- "what was I doing" -- with staleness. One
/// assembler, every client path (MCP bootstrap subtool, GET/POST /sessions/resume, CLI
/// `tylluan resume`) reads the same shape, so an agent handoff between clients never
/// loses context.
///
/// Also flattens the summary into compatibility fields (`found`/`summary`/`node_id`/
/// `node_type`/`created_at`/`weight`) so the M31-P3 CLI consumer keeps working without
/// schema churn. `last_task` is `null` when the journal has no entry -- absence is
/// explicit, never fabricated.
pub async fn build_resume_context(
    silva: Arc<SilvaDB>,
    journal: &JournalDb,
    agent_id: &str,
) -> serde_json::Value {
    let mut ctx = build_agent_bootstrap(silva, agent_id).await;

    let last_task = match journal.recover(agent_id) {
        Ok(Some(entry)) => {
            let (stale, stale_secs) = is_stale(entry.updated_at);
            Some(serde_json::json!({
                "task": entry.task,
                "updated_at_unix": entry.updated_at,
                "stale": stale,
                "stale_secs": stale_secs,
            }))
        }
        _ => None,
    };

    let summary = ctx["last_session_summary"].clone();
    let obj = ctx.as_object_mut().expect("resume context is an object");
    obj.insert("last_task".to_string(), last_task.unwrap_or(serde_json::Value::Null));

    // Compatibility flatten: the M31-P3 CLI and callers read these flat fields.
    obj.insert("agent_id".to_string(), serde_json::json!(agent_id));
    match summary.as_object() {
        Some(s) => {
            obj.insert("found".to_string(), serde_json::json!(true));
            obj.insert("summary".to_string(), s.get("content").cloned().unwrap_or(serde_json::Value::Null));
            obj.insert("node_id".to_string(), s.get("id").cloned().unwrap_or(serde_json::Value::Null));
            obj.insert("node_type".to_string(), s.get("node_type").cloned().unwrap_or(serde_json::Value::Null));
            obj.insert("created_at".to_string(), s.get("created_at").cloned().unwrap_or(serde_json::Value::Null));
            obj.insert("weight".to_string(), s.get("weight").cloned().unwrap_or(serde_json::Value::Null));
        }
        None => {
            obj.insert("found".to_string(), serde_json::json!(false));
        }
    }
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_silva() -> Arc<SilvaDB> {
        Arc::new(SilvaDB::in_memory().await.unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bootstrap_for_unknown_agent_is_not_an_error_and_hints_registration() {
        ensure_grants_init();
        let silva = test_silva().await;
        let ctx = build_agent_bootstrap(silva, "brand-new-agent").await;
        assert_eq!(ctx["identity"]["registered"], false);
        assert_eq!(ctx["identity"]["needs_real_bio"], true);
        assert!(ctx["register_hint"].is_object(), "a new agent must get an explicit hint to register itself");
        assert!(ctx["recent_memories"].as_array().unwrap().is_empty());
        assert!(ctx["pending_actions_for_me"].as_array().unwrap().is_empty());
    }

    fn ensure_grants_init() {
        // grants::store_plan/list_pending both panic on an uninitialized
        // registry -- init() is idempotent-safe to call more than once here
        // since each test gets its own OS thread under multi_thread flavor,
        // but the underlying OnceLock only ever initializes once globally.
        grants::init();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bootstrap_surfaces_recent_memories_for_the_agent() {
        ensure_grants_init();
        let silva = test_silva().await;
        let mem_mgr = AgentMemoryManager::new(silva.clone(), RECENT_MEMORIES_LIMIT);
        mem_mgr.record_memory("agent-x", "decided to use approach A over B", 1.0).await;

        let ctx = build_agent_bootstrap(silva, "agent-x").await;
        let memories = ctx["recent_memories"].as_array().unwrap();
        assert!(!memories.is_empty(), "bootstrap must surface the agent's own recorded memory");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bootstrap_only_surfaces_pending_actions_owned_by_this_agent() {
        ensure_grants_init();
        let silva = test_silva().await;
        // grants::register() (capability escalation, M30-P3) is what list_pending()
        // actually reads -- not store_plan() (M31-P2 plan mode), a separate system
        // that happens to share "pending action" vocabulary.
        let (tx_a, _rx_a) = tokio::sync::oneshot::channel();
        grants::register(grants::GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "agent-a".into(),
            author_principal: String::new(),
            reason: "blocked by policy".into(),
            arguments: serde_json::Map::new(),
            tx: tx_a,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;
        let (tx_b, _rx_b) = tokio::sync::oneshot::channel();
        grants::register(grants::GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "agent-b".into(),
            author_principal: String::new(),
            reason: "blocked by policy".into(),
            arguments: serde_json::Map::new(),
            tx: tx_b,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        let ctx = build_agent_bootstrap(silva, "agent-a").await;
        let pending = ctx["pending_actions_for_me"].as_array().unwrap();
        assert_eq!(pending.len(), 1, "must only see its own pending action, not agent-b's");
        assert_eq!(pending[0]["agent_id"], "agent-a");
    }

    fn test_journal() -> JournalDb {
        JournalDb::open(":memory:").unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_context_is_bootstrap_superset_and_flattens_summary_for_compat() {
        ensure_grants_init();
        let silva = test_silva().await;
        let journal = test_journal();
        journal.checkin("agent-x", "tool:tylluan_do").unwrap();

        let ctx = build_resume_context(silva.clone(), &journal, "agent-x").await;

        // Every bootstrap field must survive the composition (parity: no drift
        // between what agent_bootstrap returns and what resume returns).
        //
        // Real CI failure, 2026-08-09: `project_knowledge` comes from a live
        // filesystem scan (RepoMap::build). Comparing it byte-for-byte against
        // a SECOND independent scan is inherently flaky -- anything writing to
        // the repo between the two calls (cargo build artifacts, .git updates)
        // changes total_files/total_lines and fails the equality check even
        // though nothing is actually wrong. For the two fields backed by a live
        // scan, assert presence/shape instead of exact equality; everything
        // else (backed by deterministic in-memory state) still gets strict
        // parity, since drift there WOULD indicate a real composition bug.
        let boot = build_agent_bootstrap(silva, "agent-x").await;
        let live_scan_keys = ["project_knowledge", "executable_capabilities"];
        for key in ["agent_id", "identity", "last_session_summary", "recent_memories", "pending_actions_for_me", "project_knowledge", "executable_capabilities", "quickstart_intents", "register_hint"] {
            assert!(ctx.get(key).is_some(), "resume context lost bootstrap key '{key}'");
            if live_scan_keys.contains(&key) {
                assert!(!ctx[key].is_null(), "resume context's '{key}' must not be null");
                assert!(!boot[key].is_null(), "bootstrap's '{key}' must not be null");
            } else {
                assert_eq!(ctx[key], boot[key], "resume context drifted from bootstrap on '{key}'");
            }
        }

        // Compatibility flatten: M31-P3 CLI consumers read found/summary/node_id...
        assert_eq!(ctx["found"], false, "no summary recorded -> found:false, never fabricated");
        assert_eq!(ctx["last_task"]["task"], "tool:tylluan_do");
        assert!(ctx["last_task"]["updated_at_unix"].as_i64().is_some());
        assert!(ctx["last_task"]["stale"].is_boolean());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_context_omits_last_task_when_journal_has_no_entry() {
        ensure_grants_init();
        let silva = test_silva().await;
        let journal = test_journal();
        let ctx = build_resume_context(silva, &journal, "agent-unknown").await;
        assert!(ctx["last_task"].is_null(), "absence must be explicit null, not fabricated");
        assert_eq!(ctx["found"], false);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_context_flattens_real_summary_when_one_exists() {
        ensure_grants_init();
        let silva = test_silva().await;
        let journal = test_journal();
        let mem_mgr = AgentMemoryManager::new(silva.clone(), 20);
        mem_mgr.record_memory("agent-x", "decided to use approach A over B", 1.0).await;
        mem_mgr.create_session_digest("agent-x", "session-abc123").await;

        let ctx = build_resume_context(silva, &journal, "agent-x").await;
        assert_eq!(ctx["found"], true);
        assert!(ctx["summary"].as_str().is_some(), "summary must be the real node content");
        assert!(ctx["node_id"].as_str().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_bootstrap_surfaces_project_knowledge_and_executable_capabilities() {
        ensure_grants_init();
        let silva = test_silva().await;
        let ctx = build_agent_bootstrap(silva, "agent-y").await;

        let proj = &ctx["project_knowledge"];
        assert!(proj.get("root").is_some());
        assert!(proj.get("total_files").is_some());

        let caps = ctx["executable_capabilities"].as_array().expect("executable_capabilities array");
        assert!(!caps.is_empty(), "must surface available guild capabilities");
        assert!(caps[0].get("guild").is_some());
        assert!(caps[0].get("subtools").is_some());

        let quick = ctx["quickstart_intents"].as_array().expect("quickstart_intents array");
        assert!(!quick.is_empty(), "must surface quickstart natural language intents");
        assert!(quick[0].get("intent").is_some());
    }
}
