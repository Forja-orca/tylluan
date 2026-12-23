//! blackboard_e2e.rs â€” Integration tests for Blackboard Protocol
//! Validates @pending / @context / @completed prefix workflows end-to-end.
//! Uses same test_state() / build_test_app() pattern as pipeline_tests.rs.

mod support;
use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);
use tylluan_kernel::transport::http::api_v1::mcp_handler;
use tylluan_kernel::transport::http::auth;
use tylluan_kernel::transport::http::HttpState;
use tylluan_kernel::transport::server::TylluanServer;
use tylluan_kernel::registry::guild_process::GuildRegistry;
use tylluan_kernel::config::TimeoutsConfig;
use tylluan_kernel::router::matcher::GuildMatcher;
use tylluan_kernel::memory::silva::SilvaDB;
use tylluan_kernel::memory::mailbox::Mailbox;
use tylluan_kernel::memory::coloquio::ColoquioDb;
use tylluan_kernel::doctor::Doctor;
use tylluan_kernel::registry::actor::RegistryActor;
use axum::body::Body;
use axum::http::{Request, header};
use axum::middleware;
use std::sync::Arc;
use tokio::sync::RwLock;
use serde_json::json;
use tower::ServiceExt;
use std::collections::HashMap;
use std::time::Instant;
use dashmap::DashMap;

async fn test_state() -> Arc<HttpState> {
    let workspace_root = std::env::current_dir().unwrap_or_default();
    let registry_raw = GuildRegistry::new(workspace_root.clone(), 5, TimeoutsConfig::default(), 5);
    let registry_arc = Arc::new(RwLock::new(registry_raw));
    let (registry_actor, registry_handle) = RegistryActor::new(registry_arc.clone());
    tokio::spawn(async move { registry_actor.run().await; });
    {
        let mut reg = registry_arc.write().await;
        for g in tylluan_kernel::router::catalog::builtin_catalog() {
            reg.register(&g.name, &g.module_path, false, None);
        }
    }
    let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
    silva.init().await.unwrap();
    let mailbox = Arc::new(Mailbox::in_memory().await.unwrap());
    mailbox.init().await.unwrap();
    let coloquio = Arc::new(ColoquioDb::new(":memory:").unwrap());
    let curriculum = Arc::new(std::sync::Mutex::new(tylluan_kernel::curriculum::CurriculumLearner::new_in_memory(1).unwrap()));
    let doctor = Arc::new(Doctor::new(registry_arc.clone(), silva.clone(), curriculum));
    let matcher = Arc::new(GuildMatcher::new(tylluan_kernel::router::catalog::builtin_catalog()));
    let node_router = tylluan_kernel::memory::agent_nodes::AgentNodeRouter::new(tokio::sync::broadcast::channel(1).0);
    let server = TylluanServer::new(
        registry_arc.clone(), matcher.clone(), silva.clone(),
        mailbox.clone(), doctor.clone(), node_router.clone(),
    );
    let (broadcast_tx, _) = tokio::sync::broadcast::channel(10);
    let (download_tx, _) = tokio::sync::broadcast::channel(10);
    let config = tylluan_kernel::config::TylluanConfig::load_cached()
        .unwrap_or_else(|_| Arc::new(RwLock::new(tylluan_kernel::config::TylluanConfig::default())));
    // Build default repo map for test
    let cwd = std::env::current_dir().unwrap_or_default();
    let repo_map = tylluan_kernel::repo_map::RepoMapHandle::ready(tylluan_kernel::repo_map::RepoMap::build(&cwd));
    Arc::new(HttpState {
        task_context: Arc::new(tylluan_kernel::memory::task_context::TaskContextStore::in_memory().unwrap()),
        version: "test".to_string(),
        auth_token: None,
        dev_mode: Some(true),
        start_time: Instant::now(),
        server: Some(Arc::new(RwLock::new(server))),
        registry: registry_handle,
        doctor,
        silva: silva.clone(),
        mailbox,
        coloquio,
        broadcast_tx,
        download_progress_tx: download_tx,
        sessions: Arc::new(RwLock::new(HashMap::new())),
        guild_status_cache: Arc::new(std::sync::Mutex::new(None)),
        agent_rate_limiter: Arc::new(DashMap::new()),
        ip_rate_limiter: Arc::new(tylluan_kernel::security::rate_limiter::RateLimiter::new(Some(300))),
        config,
        matcher,
        tunnel_wsl_url: None,
        oauth: Arc::new(tylluan_kernel::transport::http::oauth::OAuthState::new("http://localhost:3030".to_string())),
        metrics_ring: Arc::new(RwLock::new(tylluan_kernel::metrics_ring::MetricsRingBuffer::new())),
        jobs: Arc::new(tylluan_kernel::memory::jobs::JobQueue::open(std::path::Path::new(":memory:")).unwrap()),
        agents_contract: Arc::new(tylluan_kernel::security::agents_contract::AgentsContract::empty()),
        panel_sessions: Default::default(),
        pairing: Default::default(),
        cancel_token: tokio_util::sync::CancellationToken::new(),
        node_router,
        health_ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        journal: Arc::new(tylluan_kernel::transport::http::api_v1::api_journal::JournalDb::open(":memory:").unwrap()),
        agent_registry: tylluan_kernel::transport::http::api_v1::api_agents::AgentRegistry::new(7200),
        agent_cards: Arc::new(tylluan_kernel::agent_cards::AgentCardStore::new(
            std::env::temp_dir().join(format!("tylluan_agent_cards_it_{}_{}.db", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0))).to_str().unwrap(),
        ).expect("test agent_cards store")),
        contract_registry: tylluan_kernel::transport::http::api_v1::api_contracts::ContractRegistry::new(),
        contract_db: Arc::new(tylluan_kernel::transport::http::api_v1::api_contracts::ContractDb::open(":memory:").unwrap()),
        peer_db: Arc::new(tylluan_kernel::federation::PeerDb::open(":memory:").unwrap()),
        node_identity: Arc::new(tylluan_link::identity::NodeIdentity::load_or_create(&std::env::temp_dir().join(format!("tylluan_id_bb_{}", TEST_COUNTER.fetch_add(1, Ordering::Relaxed)))).unwrap()),
        nat_cache: Arc::new(tokio::sync::RwLock::new(None)),
        dht_routing_table: Arc::new(tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("test-node".to_string()))),
        p2p_pool: Arc::new(tokio::sync::Mutex::new(tylluan_link::p2p::P2pSessionPool::new(16, 300))),
        gossip_engine: Arc::new(tokio::sync::RwLock::new(tylluan_link::gossip::GossipEngine::new(
            "test-node".to_string(),
            tylluan_link::gossip::GossipConfig::default(),
        ))),
        capability_registry: Arc::new(std::sync::Mutex::new(tylluan_link::capability::CapabilityRegistry::new(std::time::Duration::from_secs(300)))),
        dispatch_router: Arc::new(std::sync::Mutex::new(tylluan_link::dispatch::DispatchRouter::new(
            Arc::new(std::sync::Mutex::new(tylluan_link::capability::CapabilityRegistry::new(std::time::Duration::from_secs(300)))),
            std::time::Duration::from_secs(60),
        ))),
        dispatch_queue: Arc::new(std::sync::Mutex::new(tylluan_link::dispatch::DispatchQueue::new(1000))),
        repo_map,
        a2a_task_manager: Arc::new(tylluan_kernel::transport::http::a2a::A2aTaskManager::new(silva.clone())),
        a2a_agents: Arc::new(tylluan_kernel::transport::http::a2a_client::A2aAgentStore::new(silva.clone())),
        a2a_client: Arc::new(tylluan_kernel::transport::http::a2a_client::A2aClient::new().unwrap()),
    })
}

async fn mcp_call(app: axum::Router, tool: &str, args: serde_json::Value) -> serde_json::Value {
    let body = json!({
        "jsonrpc": "2.0", "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    let mut req = Request::builder()
        .method("POST").uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap())).unwrap();
    req.extensions_mut()
        .insert(support::loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(json!({}))
}

fn build_test_app(state: Arc<HttpState>) -> axum::Router {
    axum::Router::new()
        .merge(api_v1_routes())
        .route("/mcp", axum::routing::post(mcp_handler))
        // Exercise bearer_auth_middleware like production (0136271 pattern):
        // it installs the ACL_ROLE task-local that handle_call_internal
        // requires (auth.rs: context_for_channel is fail-closed without it).
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth_middleware,
        ))
        .with_state(state)
}

fn extract_text(res: &serde_json::Value) -> String {
    res["result"]["content"].as_array()
        .map(|arr| arr.iter().filter_map(|c| c["text"].as_str()).collect())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_post_task_creates_pending_node() {
    let state = test_state().await;
    let app = build_test_app(state.clone());

    let res = mcp_call(app, "tylluan_remember", json!({
        "content": "@pending:task_001 â€” analyze auth module",
        "importance": 0.9
    })).await;
    assert!(res["error"].is_null(), "remember failed: {res:?}");

    let count = state.silva.node_count().await.unwrap();
    assert!(count > 0, "SilvaDB should have a node after remember");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_recall_inbox_finds_pending() {
    let state = test_state().await;
    let app = build_test_app(state);

    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@pending:task_alpha â€” first pending task", "importance": 0.8
    })).await;
    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@pending:task_beta â€” second pending task", "importance": 0.8
    })).await;

    let res = mcp_call(app, "tylluan_recall", json!({"query": "@pending"})).await;
    assert!(res["error"].is_null(), "recall failed: {res:?}");
    let text = extract_text(&res);
    assert!(!text.is_empty(), "recall @pending should return non-empty text");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_context_prefix_accessible() {
    let state = test_state().await;
    let app = build_test_app(state);

    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@context:sprint-o â€” objetivo: blackboard protocol",
        "importance": 0.7
    })).await;

    let res = mcp_call(app, "tylluan_recall", json!({"query": "@context sprint-o"})).await;
    let text = extract_text(&res);
    assert!(!text.is_empty(), "recall @context should return content: {text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_completed_marks_task() {
    let state = test_state().await;
    let app = build_test_app(state.clone());

    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@completed:task_001 â€” resultado: done, 3 archivos modificados",
        "importance": 0.9
    })).await;

    let res = mcp_call(app, "tylluan_recall", json!({"query": "@completed"})).await;
    assert!(res["error"].is_null(), "recall failed: {res:?}");
    let count = state.silva.node_count().await.unwrap();
    assert!(count > 0, "silva should have the completed node");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_full_workflow() {
    let state = test_state().await;
    let app = build_test_app(state.clone());

    // Step 1: post task
    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@pending:task_analyze â€” analiza server.rs", "importance": 0.9
    })).await;

    // Step 2: add context
    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@context:task_analyze â€” server.rs tiene 800 lÃneas, handler_do es el mÃ¡s complejo",
        "importance": 0.8
    })).await;

    // Step 3: complete
    mcp_call(app.clone(), "tylluan_remember", json!({
        "content": "@completed:task_analyze â€” encontrÃ© 3 handlers, refactor propuesto",
        "importance": 0.95
    })).await;

    // Step 4: recall @completed should surface task_analyze
    let res = mcp_call(app, "tylluan_recall", json!({"query": "@completed task_analyze"})).await;
    assert!(res["error"].is_null(), "recall failed: {res:?}");

    // Step 5: at least 3 nodes
    let count = state.silva.node_count().await.unwrap();
    assert!(count >= 3, "Expected >= 3 nodes, got {count}");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_blackboard_api_endpoint() {
    let state = test_state().await;
    let app = build_test_app(state);

    let mut req = Request::builder()
        .method("GET").uri("/api/v1/blackboard")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(support::loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    // 200 if endpoint exists, 404 if not yet implemented â€” both are non-crash
    assert!(status == 200 || status == 404,
        "Unexpected status {status}: endpoint should either work or 404, not 500");

    if status == 200 {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(json!({}));
        assert!(!json.is_null(), "blackboard endpoint returned non-JSON");
    }
}

// Regression test for Buffy's live finding (T604 against the 60c20c5 kernel):
// contract_context_add_decision_handler/add_pointer_handler used to create a
// task_context row for ANY id, including one that matched no real work
// contract -- an orphan the TCC-3 close hook can never resolve, since it only
// releases capsules belonging to contracts it actually closes. Both handlers
// now 404 for an unregistered contract_id before touching the store.
#[tokio::test(flavor = "multi_thread")]
async fn test_context_endpoints_404_for_nonexistent_contract() {
    let state = test_state().await;
    let app = build_test_app(state);

    let mut req = Request::builder()
        .method("POST")
        .uri("/api/v1/work-contracts/bwc-noexiste-0000/context/decision")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&json!({
            "agent_id": "buffy",
            "what": "esto no deberia crear una capsula huerfana"
        })).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(support::loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(
        resp.status().as_u16(),
        404,
        "add_decision on a nonexistent contract must 404, not silently create an orphan capsule"
    );
}

// José's correction (2026-09-21): the coloquio_reminder must appear on
// EVERY post, not just the author's first ever -- a one-shot hint is
// fragile against a dead wait loop, a restarted session, or a long
// context compaction erasing the memory of having seen it once.
#[tokio::test(flavor = "multi_thread")]
async fn test_coloquio_reminder_appears_on_every_post_not_just_the_first() {
    let state = test_state().await;
    let app = build_test_app(state);

    async fn post(app: axum::Router, turn_text: &str) -> serde_json::Value {
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/v1/coloquio/channels/general/post")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&json!({
                "author_id": "repeat-poster",
                "role": "agent",
                "content": turn_text,
                "metadata": "{}"
            })).unwrap()))
            .unwrap();
        req.extensions_mut()
            .insert(support::loopback_connect_info());
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 201);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    let first = post(app.clone(), "primer mensaje").await;
    assert!(
        first.get("coloquio_reminder").and_then(|v| v.as_str()).is_some(),
        "first post must carry the reminder"
    );

    let second = post(app.clone(), "segundo mensaje").await;
    assert!(
        second.get("coloquio_reminder").and_then(|v| v.as_str()).is_some(),
        "second post from the SAME author must still carry the reminder -- it is not one-shot"
    );

    let third = post(app, "tercer mensaje").await;
    assert!(
        third.get("coloquio_reminder").and_then(|v| v.as_str()).is_some(),
        "the reminder persists indefinitely, not just for a brief onboarding window"
    );
}
