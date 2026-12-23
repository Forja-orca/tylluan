//! Shared test harness for kernel HTTP integration tests.
//!
//! One owner for the `HttpState` builder and the `api_v1_routes()` router
//! driver previously duplicated (byte-for-byte except a node-identity temp
//! tag) across `repo_map_endpoint_test.rs`, `audit_latency_endpoint_test.rs`,
//! and `adversarial_http_battery.rs`. Each test binary pulls this in with
//! `mod support;` (a subdirectory is not auto-compiled as its own test
//! target) and the module is compiled once per binary — assertions stay in
//! the test files, only the plumbing lives here.
//!
//! Deliberately NOT in scope for this module: per-file specifics. The
//! battery keeps its production-`build_router` authed variant local (it is
//! the only consumer), and the audit test keeps its DB fixture helpers
//! local. Shared ≠ one-size API.

// `test_counter_next` is consumed only by binaries that create temp files;
// the others compile this module without calling it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

use tylluan_kernel::config::TimeoutsConfig;
use tylluan_kernel::doctor::Doctor;
use tylluan_kernel::memory::coloquio::ColoquioDb;
use tylluan_kernel::memory::mailbox::Mailbox;
use tylluan_kernel::memory::silva::SilvaDB;
use tylluan_kernel::registry::actor::RegistryActor;
use tylluan_kernel::registry::guild_process::GuildRegistry;
use tylluan_kernel::router::matcher::GuildMatcher;
use tylluan_kernel::transport::http::HttpState;
use tylluan_kernel::transport::server::TylluanServer;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Monotonic per-binary counter for unique temp-file names (test binaries
/// run their tests concurrently within one process).
pub fn test_counter_next() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Fully-populated in-memory `HttpState` with every guild in the catalog
/// registered (registry actor spawned, never joined — same as production
/// harness behavior this module replaces).
///
/// `identity_tag` keeps each binary's node-identity temp files distinct
/// (`tylluan_id_<tag>_<n>` under the system temp dir).
/// Default harness variant: dev_mode=true, no auth token (all existing callers).
pub async fn test_state(identity_tag: &str) -> Arc<HttpState> {
    test_state_custom(identity_tag, None, true).await
}

/// Parameterized variant for auth/middleware tests (Fase 1: OAuth gate).
pub async fn test_state_custom(identity_tag: &str, auth_token: Option<String>, dev_mode: bool) -> Arc<HttpState> {
    build_state(identity_tag, auth_token, dev_mode, ":memory:").await
}

/// T-DSH-124: variante con `contract_db` en un fichero propio, para poder
/// forzar un fallo de persistencia (p. ej. dropeando la tabla desde otra
/// conexion) y comprobar que el handler devuelve 500.
pub async fn test_state_with_contract_db(identity_tag: &str, contract_db_path: &str) -> Arc<HttpState> {
    build_state(identity_tag, None, true, contract_db_path).await
}

async fn build_state(identity_tag: &str, auth_token: Option<String>, dev_mode: bool, contract_db_path: &str) -> Arc<HttpState> {
    // T-DSH-2: GuildRegistry persists registry.json into its root on every
    // register()/save(), so rooting it at CWD littered crates/tylluan-kernel/
    // with runtime state that later tests read as if it were config
    // (order-dependent false failures). Root the test registry in a unique
    // temp dir; repo_map keeps its own real cwd below.
    let workspace_root = std::env::temp_dir()
        .join(format!("tylluan_test_reg_{identity_tag}_{}", test_counter_next()));
    std::fs::create_dir_all(&workspace_root).unwrap();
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
    let curriculum = Arc::new(std::sync::Mutex::new(
        tylluan_kernel::curriculum::CurriculumLearner::new_in_memory(1).unwrap(),
    ));
    let doctor = Arc::new(Doctor::new(registry_arc.clone(), silva.clone(), curriculum));
    let matcher = Arc::new(GuildMatcher::new(tylluan_kernel::router::catalog::builtin_catalog()));
    let node_router = tylluan_kernel::memory::agent_nodes::AgentNodeRouter::new(tokio::sync::broadcast::channel(1).0);
    let server = TylluanServer::new(
        registry_arc, matcher.clone(), silva.clone(),
        mailbox.clone(), doctor.clone(), node_router.clone(),
    );
    let (broadcast_tx, _) = tokio::sync::broadcast::channel(10);
    let (download_tx, _) = tokio::sync::broadcast::channel(10);

    let cwd = std::env::current_dir().unwrap_or_default();
    let repo_map = tylluan_kernel::repo_map::RepoMapHandle::ready(tylluan_kernel::repo_map::RepoMap::build(&cwd));

    // Fase 2 (D-15): en tests la credencial de operador es el mismo token
    // maestro que ya lleva el estado; el store de consentimientos es efímero
    // (los tests que necesitan fichero montan su propio `ConsentStore`).
    let oauth_operator = auth_token.clone();

    Arc::new(HttpState {
        agent_cards: Arc::new(
            tylluan_kernel::agent_cards::AgentCardStore::new(
                &std::env::temp_dir()
                    .join(format!("tylluan_agent_cards_test_{}_{}.db", std::process::id(), test_counter_next()))
                    .to_string_lossy(),
            )
            .expect("agent_cards test db"),
        ),
        task_context: Arc::new(tylluan_kernel::memory::task_context::TaskContextStore::in_memory().unwrap()),
        version: "test".to_string(),
        auth_token,
        dev_mode: Some(dev_mode),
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
        agent_rate_limiter: Arc::new(dashmap::DashMap::new()),
        ip_rate_limiter: Arc::new(tylluan_kernel::security::rate_limiter::RateLimiter::new(Some(300))),
        config: tylluan_kernel::config::TylluanConfig::load_cached().unwrap_or_else(|_| {
            Arc::new(RwLock::new(tylluan_kernel::config::TylluanConfig::default()))
        }),
        matcher,
        tunnel_wsl_url: None,
        oauth: Arc::new(tylluan_kernel::transport::http::oauth::OAuthState::new("http://localhost:3030".to_string()).with_dev_mode(dev_mode).with_operator_credential(oauth_operator)),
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
        contract_registry: tylluan_kernel::transport::http::api_v1::api_contracts::ContractRegistry::new(),
        contract_db: Arc::new(tylluan_kernel::transport::http::api_v1::api_contracts::ContractDb::open(contract_db_path).unwrap()),
        peer_db: Arc::new(tylluan_kernel::federation::PeerDb::open(":memory:").unwrap()),
        node_identity: Arc::new(tylluan_link::identity::NodeIdentity::load_or_create(
            &std::env::temp_dir().join(format!("tylluan_id_{}_{}", identity_tag, test_counter_next())),
        ).unwrap()),
        nat_cache: Arc::new(tokio::sync::RwLock::new(None)),
        dht_routing_table: Arc::new(tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("test-node".to_string()))),
        p2p_pool: Arc::new(tokio::sync::Mutex::new(tylluan_link::p2p::P2pSessionPool::new(16, 300))),
        gossip_engine: Arc::new(tokio::sync::RwLock::new(tylluan_link::gossip::GossipEngine::new(
            "test-node".to_string(),
            tylluan_link::gossip::GossipConfig::default(),
        ))),
        capability_registry: Arc::new(std::sync::Mutex::new(tylluan_link::capability::CapabilityRegistry::new(
            std::time::Duration::from_secs(300),
        ))),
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

/// Drive the real `api_v1_routes()` router with the given state (no auth
/// middleware — that lives in the production assembly; the battery's
/// `build_authed_app` handles the authed shape via the real `build_router`).
pub fn build_test_app(state: Arc<HttpState>) -> axum::Router {
    use tylluan_kernel::transport::http::api_v1::api_v1_routes;
    axum::Router::new().merge(api_v1_routes()).with_state(state)
}

/// Par loopback para los tests que ejercitan el router sin transporte real.
/// S04: el bypass de dev_mode solo cubre un par loopback; sin ConnectInfo se deniega.
pub fn loopback_connect_info() -> axum::extract::ConnectInfo<std::net::SocketAddr> {
    axum::extract::ConnectInfo("127.0.0.1:50217".parse().expect("literal valida"))
}

/// Principal de agente autenticado (token vinculado a `who`, rol writer):
/// lo que `bearer_auth_middleware` instala en producción para un token de
/// agente. Los tests que llaman handlers/router sin middleware deben
/// instalarlo con `principal.scope(...)`; sin principal, la ausencia
/// deniega (fail-closed A-01), no es «interno».
pub fn agent_principal(who: &str) -> tylluan_kernel::transport::http::auth::Principal {
    use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};
    Principal {
        role: Some("writer".to_string()),
        auth_kind: Some(AclAuthKind::AgentToken),
        bound_agent_id: Some(who.to_string()),
        principal_key: Some(format!("test:{who}")),
        context: Some(AclContext::HttpAuthenticated { role: "writer".to_string() }),
    }
}

/// Principal operador (token maestro): clase operador sin binding.
pub fn operator_principal() -> tylluan_kernel::transport::http::auth::Principal {
    use tylluan_kernel::transport::http::auth::{AclAuthKind, AclContext, Principal};
    Principal {
        role: Some("admin".to_string()),
        auth_kind: Some(AclAuthKind::MasterToken),
        bound_agent_id: None,
        principal_key: Some("test:operator".to_string()),
        context: Some(AclContext::HttpAuthenticated { role: "admin".to_string() }),
    }
}

/// Configura la ACL como haría el operador en tylluan.toml: rol por
/// defecto para credenciales sin entrada (p. ej. JWT OAuth, D-71) y
/// guilds de ese rol. Sin esto, el JWT cae a guest sin guilds.
pub async fn configure_acl(state: &Arc<HttpState>, default_role: &str, guilds: &[&str]) {
    let mut cfg = state.config.write().await;
    cfg.security.acl.default_role = default_role.to_string();
    cfg.security.acl.roles.insert(
        default_role.to_string(),
        guilds.iter().map(|g| g.to_string()).collect(),
    );
}
