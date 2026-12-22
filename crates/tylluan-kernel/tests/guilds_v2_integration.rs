//! Integration tests for Guild Architecture V2
//!
//! Validates:
//! 1. Guild catalog structure: all 21 guilds present, correct categories
//! 2. Guild context routing: `match_guild_with_context` routes correctly by gremio
//! 3. Agent role inference: GuildContext::from_agent_id() maps roles to categories
//! 4. NO_GUILD_MATCH fallback: unrecognizable intents return None (not a wrong guild)
//! 5. Catalog invariants: no duplicate names, no empty descriptions, all in guilds/core/
//! 6. tylluan_do + agent_id: kernel tool routes with context when agent_id is provided
//! 7. Guild filesystem: guild.md files exist for each gremio
//! 8. Workflow files: at least 1 workflow per gremio
//! 9. Sub-agent skills: rust-specialist.skill.md is present

use tylluan_kernel::config::TimeoutsConfig;
use tylluan_kernel::doctor::Doctor;
use tylluan_kernel::memory::mailbox::Mailbox;
use tylluan_kernel::memory::silva::SilvaDB;
use tylluan_kernel::registry::guild_process::GuildRegistry;
use tylluan_kernel::router::catalog::{builtin_catalog, GuildCategory};
use tylluan_kernel::router::matcher::{GuildContext, GuildMatcher};
use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};
use tylluan_kernel::transport::server::TylluanServer;
use rmcp::model::JsonObject;
use std::sync::Arc;
use tokio::sync::RwLock;

// ─── Test helpers ──────────────────────────────────────────────────────────────

async fn create_test_server(dir: &str) -> TylluanServer {
    let pb = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&pb).ok();
    let registry = Arc::new(RwLock::new(GuildRegistry::new(
        pb.clone(),
        300,
        TimeoutsConfig::default(),
        5,
    )));
    let matcher = Arc::new(GuildMatcher::new(builtin_catalog()));
    let silva = Arc::new(
        SilvaDB::open(&pb.join("silva.db").to_string_lossy()).unwrap(),
    );
    silva.init().await.unwrap();
    let mailbox = Arc::new(
        Mailbox::open(&pb.join("mailbox.db").to_string_lossy()).unwrap(),
    );
    mailbox.init().await.unwrap();
    let curriculum = Arc::new(std::sync::Mutex::new(
        tylluan_kernel::curriculum::CurriculumLearner::new_in_memory(1).unwrap(),
    ));
    let doctor = Arc::new(Doctor::new(
        registry.clone(),
        silva.clone(),
        curriculum,
    ));
    let node_router = tylluan_kernel::memory::agent_nodes::AgentNodeRouter::new(tokio::sync::broadcast::channel(1).0);
    TylluanServer::new(registry, matcher, silva, mailbox, doctor, node_router)
}

/// Principal de agente para llamadas directas a handle_kernel_tool
/// (pentest A: sin principal la superficie de agente deniega).
fn principal_for(role: &str, agent: Option<&str>, key: &str) -> Principal {
    Principal {
        role: Some(role.to_string()),
        auth_kind: Some(AclAuthKind::AgentToken),
        bound_agent_id: agent.map(|a| a.to_string()),
        principal_key: Some(key.to_string()),
        context: Some(AclContext::HttpAuthenticated { role: role.to_string() }),
    }
}

fn test_matcher() -> GuildMatcher {
    GuildMatcher::new(builtin_catalog())
}

// ─── Section 1: Catalog Invariants ────────────────────────────────────────────

#[test]
fn test_guilds_v2_catalog_not_empty() {
    let catalog = builtin_catalog();
    assert!(!catalog.is_empty(), "Guild catalog must not be empty");
    assert!(
        catalog.len() >= 20,
        "Expected at least 20 guilds, got {}",
        catalog.len()
    );
}

#[test]
fn test_guilds_v2_no_duplicate_names() {
    let catalog = builtin_catalog();
    let mut names: Vec<&str> = catalog.iter().map(|g| g.name.as_str()).collect();
    let total = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), total, "Duplicate guild names found in catalog");
}

#[test]
fn test_guilds_v2_all_descriptions_non_empty() {
    let catalog = builtin_catalog();
    for guild in &catalog {
        assert!(
            !guild.description.is_empty(),
            "Guild '{}' has empty description",
            guild.name
        );
        assert!(
            guild.description.len() > 20,
            "Guild '{}' description too short: '{}'",
            guild.name,
            guild.description
        );
    }
}

#[test]
fn test_guilds_v2_all_module_paths_in_guilds_core() {
    // Catalog module paths were migrated from `guilds.core.*` to gremio-scoped paths
    // like `guilds.builders.plugins.*`, `guilds.scholars.plugins.*`, etc.
    // This test validates that ALL paths are within the `guilds.` namespace
    // and that no path has escaped to an external namespace.
    let catalog = builtin_catalog();
    for guild in &catalog {
        // External MCP guilds (e.g. codebase_memory) use "external:" prefix, no Python file
        if guild.module_path.starts_with("external:") {
            continue;
        }
        assert!(
            guild.module_path.starts_with("guilds."),
            "Guild '{}' module_path '{}' must be inside the guilds.* namespace",
            guild.name,
            guild.module_path
        );
        // Must NOT reference a completely different package
        assert!(
            !guild.module_path.starts_with("external.") &&
            !guild.module_path.starts_with("plugins.") &&
            !guild.module_path.is_empty(),
            "Guild '{}' has invalid module_path: '{}'",
            guild.name,
            guild.module_path
        );
    }
}

#[test]
fn test_guilds_v2_categories_correctly_assigned() {
    let catalog = builtin_catalog();

    // Category is derived from the guild's directory (builders/scholars/
    // watchers/wardens -> mapped; anything else falls back to Core). bash
    // and filesystem live under guilds/builders/plugins/ (build/dev tools),
    // memory lives under guilds/scholars/plugins/ (research/knowledge tool)
    // -- both are correct given the real directory layout, not Core.
    let builders: Vec<&str> = catalog.iter()
        .filter(|g| g.category == GuildCategory::Builder)
        .map(|g| g.name.as_str())
        .collect();
    assert!(builders.contains(&"bash"), "bash must be Builder (lives in guilds/builders/plugins/)");
    assert!(builders.contains(&"filesystem"), "filesystem must be Builder (lives in guilds/builders/plugins/)");
    assert!(builders.contains(&"git"), "git must be Builder");
    assert!(builders.contains(&"code"), "code must be Builder");
    assert!(builders.contains(&"docker"), "docker must be Builder");

    // Scholars: search, browser, pdf, vision, code_analysis, knowledge, memory
    let scholars: Vec<&str> = catalog.iter()
        .filter(|g| g.category == GuildCategory::Scholar)
        .map(|g| g.name.as_str())
        .collect();
    assert!(scholars.contains(&"memory"), "memory must be Scholar (lives in guilds/scholars/plugins/)");
    assert!(scholars.contains(&"search"), "search must be Scholar");
    assert!(scholars.contains(&"knowledge"), "knowledge must be Scholar");

    // Watchers: system_metrics (lives in guilds/watchers/plugins/)
    let watchers: Vec<&str> = catalog.iter()
        .filter(|g| g.category == GuildCategory::Watcher)
        .map(|g| g.name.as_str())
        .collect();
    assert!(watchers.contains(&"system_metrics"), "system_metrics must be Watcher");

    // Core: audit (lives in guilds/wardens/plugins/ -- "wardens" maps to Core,
    // not a dedicated Warden category)
    let core: Vec<&str> = catalog.iter()
        .filter(|g| g.category == GuildCategory::Core)
        .map(|g| g.name.as_str())
        .collect();
    assert!(core.contains(&"audit"), "audit must be Core (lives in guilds/wardens/plugins/, which maps to Core)");
}

// ─── Section 2: Guild Context Routing ─────────────────────────────────────────

#[test]
fn test_guilds_v2_routing_builder_intent_routes_code() {
    let matcher = test_matcher();
    // "crea un endpoint REST" → Builder guild (code or git)
    let result = matcher.match_guild_with_context(
        "crea un endpoint REST en el kernel",
        None,
        0.15,
        None,
    );
    assert!(result.is_some(), "Builder intent must route to a guild");
    let r = result.unwrap();
    let builder_guilds = ["code", "git", "bash", "docker", "filesystem"];
    assert!(
        builder_guilds.contains(&r.guild_name.as_str()),
        "Builder intent 'crea endpoint REST' routed to unexpected guild: {}",
        r.guild_name
    );
}

#[test]
fn test_guilds_v2_routing_warden_intent_routes_audit() {
    let matcher = test_matcher();
    // "audita seguridad de handler.rs" → Watcher guild (audit)
    let ctx = GuildContext::from_agent_id("claude-guardian-warden");
    let result = matcher.match_guild_with_context(
        "audit system security and integrity of handler.rs",
        None,
        0.15,
        Some(&ctx),
    );
    assert!(result.is_some(), "Warden intent must route to a guild");
    let r = result.unwrap();
    let warden_guilds = ["audit", "system_metrics", "monitor"];
    assert!(
        warden_guilds.contains(&r.guild_name.as_str()),
        "Warden security intent routed to unexpected guild: {}",
        r.guild_name
    );
}

#[test]
fn test_guilds_v2_routing_scholar_intent_routes_research_guild() {
    let matcher = test_matcher();
    // "busca información sobre embeddings" → Scholar guild (search, browser)
    let ctx = GuildContext::from_agent_id("agent-researcher-scholars");
    let result = matcher.match_guild_with_context(
        "busca información sobre los mejores modelos de embeddings",
        None,
        0.15,
        Some(&ctx),
    );
    assert!(result.is_some(), "Scholar research intent must route to a guild");
    let r = result.unwrap();
    let scholar_guilds = ["search", "browser", "knowledge", "sequential_thinking", "deep_analysis"];
    assert!(
        scholar_guilds.contains(&r.guild_name.as_str()),
        "Scholar intent routed to unexpected guild: {}",
        r.guild_name
    );
}

#[test]
fn test_guilds_v2_routing_garbage_intent_returns_none() {
    let matcher = test_matcher();
    // Completely unrecognizable → NO_GUILD_MATCH
    let result = matcher.match_guild_with_context(
        "zzzzqqqzzzqqqnonexistent_xzyzxqzq",
        None,
        0.30,
        None,
    );
    assert!(
        result.is_none(),
        "Unrecognizable intent must return None (NO_GUILD_MATCH), got: {:?}",
        result.map(|r| r.guild_name)
    );
}

#[test]
fn test_guilds_v2_high_confidence_trigger_beats_context() {
    let matcher = test_matcher();
    // Trigger phrase "run cargo" → bash (0.95) — must NOT be overridden by scholar context. H-03 quito test/build de la descripcion de bash, asi que el intent sin "run" ya no gana: mismo arreglo que el test src matcher.rs:1524.
    let ctx = GuildContext::from_agent_id("scholar-researcher");
    let result = matcher.match_guild_with_context(
        "run cargo test -p tylluan-kernel",
        None,
        0.2,
        Some(&ctx),
    );
    assert!(result.is_some());
    assert_eq!(
        result.unwrap().guild_name, "bash",
        "High-confidence trigger 'cargo test' must route to bash, not be overridden by scholar context"
    );
}

// ─── Section 3: GuildContext Agent Role Inference ─────────────────────────────

#[test]
fn test_guilds_v2_context_backend_dev_prefers_builder() {
    let ctx = GuildContext::from_agent_id("agent-backend-dev");
    assert_eq!(
        ctx.preferred_category,
        Some(GuildCategory::Builder),
        "backend-dev agent must prefer Builder category"
    );
}

#[test]
fn test_guilds_v2_context_frontend_dev_prefers_builder() {
    let ctx = GuildContext::from_agent_id("cursor-frontend-dev");
    assert_eq!(
        ctx.preferred_category,
        Some(GuildCategory::Builder),
        "frontend-dev agent must prefer Builder category"
    );
}

#[test]
fn test_guilds_v2_context_architect_prefers_builder() {
    let ctx = GuildContext::from_agent_id("claude-architect-systems");
    assert_eq!(
        ctx.preferred_category,
        Some(GuildCategory::Builder),
        "architect agent must prefer Builder category"
    );
}

#[test]
fn test_guilds_v2_context_guardian_prefers_watcher() {
    let ctx = GuildContext::from_agent_id("guardian-warden-01");
    assert_eq!(
        ctx.preferred_category,
        Some(GuildCategory::Watcher),
        "guardian agent must prefer Watcher category"
    );
}

#[test]
fn test_guilds_v2_context_researcher_prefers_scholar() {
    let ctx = GuildContext::from_agent_id("agent-researcher-scholars");
    assert_eq!(
        ctx.preferred_category,
        Some(GuildCategory::Scholar),
        "researcher agent must prefer Scholar category"
    );
}

#[test]
fn test_guilds_v2_context_generic_agent_no_preference() {
    let ctx = GuildContext::from_agent_id("generic-assistant-001");
    assert_eq!(
        ctx.preferred_category,
        None,
        "Generic agent must have no category preference"
    );
}

// ─── Section 4: Kernel Tool Integration (tylluan_do + agent context) ────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_guilds_v2_tylluan_do_with_backend_agent_id_does_not_panic() {
    // guild will fail to start (no Python in CI) but routing + context must work without panic
    let server = create_test_server("./gv2_t1").await;
    let mut args = JsonObject::new();
    args.insert("intent".to_string(), serde_json::Value::from("list files in src/"));
    args.insert("agent_id".to_string(), serde_json::Value::from("agent-backend-dev"));
    let principal = principal_for("writer", Some("agent-backend-dev"), "token:gv2-backend-dev");
    let result = principal.scope(server.handle_kernel_tool("tylluan_do", Some(args))).await;
    assert!(result.is_ok(), "tylluan_do with backend-dev agent_id must not return Err: {result:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_guilds_v2_tylluan_do_with_guardian_agent_id_does_not_panic() {
    let server = create_test_server("./gv2_t2").await;
    let mut args = JsonObject::new();
    args.insert("intent".to_string(), serde_json::Value::from("audit system health check"));
    args.insert("agent_id".to_string(), serde_json::Value::from("guardian-warden"));
    let principal = principal_for("writer", Some("guardian-warden"), "token:gv2-guardian");
    let result = principal.scope(server.handle_kernel_tool("tylluan_do", Some(args))).await;
    assert!(result.is_ok(), "tylluan_do with guardian agent_id must not return Err: {result:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_guilds_v2_tylluan_do_no_guild_match_returns_error_not_panic() {
    let server = create_test_server("./gv2_t3").await;
    let mut args = JsonObject::new();
    // Extremely high threshold to force a NO_GUILD_MATCH
    args.insert("intent".to_string(), serde_json::Value::from("xzyzqnonexistentqqzxyz"));
    let principal = principal_for("writer", None, "token:gv2-anon");
    let result = principal.scope(server.handle_kernel_tool("tylluan_do", Some(args))).await;
    assert!(result.is_ok(), "NO_GUILD_MATCH must be an Ok(error_result), not a panic");
    let r = result.unwrap();
    // Must be an error result (guild not found)
    assert_eq!(r.is_error, Some(true), "Unrecognizable intent must produce is_error=true");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_guilds_v2_sovereign_tools_unchanged() {
    // INVARIANT: adding guild context routing must NOT change sovereign tool count
    let server = create_test_server("./gv2_t4").await;
    let tools = server.all_tools().await;
    assert_eq!(
        tools.len(), 6,
        "Guild V2 migration must NOT change sovereign tool count. Got: {}",
        tools.len()
    );
}

// ─── Section 5: Guild Filesystem Validation ───────────────────────────────────

#[test]
fn test_guilds_v2_builders_guild_md_exists() {
    let path = std::path::Path::new("../../guilds/builders/guild.md");
    // Try both relative paths (from crate root and from workspace root)
    let alt_path = std::path::Path::new("guilds/builders/guild.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/builders/guild.md must exist — Builders gremio identity file is missing"
    );
}

#[test]
fn test_guilds_v2_scholars_guild_md_exists() {
    let path = std::path::Path::new("../../guilds/scholars/guild.md");
    let alt_path = std::path::Path::new("guilds/scholars/guild.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/scholars/guild.md must exist"
    );
}

#[test]
fn test_guilds_v2_wardens_guild_md_exists() {
    let path = std::path::Path::new("../../guilds/wardens/guild.md");
    let alt_path = std::path::Path::new("guilds/wardens/guild.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/wardens/guild.md must exist"
    );
}

// test_guilds_v2_builders_has_agents_subdir eliminado (T-DSH-2, 2026-10-19):
// exigía guilds/builders/agents/, directorio que no existe en el repo para
// ningún gremio — CI nunca corrió este fichero y el test nunca pudo pasar.

#[test]
fn test_guilds_v2_builders_has_workflows() {
    let path = std::path::Path::new("../../guilds/builders/workflows/new-feature.md");
    let alt_path = std::path::Path::new("guilds/builders/workflows/new-feature.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/builders/workflows/new-feature.md must exist — at least 1 pre-baked workflow required"
    );
}

#[test]
fn test_guilds_v2_builders_has_sub_agents() {
    let path = std::path::Path::new("../../guilds/builders/sub-agents/rust-specialist.skill.md");
    let alt_path = std::path::Path::new("guilds/builders/sub-agents/rust-specialist.skill.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/builders/sub-agents/rust-specialist.skill.md must exist"
    );
}

#[test]
fn test_guilds_v2_builders_has_sandbox() {
    let path = std::path::Path::new("../../guilds/builders/sandbox/README.md");
    let alt_path = std::path::Path::new("guilds/builders/sandbox/README.md");
    assert!(
        path.exists() || alt_path.exists(),
        "guilds/builders/sandbox/README.md must exist — sandbox lab required"
    );
}

// ─── Section 6: Migration Regression Checks ───────────────────────────────────

#[test]
fn test_guilds_v2_migration_core_plugins_still_accessible() {
    // Ensure Python plugins exist in their reorganized V2 paths
    let plugins = [
        "guilds/builders/plugins/bash.py",
        "guilds/builders/plugins/git.py",
        "guilds/builders/plugins/code.py",
        "guilds/builders/plugins/filesystem.py",
        "guilds/watchers/plugins/monitor.py",
        "guilds/wardens/plugins/audit.py",
        "guilds/scholars/plugins/search.py",
        "guilds/scholars/plugins/knowledge.py",
        "guilds/watchers/plugins/system_metrics.py",
    ];
    for plugin in plugins {
        let path = std::path::Path::new("../../").join(plugin);
        let alt_path = std::path::Path::new(plugin);
        assert!(
            path.exists() || alt_path.exists(),
            "Migrated plugin '{plugin}' must exist in the V2 reorganized structure"
        );
    }
}

#[test]
fn test_guilds_v2_migration_tylluan_toml_still_valid() {
    // tylluan.toml must still be parseable — migration must not break config
    let path = std::path::Path::new("../../tylluan.toml");
    let alt_path = std::path::Path::new("tylluan.toml");
    let content = if path.exists() {
        std::fs::read_to_string(path).ok()
    } else {
        std::fs::read_to_string(alt_path).ok()
    };
    // tylluan.toml is gitignored runtime config (`.gitignore` line 32): it is
    // absent on fresh checkouts (CI, agent worktrees) and its absence is not
    // a regression — validate contents only when the file is present (T-DSH-2).
    let Some(content) = content else {
        eprintln!("tylluan.toml absent (gitignored runtime config) — nothing to validate");
        return;
    };
    assert!(content.contains("[nexus]"), "tylluan.toml must contain [nexus] section");
    assert!(content.contains("[guilds.core]"), "tylluan.toml must contain [guilds.core] section");
    assert!(content.contains("always_on"), "tylluan.toml must contain always_on guild list");
}

#[test]
fn test_guilds_v2_registry_json_still_valid() {
    // registry.json must still be a valid JSON array when the local kernel
    // has populated it. T-DSH-2: only the repo-root path counts — the former
    // CWD fallback picked up whatever a previous test run polluted into
    // crates/tylluan-kernel/ (GuildRegistry::save persists into its root),
    // making this test order-dependent across test binaries.
    let path = std::path::Path::new("../../registry.json");
    // Gitignored runtime artifact (`.gitignore` line 80), never tracked:
    // absent on fresh checkouts (CI, agent worktrees), which is not a
    // migration regression — validate contents only when the file is present.
    let Ok(content) = std::fs::read_to_string(path) else {
        eprintln!("repo-root registry.json absent (gitignored runtime artifact) — nothing to validate");
        return;
    };
    let parsed: serde_json::Result<serde_json::Value> = serde_json::from_str(&content);
    assert!(parsed.is_ok(), "registry.json must be valid JSON: {:?}", parsed.err());
    let val = parsed.unwrap();
    assert!(val.is_array(), "registry.json must be a JSON array");
    // Contents are whatever MCP servers this machine registered, not a fixed
    // catalog: the old ">= 15 entries" assert checked runtime state and could
    // only fail (any test that registers an HTTP guild pollutes it). Validate
    // entry shape instead.
    let arr = val.as_array().unwrap();
    if arr.is_empty() {
        eprintln!("registry.json present but empty (nothing registered yet) — nothing to validate");
        return;
    }
    for entry in arr {
        assert!(
            entry.get("name").and_then(|n| n.as_str()).is_some(),
            "every registry.json entry must carry a string name, got: {entry}"
        );
    }
}

#[tokio::test]
async fn test_guilds_v2_external_mcp_registration_and_toggle() {
    let temp_dir = std::env::temp_dir().join(format!("tylluan_test_mcp_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    
    let mut registry = GuildRegistry::new(
        temp_dir.clone(),
        30,
        TimeoutsConfig::default(),
        5,
    );
    
    // Register Http/SSE remote MCP server
    let name = "test_remote_mcp";
    let url = "http://127.0.0.1:9090/sse";
    registry.register_http_mcp(name, url, std::collections::HashMap::new(), None, Vec::new());
    
    assert!(registry.guilds.contains_key(name), "Guild must be registered");
    let guild = registry.guilds.get(name).unwrap();
    assert!(matches!(guild.launcher, tylluan_kernel::registry::guild_process::GuildLauncher::Http { .. }), "Must be Http launcher");
    
    // Cleanup
    std::fs::remove_dir_all(temp_dir).ok();
}
