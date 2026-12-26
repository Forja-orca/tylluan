//! # TylluanNexus HTTP Gateway
//!
//! Provides SSE, JSON-RPC (MCP), and Management API (V1).
//! Orchestrates routing using modular sub-routers.

pub mod instance;
pub mod auth;
pub mod oauth;
pub mod pairing;
pub mod panel_session;
pub mod oauth_consent;
pub mod sse;
pub mod api_v1;
pub mod a2a;
pub mod a2a_client;
pub mod mcp_apps;

use axum::{
    Router, Json,
    extract::{State, Query},
    http::{StatusCode, header, HeaderValue, Method},
    middleware,
    response::IntoResponse,
    routing::{get, post, any},
};
use axum::http::header::{CONTENT_TYPE, AUTHORIZATION, HeaderName};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::RwLock;
use tracing::{info, error, warn};
use std::time::Instant;
use dashmap::DashMap;
use tower_http::cors::CorsLayer;

use crate::registry::actor::RegistryHandle;
use crate::doctor::Doctor;

/// Wire format discriminators for encrypted gossip payloads.
/// Body format:
///   0x01 + [sender_node_id (32 ascii bytes)] + [Noise NK ciphertext]
///   0x02 + [sender_node_id (32 ascii bytes)] + [ChaCha20-Poly1305 ciphertext]
///   no prefix (legacy) = plaintext JSON, solo con opt-in
///   `[mesh.gossip] allow_plaintext = true` (H-11, apagado por defecto)
const GOSSIP_DISCR_NOISE: u8 = 0x01;
const GOSSIP_DISCR_CHACHA: u8 = 0x02;
const NODE_ID_BYTES: usize = 32;

/// Decrypt an inbound gossip wire payload.
/// Tries Noise NK (sender_id from prefix → pubkey lookup), then ChaCha20
/// shared_secret. Plaintext (no discriminator) solo se acepta con el
/// opt-in explícito `allow_plaintext` (H-11); por defecto se rechaza.
pub(crate) async fn gossip_decrypt_plaintext(
    data: &[u8],
    shared_secret: &str,
    allow_plaintext: bool,
    identity: &tylluan_link::identity::NodeIdentity,
    routing_table: &tokio::sync::RwLock<tylluan_link::dht::RoutingTable>,
) -> Option<Vec<u8>> {
    if data.is_empty() {
        return None;
    }
    match data[0] {
        GOSSIP_DISCR_NOISE => {
            if data.len() < 1 + NODE_ID_BYTES { return None; }
            let sender_id = std::str::from_utf8(&data[1..1 + NODE_ID_BYTES]).ok()?;
            let ciphertext = &data[1 + NODE_ID_BYTES..];
            let pk = routing_table.read().await
                .all_peers().iter()
                .find(|e| e.node_id == sender_id)
                .and_then(|e| e.ed25519_pubkey.as_deref())
                .map(|s| s.to_string())?;
            tylluan_link::noise::noise_decrypt_payload(ciphertext, identity, &pk).ok()
        }
        GOSSIP_DISCR_CHACHA => {
            if data.len() < 1 + NODE_ID_BYTES { return None; }
            if shared_secret.is_empty() { return None; }
            crate::federation::decrypt_payload(&data[1 + NODE_ID_BYTES..], shared_secret).ok()
        }
        _ => {
            // H-11: sin discriminador = JSON en claro. Solo con opt-in.
            if allow_plaintext {
                Some(data.to_vec())
            } else {
                None
            }
        }
    }
}


/// H-11: ¿es una IP no pública (loopback, privada, link-local, CGNAT,
/// multicast, no especificada, broadcast o reservada/documentación)?
/// Esas direcciones solo se contactan si el par está aprobado/configurado:
/// un par cualquiera no puede anunciar `127.0.0.1:47004` o la LAN interna
/// y convertir el gossip saliente en un SSRF interno.
pub(crate) fn gossip_ip_is_non_public(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                // CGNAT 100.64.0.0/10 y 192.0.0.0/24 (IETF special registry)
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] == 0
                || o[0] >= 240
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.segments()[..2] == [0x2001, 0x0db8] // 2001:db8::/32 documentación
                // IPv4-mapped: juzgar por la IPv4 embebida.
                || v6.to_ipv4_mapped().is_some_and(|v4| {
                    gossip_ip_is_non_public(std::net::IpAddr::V4(v4))
                })
        }
    }
}

/// H-11: valida una dirección anunciada por un par antes de usarla para
/// POST salientes o de insertarla en la tabla de rutas. Dirección pública:
/// permitida (es el diseño del gossip). No pública: solo si la pubkey del
/// par está entre las aprobadas o la dirección exacta está configurada
/// por el operador (seed nodes / URL de un par aprobado).
pub(crate) fn gossip_addr_allowed(
    addr: &str,
    entry_pubkey: Option<&str>,
    approved_pubkeys: &std::collections::HashSet<String>,
    configured_addrs: &std::collections::HashSet<String>,
) -> bool {
    let Ok(sock) = addr.trim().parse::<std::net::SocketAddr>() else {
        return false;
    };
    if sock.port() == 0 {
        return false;
    }
    if !gossip_ip_is_non_public(sock.ip()) {
        return true;
    }
    if entry_pubkey.is_some_and(|pk| !pk.is_empty() && approved_pubkeys.contains(pk)) {
        return true;
    }
    configured_addrs.contains(&sock.to_string())
}

/// B30 (pentest oleada 3): una entrada gossip que anuncia pubkey tiene
/// que demostrar que la posee (firma Ed25519 sobre la entrada). La
/// direccion no publica solo vale si es la configurada por el operador
/// o si la firma es de un par aprobado; copiar la pubkey publica de un
/// par aprobado ya no siembra rutas hacia la LAN interna.
pub(crate) fn gossip_entry_allowed(
    entry: &tylluan_link::gossip::GossipEntry,
    approved_pubkeys: &std::collections::HashSet<String>,
    configured_addrs: &std::collections::HashSet<String>,
) -> bool {
    if !entry.claim_is_authentic() {
        return false;
    }
    let Ok(sock) = entry.addr.trim().parse::<std::net::SocketAddr>() else {
        return false;
    };
    if sock.port() == 0 {
        return false;
    }
    if !gossip_ip_is_non_public(sock.ip()) {
        return true;
    }
    if configured_addrs.contains(&sock.to_string()) {
        return true;
    }
    entry.ed25519_pubkey.as_ref().is_some_and(|pk| {
        approved_pubkeys.contains(&crate::federation::canonical_pubkey(pk))
            && entry.has_valid_possession_proof()
    })
}

/// Conjuntos de confianza para [`gossip_addr_allowed`]: pubkeys de pares
/// aprobados y direcciones configuradas por el operador (seed nodes y
/// host:puerto de la URL / dirección externa de pares aprobados).
pub(crate) fn gossip_trust_sets(
    peers: &[crate::federation::FederationPeer],
    seed_nodes: &[String],
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    let mut pubkeys = std::collections::HashSet::new();
    let mut addrs = std::collections::HashSet::new();
    for seed in seed_nodes {
        if let Ok(sock) = seed.trim().parse::<std::net::SocketAddr>() {
            addrs.insert(sock.to_string());
        }
    }
    for peer in peers.iter().filter(|p| p.approved) {
        if !peer.ed25519_pubkey.is_empty() {
            pubkeys.insert(crate::federation::canonical_pubkey(&peer.ed25519_pubkey));
        }
        if let Ok(sock) = peer.external_address.trim().parse::<std::net::SocketAddr>() {
            addrs.insert(sock.to_string());
        }
        // host:puerto de la URL del par aprobado (sin esquema ni ruta).
        let authority = peer
            .url
            .split("://")
            .nth(1)
            .unwrap_or(&peer.url)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        if let Ok(sock) = authority.parse::<std::net::SocketAddr>() {
            addrs.insert(sock.to_string());
        }
    }
    (pubkeys, addrs)
}

#[cfg(feature = "bundled-dashboard")]
#[derive(rust_embed::Embed)]
#[folder = "../../dashboard/dist/"]
struct DashboardAssets;
use crate::memory::silva::SilvaDB;
use crate::transport::server::TylluanServer;
use rmcp::model::CallToolRequestParams;
pub use tylluan_link::dispatch::DispatchQueue;
use tylluan_link::p2p::{P2pSessionPool, P2pHandlerFn, start_p2p_listener_noise};

/// Cached snapshot of guild statuses: (last-refreshed-at, statuses).
type GuildStatusCache = Arc<std::sync::Mutex<Option<(Instant, Vec<crate::registry::guild_process::GuildStatus>)>>>;

/// Shared application state for all HTTP handlers.
pub struct HttpState {
    pub version: String,
    pub auth_token: Option<String>,
    pub dev_mode: Option<bool>,
    pub server: Option<Arc<RwLock<TylluanServer>>>,
    pub registry: RegistryHandle,
    pub doctor: Arc<Doctor>,
    pub silva: Arc<SilvaDB>,
    pub mailbox: Arc<crate::memory::mailbox::Mailbox>,
    pub coloquio: Arc<crate::memory::coloquio::ColoquioDb>,
    pub matcher: Arc<crate::router::matcher::GuildMatcher>,
    pub start_time: std::time::Instant,
    pub broadcast_tx: tokio::sync::broadcast::Sender<serde_json::Value>,
    pub download_progress_tx: tokio::sync::broadcast::Sender<crate::maintenance::DownloadProgress>,
    pub sessions: Arc<RwLock<HashMap<String, McpSession>>>,
    pub guild_status_cache: GuildStatusCache,
    pub agent_rate_limiter: Arc<dashmap::DashMap<String, (u32, Instant)>>,
    /// Per-IP rate limiting, independent of the client-controlled `X-Agent-Id`
    /// header/query param used by `agent_rate_limiter`. A caller can omit or
    /// rotate agent_id to fully evade the per-agent limiter; this catches
    /// that bypass at the connection level instead.
    pub ip_rate_limiter: Arc<crate::security::rate_limiter::RateLimiter>,
    pub config: Arc<RwLock<crate::config::TylluanConfig>>,
    pub tunnel_wsl_url: Option<String>,
    pub oauth: std::sync::Arc<oauth::OAuthState>,
    pub metrics_ring: Arc<tokio::sync::RwLock<crate::metrics_ring::MetricsRingBuffer>>,
    pub jobs: Arc<crate::memory::jobs::JobQueue>,
    pub cancel_token: tokio_util::sync::CancellationToken,
    pub node_router: Arc<crate::memory::agent_nodes::AgentNodeRouter>,
    pub journal: Arc<crate::transport::http::api_v1::api_journal::JournalDb>,
    pub agent_registry: crate::transport::http::api_v1::api_agents::AgentRegistry,
    /// RUNTIME-CARDS: cards de agente + sesiones acumuladas + puestos del flujo.
    pub agent_cards: Arc<crate::agent_cards::AgentCardStore>,
    pub contract_registry: crate::transport::http::api_v1::api_contracts::ContractRegistry,
    pub contract_db: Arc<crate::transport::http::api_v1::api_contracts::ContractDb>,
    pub task_context: Arc<crate::memory::task_context::TaskContextStore>,
    pub peer_db: Arc<crate::federation::PeerDb>,
    pub health_ready: Arc<AtomicBool>,
    pub node_identity: Arc<tylluan_link::identity::NodeIdentity>,
    pub nat_cache: Arc<tokio::sync::RwLock<Option<tylluan_link::nat::ExternalAddr>>>,
    pub dht_routing_table: Arc<tokio::sync::RwLock<tylluan_link::dht::RoutingTable>>,
    pub gossip_engine: Arc<tokio::sync::RwLock<tylluan_link::gossip::GossipEngine>>,
    pub capability_registry: Arc<std::sync::Mutex<tylluan_link::capability::CapabilityRegistry>>,
    pub dispatch_router: Arc<std::sync::Mutex<tylluan_link::dispatch::DispatchRouter>>,
    pub dispatch_queue: Arc<std::sync::Mutex<DispatchQueue>>,
    pub p2p_pool: Arc<tokio::sync::Mutex<P2pSessionPool>>,
    pub repo_map: Arc<crate::repo_map::RepoMapHandle>,
    pub a2a_task_manager: Arc<a2a::A2aTaskManager>,
    /// A2A outbound: configured external agents (persisted in SilvaDB) and the
    /// HTTP client used to reach them. F2 — see crates/tylluan-kernel/src/transport/http/a2a_client.rs
    pub a2a_agents: Arc<a2a_client::A2aAgentStore>,
    pub a2a_client: Arc<a2a_client::A2aClient>,
    /// M19-P5: Declarative agent contract loaded from `.tylluan/agents.toml`.
    /// Empty contract when the file doesn't exist (fully optional feature).
    /// Used as a third-tier role resolution source after explicit token mappings
    /// and static ACL config — never overrides an already-resolved role.
    pub agents_contract: Arc<crate::security::agents_contract::AgentsContract>,
    /// Oleada 2 bloque 1: sesiones del panel (cookie HttpOnly,
    /// store rusqlite propio, revocables). Default en memoria en
    /// tests; en produccion fichero en el directorio de datos.
    pub panel_sessions: panel_session::SqliteSessionStore,
    /// Emparejamiento del panel por codigo de un solo uso (clase A).
    /// Inactivo hasta `pairing::arm_if_applicable`; `Default` en tests.
    pub pairing: pairing::PairingState,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct McpSession {
    pub id: String,
    pub client_name: String,
    pub agent_id: Option<String>,
    #[serde(skip, default = "Instant::now")]
    pub created_at: Instant,
    #[serde(skip, default = "Instant::now")]
    pub last_active: Instant,
    pub tool_count: u64,
    pub last_intent: Option<String>,
    pub last_guild: Option<String>,
    #[serde(default)]
    pub mcp_apps: bool,
    #[serde(default)]
    pub created_unix: u64,
    #[serde(default)]
    pub last_active_unix: u64,
}

/// C-03 (pentest DOS): tope de sesiones MCP/SSE en memoria. La clave la
/// elige el cliente; sin tope cabían miles por IP dentro de la ventana de
/// caducidad y cada heartbeat las persistía todas en SQLite.
pub const MAX_SESSIONS: usize = 1024;
/// C-03: longitud máxima de session_id/client_name/agent_id guardados.
pub const MAX_SESSION_KEY_BYTES: usize = 128;

/// Upsert a session: insert if new, update client_name/agent_id/last_active if existing.
/// Consolidates 3 formerly-duplicated upsert sites (api_v1.rs ×2, sse.rs).
/// C-03: claves acotadas a 128 bytes y mapa acotado a `MAX_SESSIONS`
/// (poda de inactivas >600 s y, si aún está lleno, desalojo de la menos
/// recientemente activa).
pub async fn create_or_update_session(
    sessions: &Arc<tokio::sync::RwLock<std::collections::HashMap<String, McpSession>>>,
    key: &str,
    client_name: &str,
    agent_id: Option<&str>,
) {
    let key_owned = crate::security::limits::bounded_key(key, MAX_SESSION_KEY_BYTES);
    let key = key_owned.as_str();
    let client_name = crate::security::limits::truncate_bytes(client_name, MAX_SESSION_KEY_BYTES);
    let agent_id = agent_id.map(|s| crate::security::limits::truncate_bytes(s, MAX_SESSION_KEY_BYTES));
    let mut guard = sessions.write().await;
    let now = Instant::now();
    if !guard.contains_key(key) && guard.len() >= MAX_SESSIONS {
        guard.retain(|_, s| now.duration_since(s.last_active) <= std::time::Duration::from_secs(600));
        if guard.len() >= MAX_SESSIONS
            && let Some(oldest) = guard.iter().min_by_key(|(_, s)| s.last_active).map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let entry = guard.entry(key.to_string()).or_insert_with(|| McpSession {
        id: key.to_string(),
        client_name: client_name.to_string(),
        agent_id: agent_id.map(|s| s.to_string()),
        created_at: now,
        last_active: now,
        created_unix: now_unix,
        last_active_unix: now_unix,
        tool_count: 0,
        last_intent: None,
        last_guild: None,
        mcp_apps: false,
    });
    entry.last_active = now;
    entry.last_active_unix = now_unix;
    entry.client_name = client_name.to_string();
    entry.agent_id = agent_id.map(|s| s.to_string());
}

// --- Shared Payloads ---

#[derive(Deserialize)]
pub struct EdgePayload {
    pub source: String,
    pub target: String,
    pub edge_type: String,
    #[serde(default = "default_metadata")]
    pub metadata: String,
    pub weight: Option<f64>,
}
fn default_metadata() -> String { "{}".to_string() }

#[derive(Deserialize)]
pub struct CreateNodePayload {
    pub content: String,
    #[serde(default = "default_node_type")]
    pub node_type: String,
    #[serde(default = "default_metadata")]
    pub metadata: String,
    pub weight: Option<f64>,
}
fn default_node_type() -> String { "entity".to_string() }

#[derive(Deserialize)]
pub struct EdgeSearchQuery {
    pub query: String,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct EdgeSearchResult {
    pub source: String,
    pub target: String,
    pub edge_type: String,
    pub weight: f64,
    pub similarity: f64,
}

#[derive(Deserialize)]
pub struct SilvaQueryParams {
    pub limit: Option<usize>,
    pub min_weight: Option<f64>,
    pub node_type: Option<String>,
    pub cluster: Option<bool>,
}

#[derive(Deserialize, Default)]
pub struct SilvaRecentQuery {
    pub limit: Option<usize>,
}

#[derive(Deserialize, Default)]
pub struct MemorySearchQuery {
    pub q: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Deserialize, Default)]
pub struct DoIntentQuery {
    pub intent: Option<String>,
    pub context: Option<String>,
    pub agent_id: Option<String>,
    pub tool: Option<String>,
    pub query: Option<String>,
    pub guild: Option<String>,
}

#[derive(Deserialize)]
pub struct GuildRequest { pub name: String }

#[derive(Deserialize)]
pub struct GuildRegisterRequest {
    pub name: String,
    pub module_path: String,
    pub always_on: Option<bool>,
    pub timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
pub struct SaveConfigRequest { pub content: String }

#[derive(Deserialize)]
pub struct BashExecuteRequest { pub command: String }

#[derive(Deserialize)]
pub struct ExportQuery {
    #[serde(default = "default_export_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}
fn default_export_limit() -> usize { 5000 }

// --- Initialization ---

/// D-46: espera la señal que termina el proceso.
///
/// Se extrae de `main` para poder testear que un fallo del HTTP **termina** la
/// espera. Antes, si el bind fallaba, la tarea HTTP logueaba el error y moría,
/// pero `main` seguía vivo esperando en stdio (o en Ctrl+C) sin puerto: un
/// lanzador que espera la salida se colgaba.
///
/// Devuelve `Some(error)` si el HTTP falló (o terminó sin resultado); `None`
/// si la parada fue por stdio, Ctrl+C o cancelación normal.
pub async fn wait_for_shutdown(
    stdio: Option<tokio::task::JoinHandle<()>>,
    http_status: &mut tokio::sync::watch::Receiver<Option<String>>,
    cancel: &tokio_util::sync::CancellationToken,
    http_enabled: bool,
) -> Option<String> {
    let has_stdio = stdio.is_some();
    let stdio_done = async move {
        match stdio {
            Some(handle) => {
                let _ = handle.await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    let ctrl_c = async move {
        if has_stdio {
            std::future::pending::<()>().await;
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    let http_failure = async {
        if !http_enabled {
            std::future::pending::<()>().await;
        }
        loop {
            if let Some(error) = http_status.borrow().clone() {
                break Some(error);
            }
            if http_status.changed().await.is_err() {
                // La tarea HTTP desapareció sin publicar resultado (panic).
                break Some("HTTP task ended without a result".to_string());
            }
        }
    };

    let mut http_failure_result = None;
    tokio::select! {
        _ = stdio_done => {}
        _ = ctrl_c => {}
        failure = http_failure => { http_failure_result = failure; }
        _ = cancel.cancelled() => {}
    }

    http_failure_result.or_else(|| http_status.borrow().clone())
}

/// D-38: bindea el puerto configurado, reintentando mientras esté ocupado.
/// Nunca cae a otro puerto: al agotar `retry_secs`, devuelve un error claro.
async fn bind_http_listener(
    host: &str,
    port: u16,
    retry_secs: u64,
) -> std::io::Result<tokio::net::TcpListener> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(retry_secs);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match tokio::net::TcpListener::bind((host, port)).await {
            Ok(listener) => {
                if attempt > 1 {
                    info!("🔌 Puerto {} libre tras {} intentos", port, attempt);
                }
                return Ok(listener);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        format!(
                            "puerto {host}:{port} ocupado tras {attempt} intentos ({retry_secs}s): {e}. \
                             No arranco en otro puerto (D-38). Cierra el proceso que lo ocupa o cambia \
                             [nexus].port / sube [nexus].port_retry_secs."
                        ),
                    ));
                }
                warn!(
                    "🔌 bind {host}:{port} intento {attempt}: {e}; reintento en 500 ms ({:.1}s restantes)",
                    remaining.as_secs_f64()
                );
                tokio::time::sleep(std::time::Duration::from_millis(500).min(remaining)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

const AUTOLINK_COOLDOWN_SECS: u64 = 6 * 3600;

fn autolink_cooldown_path(port: u16) -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("TYLLUAN_DATA_DIR") {
        return std::path::PathBuf::from(dir).join("autolink_last_run");
    }
    let dir = if port == 47004 {
        "./data".to_string()
    } else {
        format!("./data-port-{port}")
    };
    std::path::PathBuf::from(dir).join("autolink_last_run")
}

fn autolink_should_run(last_run_secs: Option<u64>, now_secs: u64, cooldown_secs: u64) -> bool {
    match last_run_secs {
        Some(last) => now_secs.saturating_sub(last) >= cooldown_secs,
        None => true,
    }
}

fn read_autolink_last_run(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn write_autolink_last_run(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Err(e) = std::fs::write(path, now.to_string()) {
        warn!("⚠️ No pude escribir {}: {e}", path.display());
    }
}

/// H-17: peticion de shutdown al kernel anterior. La ruta
/// `/api/v1/admin/shutdown` es clase Operador, asi que sin el token maestro
/// por cabecera el mecanismo era funcionalidad muerta (401 siempre). Solo se
/// envia a `127.0.0.1` y solo cuando el PID del DATA_DIR confirma que el
/// kernel anterior sigue vivo (`shutdown_target`).
fn previous_kernel_shutdown_request(
    client: &reqwest::Client,
    old_port: u16,
    master_token: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut req = client
        .post(format!("http://127.0.0.1:{old_port}/api/v1/admin/shutdown"))
        .header("host", "127.0.0.1");
    if let Some(token) = master_token.filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }
    req
}

/// H-13: puede esta peticion ver `/health?verbose=true`? Solo un peer
/// loopback (el socket TCP, no una cabecera) o quien presenta el token
/// maestro por cabecera. Sin ConnectInfo el peer es desconocido y se trata
/// como no-loopback (fail-closed, igual que `auth::peer_is_loopback`).
pub fn health_verbose_allowed(
    peer_loopback: bool,
    host_allowed: bool,
    bearer: Option<&str>,
    master_token: Option<&str>,
) -> bool {
    // A-18: peer loopback NO basta — en DNS rebinding el peer TCP es la
    // propia máquina y el Host es el dominio atacante. Hace falta además
    // un Host permitido (loopback/configurado/allowed_hosts), o el token
    // maestro por cabecera.
    (peer_loopback && host_allowed)
        || match (bearer, master_token) {
            (Some(b), Some(m)) if !m.is_empty() => {
                crate::security::guard::ExecutionGuard::secure_compare(b, m)
            }
            _ => false,
        }
}

/// C-04 (pentest DOS): tope de conexiones HTTP simultáneas. Sin él, un
/// slowloris (conexiones mudas o goteando cabeceras) acumulaba sockets y
/// tareas sin límite: `axum::serve` no configura ni timeout de cabeceras
/// ni concurrencia. El listener P2P Noise ya tenía este patrón (64).
pub const MAX_HTTP_CONNECTIONS: usize = 256;

/// Accept loop propio sobre hyper (C-04): `header_read_timeout` contra
/// slowloris, buffer de cabeceras acotado, streams HTTP/2 acotados y
/// semáforo de conexiones (la que sobra se cierra al aceptar, no se
/// encola). Inserta `ConnectInfo` igual que
/// `into_make_service_with_connect_info`. Al cancelar `shutdown` deja de
/// aceptar y da 5 s a las conexiones vivas antes de abortarlas (un SSE
/// eterno no puede colgar el apagado).
async fn serve_hardened(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: tokio_util::sync::CancellationToken,
    header_read_timeout: std::time::Duration,
    max_connections: usize,
) -> std::io::Result<()> {
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto::Builder;
    use hyper_util::service::TowerToHyperService;
    use tower::ServiceExt as _;

    let semaphore = Arc::new(tokio::sync::Semaphore::new(max_connections.max(1)));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            accepted = listener.accept() => {
                let (stream, addr) = match accepted {
                    Ok(v) => v,
                    Err(e) => {
                        warn!("HTTP accept error: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                    warn!("HTTP connection from {addr} rejected: {max_connections} connections already open");
                    drop(stream);
                    continue;
                };
                let app = app.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let svc = tower::service_fn(move |req: axum::http::Request<hyper::body::Incoming>| {
                        let app = app.clone();
                        async move {
                            let (mut parts, body) = req.into_parts();
                            parts.extensions.insert(axum::extract::ConnectInfo(addr));
                            let req = axum::http::Request::from_parts(parts, axum::body::Body::new(body));
                            app.oneshot(req).await
                        }
                    });
                    let mut builder = Builder::new(TokioExecutor::new());
                    builder.http1()
                        // hyper exige un timer instalado para poder
                        // aplicar header_read_timeout; sin él panica en
                        // cada conexión (C-04).
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(header_read_timeout)
                        .max_buf_size(128 * 1024);
                    builder.http2()
                        .enable_connect_protocol()
                        .max_concurrent_streams(64u32);
                    if let Err(e) = builder
                        .serve_connection_with_upgrades(TokioIo::new(stream), TowerToHyperService::new(svc))
                        .await
                    {
                        tracing::debug!("HTTP connection from {addr} ended: {e}");
                    }
                });
            }
        }
        // Recoger tareas terminadas para que el JoinSet no crezca.
        while connections.try_join_next().is_some() {}
    }
    // Parada ordenada con gracia acotada.
    let drain = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(std::time::Duration::from_secs(5), drain).await.is_err() {
        connections.abort_all();
    }
    Ok(())
}

pub async fn start_http_server(
    host: &str,
    port: u16,
    port_retry_secs: u64,
    state: Arc<HttpState>,
    bound_tx: Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // T-DSH-125: token para la parada ordenada del HTTP (se clona antes de mover
    // `state` a build_router).
    let shutdown_token = state.cancel_token.clone();
    // H-17: credencial para el shutdown del kernel anterior (clase Operador).
    let master_token = state.auth_token.clone();
    let pairing_state = state.clone();
    let app = build_router(state);
    
    // D-94: `active_port.json` belongs to the instance DATA_DIR (same root as
    // the PID file), never to `./data` of whatever the cwd happens to be.
    let instance_dir = instance::data_dir(port);
    let active_port_file = instance::active_port_path(&instance_dir);
    let old_port = instance::read_active_port(&active_port_file);
    let previous_kernel_alive = instance::read_pid(&instance_dir.join(instance::PID_FILE))
        .map(instance::process_is_kernel_alive)
        .unwrap_or(false);

    // D-38: si hay un kernel anterior, pedirle el shutdown ANTES de bindear.
    // D-94: solo si ese kernel esta VIVO (PID del DATA_DIR) y su puerto no es el
    // nuestro. Antes bastaba con que el puerto cayera en `port..=port+100`, asi
    // que un fichero obsoleto apuntando a nuestro propio puerto nos pedia el
    // shutdown a nosotros mismos en cuanto el listener existia (B-31).
    if let Some(op) = instance::shutdown_target(old_port, port, previous_kernel_alive) {
        info!("🔌 Pidiendo shutdown al kernel anterior en :{} (active_port.json)...", op);
        // C-05: sin redirecciones con el token maestro (loopback).
        let client = crate::security::limits::outbound_client(std::time::Duration::from_secs(3));
        match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            previous_kernel_shutdown_request(&client, op, master_token.as_deref()).send(),
        ).await {
            Ok(Ok(resp)) => info!("🔌 Shutdown :{} -> HTTP {}", op, resp.status()),
            Ok(Err(e)) => warn!("🔌 No pude contactar el kernel anterior en :{}: {e}", op),
            Err(_) => warn!("🔌 Timeout esperando el shutdown del kernel anterior en :{}", op),
        }
    }

    let listener = bind_http_listener(host, port, port_retry_secs).await?;

    let bound_addr = listener.local_addr()?;
    let bound_port = bound_addr.port();
    info!("\u{1F680} TylluanNexus HTTP Gateway listening on {}", bound_addr);
    
    // D230 v3 (T4802): se captura AQUI, con el puerto ya bound (puede no ser el
    // configurado si hubo retry). Es la fuente que no falla por contencion del lock
    // de config y la que impide que un guild caiga a 47004 (H-HER-D-05).
    crate::config::set_kernel_base_runtime(crate::config::kernel_base_url(host, bound_port));
    // D-94: the instance DATA_DIR is the single place where the port is recorded.
    match instance::write_active_port(&active_port_file, bound_port) {
        Ok(()) => info!(
            "Written active port {} to {}",
            bound_port,
            active_port_file.display()
        ),
        Err(e) => error!("Failed to write {}: {e}", active_port_file.display()),
    }

    // D-39: el puerto ya está bound; despertar al constructor del repo map.
    // Se hace aquí (no antes) para que un fallo de bind no deje un mapa
    // construido sin servidor que lo use.
    if let Some(tx) = bound_tx {
        let _ = tx.send(());
    }

    // Emparejamiento del panel: con el kernel cerrado (dev_mode=false + token
    // maestro + panel_session) imprime el codigo en la consola visible. El
    // puerto ya esta abierto, asi que el panel puede canjearlo ya.
    pairing::arm_if_applicable(&pairing_state, bound_port, shutdown_token.clone()).await;

    // T-DSH-125 (AUD-02): parada ordenada del HTTP — deja de aceptar conexiones
    // en cuanto se cancela el token de apagado, en vez de seguir aceptando hasta
    // que el proceso muere. El token lo cancela POST /api/v1/admin/shutdown y el
    // camino de apagado de main.rs.
    serve_hardened(
        listener,
        app,
        shutdown_token,
        std::time::Duration::from_secs(10),
        MAX_HTTP_CONNECTIONS,
    )
    .await?;
    Ok(())
}


/// Compatibility entry point \u{2014} called by main.rs.
/// Constructs the full HttpState (broadcast channels, heartbeat, metrics broadcaster)
/// then delegates to the modular start_http_server.
#[allow(clippy::too_many_arguments)] // one-shot startup wiring called from a single site in main.rs
pub async fn start_http_server_with_download(
    host: &str,
    port: u16,
    port_retry_secs: u64,
    auth_token: Option<String>,
    dev_mode: bool,
    server: Option<Arc<tokio::sync::RwLock<TylluanServer>>>,
    registry_handle: crate::registry::actor::RegistryHandle,
    download_tx: tokio::sync::broadcast::Sender<crate::maintenance::DownloadProgress>,
    tunnel_wsl_url: Option<String>,
    coloquio: Arc<crate::memory::coloquio::ColoquioDb>,
    jobs: Arc<crate::memory::jobs::JobQueue>,
    cancel_token: tokio_util::sync::CancellationToken,
    health_ready: Arc<AtomicBool>,
    node_identity: Arc<tylluan_link::identity::NodeIdentity>,
) -> anyhow::Result<()> {
    use tokio::sync::broadcast;

    let (broadcast_tx, _rx) = broadcast::channel(100);

    let (silva, doctor, mailbox, matcher) = if let Some(s) = &server {
        let s_read = s.read().await;
        (s_read.silva(), s_read.doctor(), s_read.mailbox.clone(), s_read.matcher.clone())
    } else {
        return Err(anyhow::anyhow!(
            "Cannot initialize HTTP Gateway: Sovereign Server is not available"
        ));
    };

    // Normalize 127.0.0.1 \u{2192} localhost so OAuth issuer matches what clients type
    let canonical_host = if host == "127.0.0.1" || host == "0.0.0.0" { "localhost" } else { host };
    let base_url = format!("http://{canonical_host}:{port}");
    // ─── Metrics Ring Buffer ─────────────────────────────────────────────────
    let metrics_ring = Arc::new(RwLock::new(crate::metrics_ring::MetricsRingBuffer::new()));

    // Read gossip config from TOML (not hardcoded) for engine init
    let mesh_gossip_kernel = {
        let config_lock = crate::config::TylluanConfig::load_cached()
            .unwrap_or_else(|_| Arc::new(RwLock::new(crate::config::TylluanConfig::default())));
        config_lock.read().await.mesh.gossip.clone()
    };
    let gossip_cfg = tylluan_link::gossip::GossipConfig {
        enabled: mesh_gossip_kernel.enabled,
        interval_secs: mesh_gossip_kernel.interval_secs,
        fanout: mesh_gossip_kernel.fanout,
        max_peer_cursors: mesh_gossip_kernel.max_peer_cursors,
        max_entries: mesh_gossip_kernel.max_entries,
    };

let capability_registry: Arc<std::sync::Mutex<tylluan_link::capability::CapabilityRegistry>> =
        Arc::new(std::sync::Mutex::new(
            tylluan_link::capability::CapabilityRegistry::new(std::time::Duration::from_secs(300))
        ));
    let dispatch_router: Arc<std::sync::Mutex<tylluan_link::dispatch::DispatchRouter>> =
        Arc::new(std::sync::Mutex::new(
            tylluan_link::dispatch::DispatchRouter::new(
                capability_registry.clone(),
                std::time::Duration::from_secs(60),
            )
        ));

    let p2p_pool = Arc::new(tokio::sync::Mutex::new(P2pSessionPool::new(16, 300)));

    // D-39: el mapa NO se construye aquí. Antes bloqueaba el bind del HTTP
    // (946 s medidos con el árbol real en el log del 23-oct) y el kernel no
    // aceptaba conexiones hasta terminar. Ahora se publica el estado
    // `building` y la tarea de fondo lo construye cuando el puerto ya está
    // abierto (ver el spawn antes de `start_http_server`).
    let repo_map = crate::repo_map::RepoMapHandle::building();

    let a2a_task_manager = Arc::new(a2a::A2aTaskManager::new(silva.clone()));
    let a2a_agents = Arc::new(a2a_client::A2aAgentStore::new(silva.clone()));
    let a2a_client = Arc::new(
        a2a_client::A2aClient::new().expect("a2a http client init failed")
    );

    // M19-P5: Load declarative agent contract from .tylluan/agents.toml
    // Use find_workspace_root() (walks up from CWD searching for tylluan.toml)
    // instead of current_dir() — otherwise the contract loads silently empty
    // when the kernel process runs from a subdirectory (e.g. crates/tylluan-kernel
    // via tylluan-mcp.bat). Found during 2026-07-26 dogfooding.
    let workspace_root = find_workspace_root();
    let agents_contract = Arc::new(
        crate::security::agents_contract::AgentsContract::load(&workspace_root)
    );
    // Clone kept for the BWC-3 subscriber: the Arc below is moved into
    // HttpState, but the subscriber (spawned after server init) needs it too.
    let dispatch_contract = Arc::clone(&agents_contract);

    // Fase 2 (D-15): el consentimiento compara la credencial del operador
    // (token maestro) y persiste los consentimientos en el mismo directorio
    // de datos que el secreto JWT. La credencial NO se guarda: solo se
    // compara en memoria (ver `docs/internal/PLAN_oauth_f2_*`).
    // A-12: consentimiento recordado solo con opt-in de config.
    let oauth_remembered = crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|g| g.nexus.oauth_remembered_consent))
        .unwrap_or(false);
    if oauth_remembered {
        tracing::warn!("⚠️ [A-12] oauth_remembered_consent=true: un consentimiento recordado emitira codes sin credencial del operador (client_id+redirect conocidos bastan). Riesgo aceptado por config.");
    }
    let oauth_operator = auth_token.clone();
    // Oleada 4-D: poda/tope de codes OAuth desde config del operador.
    let (oauth_codes_max, oauth_code_ttl_secs) = crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok().map(|g| (
            g.security.oauth_codes_max,
            g.security.oauth_code_ttl_secs.clamp(10, 600),
        )))
        .unwrap_or((128, 60));
    let oauth_data_dir = std::path::PathBuf::from(
        std::env::var("TYLLUAN_DATA_DIR").unwrap_or_else(|_| "data".to_string()),
    );

    // Oleada 2 bloque 1: store de sesiones del panel en el directorio
    // de datos. Si el fichero no abre, se degrada a memoria con aviso:
    // el login sigue en este proceso y el bearer nunca depende de ello.
    let panel_absolute_ttl = crate::config::TylluanConfig::load_cached()
        .ok()
        .and_then(|c| c.try_read().ok()
            .map(|g| g.security.panel_session.absolute_ttl_hours_clamped()))
        .unwrap_or(Some(168));
    let panel_sessions = match panel_session::SqliteSessionStore::open(
        &crate::config::data_file("panel_sessions.db"),
    ) {
        Ok(store) => store.with_absolute_ttl_hours(panel_absolute_ttl),
        Err(e) => {
            warn!("panel session: no pude abrir panel_sessions.db ({e}); sesiones solo en memoria de este proceso");
            panel_session::SqliteSessionStore::default()
                .with_absolute_ttl_hours(panel_absolute_ttl)
        }
    };

    let state = Arc::new(HttpState {
        version: env!("CARGO_PKG_VERSION").to_string(),
        auth_token,
        dev_mode: Some(dev_mode),
        start_time: std::time::Instant::now(),
        server: server.clone(),
        registry: registry_handle.clone(),
        silva: silva.clone(),
        doctor,
        mailbox,
        coloquio,
        matcher,
        broadcast_tx: broadcast_tx.clone(),
        download_progress_tx: download_tx,
        sessions: Arc::new(RwLock::new({
            // D5009b (H-HER-H-01): `load_sessions` hace `blocking_lock()` sobre la conexión
            // SQLite compartida; si otro task del arranque la tiene, el arranque se queda ahí
            // (hueco de 88-95 s medido). Un `timeout` NO lo arregla: `spawn_blocking` no es
            // cancelable y la tarea quedaría huérfana compitiendo por la conexión. La variante
            // `load_sessions_if_free` no espera NUNCA (un intento de candado), y las sesiones
            // MCP son una caché de 24 h: mejor arrancar sin ellas que no abrir el puerto.
            // Reintentos cortos (3 x 250 ms): con 30 s el gateway tardaba 30 s en
            // escuchar tras un cierre brusco (medido en la instancia de produccion
            // 2026-12-15), justo lo contrario de lo que este comentario promete.
            let mut s = match silva.load_sessions_if_free_with_retry(3, std::time::Duration::from_millis(250)).await {
                Ok(s) => s,
                Err(e) => {
                    // D7: visible en /health (sesiones=degradadas, readiness
                    // degradado), no solo en el log.
                    marcar_sesiones_degradadas(true);
                    warn!("🌲 SilvaDB: {e}; arranco sin las sesiones persistidas (visible en /health como sesiones=degradadas)");
                    Default::default()
                }
            };
            let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
            // Keep sessions for 24 hours of inactivity (sovereign persistence)
            s.retain(|_, sess| now_unix - sess.last_active_unix < 86400);
            info!("\u{1F332} SilvaDB: Sessions restored: {}", s.len());
            s
        })),
        guild_status_cache: Arc::new(std::sync::Mutex::new(None)),
        agent_rate_limiter: Arc::new(DashMap::new()),
        // Higher ceiling than the per-agent limiter (60/min): a single IP can
        // legitimately host several agents plus the dashboard's own polling.
        // This is a defense-in-depth backstop against agent_id bypass, not
        // the primary limiter.
        ip_rate_limiter: Arc::new(crate::security::rate_limiter::RateLimiter::new(Some(300))),
        config: crate::config::TylluanConfig::load_cached().unwrap_or_else(|_| Arc::new(RwLock::new(crate::config::TylluanConfig::default()))),
        tunnel_wsl_url,
        oauth: std::sync::Arc::new(
            oauth::OAuthState::new(base_url)
                .with_dev_mode(dev_mode)
                .with_persisted_secret(&oauth_data_dir)
                .with_operator_credential(oauth_operator)
                .with_remembered_consent(oauth_remembered)
                .with_codes_limits(oauth_codes_max, oauth_code_ttl_secs)
                .with_consent_dir(&oauth_data_dir),
        ),
        metrics_ring: metrics_ring.clone(),
        jobs: jobs.clone(),
        cancel_token,
        node_router: crate::memory::agent_nodes::AgentNodeRouter::new(broadcast_tx.clone()),
        journal: Arc::new(
            crate::transport::http::api_v1::api_journal::JournalDb::open(
                &crate::config::data_file("journal.db").to_string_lossy(),
            )
                .expect("journal.db init failed")
        ),
        agent_registry: crate::transport::http::api_v1::api_agents::AgentRegistry::new(7200),
        agent_cards: Arc::new(
            crate::agent_cards::AgentCardStore::new_with_options(
                &crate::config::data_file("agent_cards.db").to_string_lossy(),
                crate::config::TylluanConfig::workflows_or_default().seed_builtins,
                crate::config::TylluanConfig::workflows_or_default().strict_separation_same_agent,
            )
                .expect("agent_cards.db init failed"),
        ),
        contract_registry: crate::transport::http::api_v1::api_contracts::ContractRegistry::new(),
        contract_db: Arc::new(
            crate::transport::http::api_v1::api_contracts::ContractDb::open(
                &crate::config::data_file("contracts.db").to_string_lossy(),
            )
                .expect("contracts.db init failed")
        ),
        task_context: Arc::new(
            crate::memory::task_context::TaskContextStore::open(
                &crate::memory::task_context::task_context_db_path().to_string_lossy()
            ).expect("task_context.db init failed")
        ),
        peer_db: Arc::new(
            crate::federation::PeerDb::open(
                &crate::config::data_file("peers.db").to_string_lossy(),
            )
                .expect("peers.db init failed")
        ),
        health_ready,
        node_identity: node_identity.clone(),
        nat_cache: Arc::new(tokio::sync::RwLock::new(None)),
        dht_routing_table: Arc::new(tokio::sync::RwLock::new(
            tylluan_link::dht::RoutingTable::new(
                node_identity.node_id().to_string()
            )
        )),
        capability_registry,
        dispatch_router,
        dispatch_queue: Arc::new(std::sync::Mutex::new(DispatchQueue::new(1000))),
        p2p_pool: p2p_pool.clone(),
        repo_map,
        a2a_task_manager: a2a_task_manager.clone(),
        a2a_agents: a2a_agents.clone(),
        a2a_client: a2a_client.clone(),
        gossip_engine: Arc::new(tokio::sync::RwLock::new(
            tylluan_link::gossip::GossipEngine::new(
                node_identity.node_id().to_string(),
                gossip_cfg.clone(),
            )
        )),
        agents_contract,
        panel_sessions,
        pairing: Default::default(),
    });

    // T-DSH-152: enlazar el registro de sesiones de agente con SilvaDB y
    // recargar las sesiones persistidas (sobreviven al reinicio del kernel).
    state.agent_registry.set_silva(silva.clone());
    // U-KERNEL-COLGADO-R3 (a, lote 51): rehidratacion ACOTADA en sitio. Antes:
    // rehydrate().await esperaba sin tope el candado unico de silva (hueco de
    // 88-95 s, D5009b). Ahora: patron if_free_with_retry con reintentos acotados
    // (max ~120 s) — acota el hueco SIN moverla tras el bind, porque moverla
    // rompia 3 tests de agent_session_persistence (401s: las sesiones no cargaban
    // cuando los tests posteaban; detectado en la tanda del 15-dic).
    match state.agent_registry.rehydrate_if_free_with_retry(
        api_v1::api_agents::REHYDRATE_REINTENTOS,
        std::time::Duration::from_millis(api_v1::api_agents::REHYDRATE_ESPERA_MS),
    ).await {
        Ok(n) if n > 0 => info!("T-DSH-152: {n} sesiones de agente recuperadas de silva.db"),
        Ok(_) => {}
        Err(e) => {
            marcar_sesiones_degradadas(true);
            tracing::warn!("T-DSH-152: sesiones de agente no recuperadas tras reintentos acotados: {e} (visible en /health como sesiones=degradadas)")
        }
    }

    info!("🗺️  Repo map: building in background (the HTTP port opens first)");

    // Bootstrap federation peers: seed DB from TOML if empty, then load DB into config.
    {
        let db_peers = state.peer_db.load_all().unwrap_or_default();
        if db_peers.is_empty() {
            // One-time migration: copy any TOML-seeded peers into DB
            let toml_peers = state.config.read().await.federation_peers.clone();
            for p in &toml_peers {
                // B17/B29: un duplicado en la semilla TOML se nombra, no
                // se traga en silencio.
                if let Err(e) = state.peer_db.insert(p) {
                    warn!("federacion: par semilla '{}' no insertado: {e}", p.name);
                }
            }
        }
        // DB is now the source of truth — sync into in-memory config
        let authoritative = state.peer_db.load_all().unwrap_or_default();
        state.config.write().await.federation_peers = authoritative;
    }

    // Bootstrap work contracts from SQLite into the in-memory registry.
    match state.contract_db.load_active() {
        Ok(active) => {
            for c in active {
                state.contract_registry.contracts.insert(c.id.clone(), c);
            }
        }
        Err(e) => tracing::warn!(
            "failed to load active work contracts from SQLite: {e}"
        ),
    }

    // Spawn background federation auto-sync loop task
    crate::transport::http::api_v1::api_federation::spawn_auto_sync(state.clone());

    // M14-A: DHT mesh bootstrap — async background task
    let dht_state = state.clone();
    tokio::spawn(async move {
        let enabled = dht_state.config.read().await.mesh.bootstrap_enabled;
        if !enabled {
            return;
        }
        let use_mainline = dht_state.config.read().await.mesh.mainline_dht_enabled;
        let use_mdns = {
            let cfg = dht_state.config.read().await;
            cfg.mdns.advertise || cfg.mdns.discover
        };
        let seed_nodes = dht_state.config.read().await.mesh.seed_nodes.clone();
        let listen_port = dht_state.config.read().await.nexus.port;

        let bootstrap_config = tylluan_link::dht::BootstrapConfig {
            local_node_id: dht_state.node_identity.node_id().to_string(),
            local_addr: "0.0.0.0:0".parse().unwrap(),
            use_mdns,
            use_mainline,
            seed_nodes,
            // H-20261119-JOURNAL-DB-CWD (misma clase): `data/` fijo relativo al CWD
            // creaba un `./data/dht_peers.json` en cualquier directorio desde el que se
            // arrancase el kernel, ignorando TYLLUAN_DATA_DIR. Medido con DATA_DIR propio:
            // aparecia `<cwd>/data/dht_peers.json`. data_file() usa el DATA_DIR efectivo.
            dht_peers_path: crate::config::data_file("dht_peers.json"),
            listen_port,
        };

        let mut rt = dht_state.dht_routing_table.write().await;
        match bootstrap_config.bootstrap(&mut rt).await {
            Ok(peers) => tracing::info!("🌐 DHT mesh: discovered {} peer(s)", peers.len()),
            Err(e) => tracing::warn!("🌐 DHT mesh bootstrap: {}", e),
        }
    });

    // M14-B: Gossip Protocol background loop
    let gossip_state = state.clone();
    tokio::spawn(async move {
        let enabled = gossip_state.config.read().await.mesh.gossip.enabled;
        if !enabled { return; }
        let interval = {
            gossip_state.config.read().await.mesh.gossip.interval_secs
        };
        if interval == 0 { return; }
        let gossip_timeout = {
            gossip_state.config.read().await.mesh.gossip.timeout_secs
        };
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval));
        loop {
            ticker.tick().await;
            let peers = {
                let rt = gossip_state.dht_routing_table.read().await;
                let engine = gossip_state.gossip_engine.read().await;
                engine.select_gossip_targets(&rt)
            };
            if peers.is_empty() {
                continue;
            }
            let local_id = gossip_state.node_identity.node_id().to_string();
            let local_port = {
                gossip_state.config.read().await.nexus.port
            };
            let local_addr = format!("127.0.0.1:{local_port}");
            let clock = {
                gossip_state.gossip_engine.write().await.advance_clock()
            };
            let mut local_entry = tylluan_link::gossip::GossipEntry {
                node_id: local_id.clone(),
                addr: local_addr,
                capabilities: vec!["mesh".into()],
                clock,
                hardware: tylluan_link::gossip::HardwareCaps::default(),
                ed25519_pubkey: None,
                signature: None,
            };
            // B30: prueba de posesion de nuestra pubkey en cada entrada.
            local_entry.sign(&gossip_state.node_identity);
            // Store our own entry so it's available for Pull responses
            gossip_state.gossip_engine.write().await.store_entries(std::slice::from_ref(&local_entry));

            let (secret, allow_plaintext, seed_nodes) = {
                let cfg = gossip_state.config.read().await;
                (
                    cfg.mesh.gossip.shared_secret.clone(),
                    cfg.mesh.gossip.allow_plaintext,
                    cfg.mesh.seed_nodes.clone(),
                )
            };
            // H-11: confianza para direcciones no públicas anunciadas.
            let (approved_pubkeys, configured_addrs) = gossip_trust_sets(
                &gossip_state.peer_db.load_all().unwrap_or_default(),
                &seed_nodes,
            );

            for peer_entry in &peers {
                // H-11: no contactar direcciones no públicas anunciadas
                // por pares no aprobados/no configurados (SSRF interno).
                if !gossip_addr_allowed(
                    &peer_entry.addr.to_string(),
                    peer_entry.ed25519_pubkey.as_deref(),
                    &approved_pubkeys,
                    &configured_addrs,
                ) {
                    tracing::debug!(
                        "gossip: dirección anunciada rechazada (no pública sin aprobación): {}",
                        peer_entry.addr
                    );
                    continue;
                }
                let peer_pubkey = {
                    let rt = gossip_state.dht_routing_table.read().await;
                    rt.all_peers().iter()
                        .find(|e| e.node_id == peer_entry.node_id)
                        .and_then(|e| e.ed25519_pubkey.as_deref())
                        .map(|s| s.to_string())
                };

                // Helper: build encrypted wire bytes for outbound gossip message
                let build_wire = |body: &[u8], local_id: &str| -> Option<(Vec<u8>, &'static str)> {
                    // Try Noise NK when peer pubkey known
                    if let Some(ref pk) = peer_pubkey
                        && !pk.is_empty()
                        && let Ok(enc) = tylluan_link::noise::noise_encrypt_payload(body, &gossip_state.node_identity, pk) {
                            let mut wire = Vec::with_capacity(1 + NODE_ID_BYTES + enc.len());
                            wire.push(GOSSIP_DISCR_NOISE);
                            wire.extend_from_slice(local_id.as_bytes());
                            wire.extend_from_slice(&enc);
                            return Some((wire, "application/octet-stream"));
                        }
                    // Fallback: ChaCha20 via shared_secret
                    if !secret.is_empty()
                        && let Ok(enc) = crate::federation::encrypt_payload(body, &secret) {
                            let mut wire = Vec::with_capacity(1 + NODE_ID_BYTES + enc.len());
                            wire.push(GOSSIP_DISCR_CHACHA);
                            wire.extend_from_slice(local_id.as_bytes());
                            wire.extend_from_slice(&enc);
                            return Some((wire, "application/octet-stream"));
                        }
                    // H-11: en claro solo con opt-in explícito; si no,
                    // no se envía nada a este par.
                    if allow_plaintext {
                        Some((body.to_vec(), "application/json"))
                    } else {
                        None
                    }
                };

                // Process gossip entries from a response and update routing table
                let process_entries = |val: &serde_json::Value| -> std::vec::Vec<tylluan_link::gossip::GossipEntry> {
                    if let Some(entries) = val.get("entries").and_then(|v| v.as_array()) {
                        entries.iter()
                            .filter_map(|e| serde_json::from_value(e.clone()).ok())
                            .collect()
                    } else {
                        Vec::new()
                    }
                };

                // Phase 1: Push our entry
                let push_msg = tylluan_link::gossip::GossipMessage::push(
                    local_id.clone(),
                    clock,
                    vec![local_entry.clone()],
                );
                let push_body = match serde_json::to_vec(&push_msg) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                let (wire_body, content_type) = match build_wire(&push_body, &local_id) {
                    Some(v) => v,
                    None => continue,
                };
                let url = format!("http://{}/api/v1/gossip", peer_entry.addr);
                // C-05: timeout y sin redirecciones; respuesta acotada abajo.
                let client = crate::security::limits::outbound_client(
                    std::time::Duration::from_secs(gossip_timeout));
                match client.post(&url)
                    .header("Content-Type", content_type)
                    .body(wire_body)
                    .timeout(std::time::Duration::from_secs(gossip_timeout))
                    .send()
                    .await
                {
                    Ok(resp) => {
                        gossip_state.gossip_engine.write().await.record_peer_clock(&peer_entry.node_id, clock);
                        let resp_bytes = match crate::security::limits::read_body_capped(resp, 8 * 1024 * 1024).await {
                            Ok(b) => b,
                            Err(_) => continue,
                        };
                        let response_entries = if let Some(plain) = gossip_decrypt_plaintext(
                            &resp_bytes, &secret, allow_plaintext, &gossip_state.node_identity,
                            &gossip_state.dht_routing_table,
                        ).await {
                            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&plain) {
                                process_entries(&val)
                            } else { Vec::new() }
                        } else { Vec::new() };
                        // H-11: las entradas recibidas no siembran rutas
                        // hacia direcciones internas no aprobadas.
                        let response_entries: Vec<_> = response_entries
                            .into_iter()
                            .filter(|e| {
                                gossip_entry_allowed(e, &approved_pubkeys, &configured_addrs)
                            })
                            .collect();
                        gossip_state.gossip_engine.write().await.store_entries(&response_entries);
                        for e in &response_entries {
                            if let Ok(addr) = e.addr.parse::<std::net::SocketAddr>() {
                                gossip_state.dht_routing_table.write().await.insert(
                                    &e.node_id, addr, e.capabilities.clone(),
                                    e.ed25519_pubkey.clone(),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        tracing::trace!("gossip push → {}: {}", peer_entry.addr, e);
                    }
                }

                // Phase 2: Pull entries we might have missed
                let cursor = gossip_state.gossip_engine.read().await.state.last_known(&peer_entry.node_id);
                let pull_msg = tylluan_link::gossip::GossipMessage::pull(local_id.clone(), cursor);
                let pull_body = match serde_json::to_vec(&pull_msg) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                let (wire_body, content_type) = match build_wire(&pull_body, &local_id) {
                    Some(v) => v,
                    None => continue,
                };
                match client.post(&url)
                    .header("Content-Type", content_type)
                    .body(wire_body)
                    .timeout(std::time::Duration::from_secs(gossip_timeout))
                    .send()
                    .await
                {
                    Ok(resp) => {
                        let resp_bytes = match crate::security::limits::read_body_capped(resp, 8 * 1024 * 1024).await {
                            Ok(b) => b,
                            Err(_) => continue,
                        };
                        let response_entries = if let Some(plain) = gossip_decrypt_plaintext(
                            &resp_bytes, &secret, allow_plaintext, &gossip_state.node_identity,
                            &gossip_state.dht_routing_table,
                        ).await {
                            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&plain) {
                                process_entries(&val)
                            } else { Vec::new() }
                        } else { Vec::new() };
                        // H-11: las entradas recibidas no siembran rutas
                        // hacia direcciones internas no aprobadas.
                        let response_entries: Vec<_> = response_entries
                            .into_iter()
                            .filter(|e| {
                                gossip_entry_allowed(e, &approved_pubkeys, &configured_addrs)
                            })
                            .collect();
                        gossip_state.gossip_engine.write().await.store_entries(&response_entries);
                        for e in &response_entries {
                            if let Ok(addr) = e.addr.parse::<std::net::SocketAddr>() {
                                gossip_state.dht_routing_table.write().await.insert(
                                    &e.node_id, addr, e.capabilities.clone(),
                                    e.ed25519_pubkey.clone(),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        tracing::trace!("gossip pull → {}: {}", peer_entry.addr, e);
                    }
                }
            }

            // Phase 3: CapabilityRegistry — ingest fresh state + prune expired
            // Trust boundary: only capabilities from approved federation peers with a
            // known Ed25519 pubkey ever reach the registry DispatchRouter reads from.
            // An unapproved peer's entries still propagate through gossip to other
            // nodes (fortress, not cage), they just never become routable here.
            let trusted_pubkeys: std::collections::HashSet<String> = gossip_state
                .peer_db
                .load_all()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.approved && !p.ed25519_pubkey.is_empty())
                .map(|p| crate::federation::canonical_pubkey(&p.ed25519_pubkey))
                .collect();

            // Read engine first (async), then lock registry (sync) — avoids holding
            // MutexGuard across an await boundary.
            let engine_snapshot = gossip_state.gossip_engine.read().await;
            // Category (b): recover a poisoned registry lock so an isolated
            // writer panic cannot permanently crash the gossip maintenance loop.
            let mut reg = gossip_state.capability_registry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.ingest_from_engine_trusted(&engine_snapshot, &trusted_pubkeys);
            let pruned = reg.prune_expired();
            drop(reg);
            drop(engine_snapshot);
            if pruned > 0 {
                tracing::debug!("CapabilityRegistry: pruned {} expired peers", pruned);
            }
        }
    });

    // Spawn background sampler — fills the ring every 5 seconds.
    crate::metrics_ring::spawn_metrics_sampler(metrics_ring, registry_handle);

    // Wire SSE notifier into the TylluanServer and GrantRegistry
    if let Some(s) = &server {
        s.write().await.set_notifier(broadcast_tx.clone());
    }
    crate::security::grants::set_notifier(broadcast_tx.clone());

    // BWC-4: the dispatcher loop goes live. The kernel is the always-on
    // system: qualifying Coloquio mentions (fail-closed `[wake]` config +
    // trusted-author allowlist) are enqueued exactly-once as PendingDispatch
    // rows; a human approves each one hash-bound (BWC-2 endpoints); the
    // executor polls, claims CAS-style and spawns the fixed argv. Still
    // inert by default: `agents.toml` ships no [wake] policy — zero
    // dispatches exist until the operator writes one. One queue open here
    // (via dispatch_db_path, the single owner of the path) is shared by
    // both consumers; if the store cannot open, the dispatcher degrades to
    // disabled (fail-closed) and the kernel keeps running.
    let dispatch_queue = match crate::security::dispatch_queue::DispatchQueue::open(
        crate::security::dispatch_queue::dispatch_db_path()
            .to_str()
            .unwrap_or("./data/pending_dispatches.db"),
    ) {
        Ok(q) => Some(std::sync::Arc::new(q)),
        Err(e) => {
            tracing::error!(
                "[dispatch] cannot open dispatch queue ({e:#}) — dispatcher disabled (fail-closed)"
            );
            None
        }
    };
    if let Some(dq) = dispatch_queue {
        crate::security::dispatch_subscriber::spawn_dispatch_subscriber(
            broadcast_tx.clone(),
            dispatch_contract,
            std::sync::Arc::clone(&dq),
        );
        crate::security::dispatch_executor::spawn_dispatch_executor(dq);
    }

    // Guild outputs ledger TTL pruner (bwc-d0fb0812) — strictly opt-in:
    // without TYLLUAN_OUTPUTS_TTL_SECS nothing is ever deleted, matching
    // the contract that the ledger observes but never destroys by default.
    if let Some(ttl) = crate::registry::outputs::outputs_ttl_secs() {
        tokio::spawn(async move {
            let store = crate::registry::outputs::OutputsStore::at_default_root();
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                store.prune_expired(ttl);
            }
        });
    }

    // ─── Global heartbeat + Metrics Broadcaster ──────────────────────────────
    let (decay_enabled, decay_interval_secs) = {
        let cfg = state.config.read().await;
        (cfg.silva.decay_enabled, cfg.silva.decay_interval_hours * 3600)
    };

    sse::spawn_heartbeat(
        broadcast_tx.clone(),
        state.start_time,
        state.sessions.clone(),
        state.mailbox.clone(),
        state.silva.clone(),
        decay_enabled,
        decay_interval_secs,
        Arc::new(state.registry.clone()),
        state.matcher.clone(),
    );

    sse::spawn_metrics_broadcaster(broadcast_tx.clone(), state.doctor.clone());

    // Oleada 5 bloque B (hueco 3): vigia firmado asincrono del guardian.
    // Cada 15 min verifica la exportacion anterior ANTES de regenerarla;
    // firma invalida = hallazgo en log + ultimo ciclo visible en
    // GET /api/v1/security/guardian-watch, evidencia sin pisar.
    // Interruptor del operador: [security.guardian_watch] vigia_firmado.
    {
        let watch_config = state.config.clone();
        let watch_token = state.auth_token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            loop {
                let cfg = watch_config.read().await.clone();
                let token = watch_token.clone();
                let cycle = tokio::task::spawn_blocking(move || {
                    let dir = crate::config::data_dir();
                    let installation =
                        crate::security::defense_shell::resolve_key(token.as_deref(), &dir);
                    let audit_db =
                        crate::transport::server::handler_do::audit::guild_audit_db_path();
                    let cycle = crate::security::guardian_watch::watch_cycle(
                        &dir,
                        &audit_db,
                        Some(&cfg),
                        &installation,
                        chrono::Utc::now().timestamp(),
                    );
                    // Hueco 4: solo si el operador eligio "automatica"
                    // se aplica la lista blanca derivada reversible,
                    // con snapshot + verificacion + rollback y auditoria.
                    if crate::security::guardian_watch::heal_mode(
                        &cfg.security.guardian_watch.autocuracion,
                    ) == crate::security::guardian_watch::HealMode::Automatica
                    {
                        let key = crate::security::guardian_watch::watch_key(&installation);
                        for cand in crate::security::guardian_watch::heal_candidates(&dir, &key) {
                            let out = crate::security::guardian_watch::heal_apply(
                                &dir,
                                &audit_db,
                                Some(&cfg),
                                &installation,
                                &cand.id,
                                false,
                                chrono::Utc::now().timestamp(),
                            );
                            tracing::warn!("guardian-heal automatica {}: {}", out.estado, out.plain);
                        }
                    }
                    cycle
                })
                .await;
                match cycle {
                    Ok(cycle) => {
                        if cycle.anterior.as_ref().is_some_and(|v| !v.valida) {
                            tracing::error!("guardian-watch: {}", cycle.plain);
                            eprintln!("ERROR guardian: {}", cycle.plain);
                        }
                        crate::security::guardian_watch::record_cycle(cycle);
                    }
                    Err(e) => tracing::error!(
                        "guardian-watch: el ciclo del vigia no pudo correr: {e}; no se finge verificacion"
                    ),
                }
                tokio::time::sleep(std::time::Duration::from_secs(15 * 60)).await;
            }
        });
    }

    // Auto-linking: background task that runs once at startup to connect existing nodes
    let silva_clone = state.silva.clone();
    let registry_clone = state.registry.clone();
    let broadcast_clone = broadcast_tx.clone();
    let health_ready = state.health_ready.clone();
    let cooldown_path = autolink_cooldown_path(port);
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
        while !health_ready.load(std::sync::atomic::Ordering::Acquire) {
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!("Auto-linking skipped: kernel not ready after 300s");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if !autolink_should_run(read_autolink_last_run(&cooldown_path), now, AUTOLINK_COOLDOWN_SECS) {
            tracing::info!("Auto-linking skipped: cooldown not elapsed");
            return;
        }
        let arc = registry_clone.arc();
        let reg = arc.read().await;
        let knowledge = reg.guilds.get("knowledge");
        let knowledge_running = knowledge.map(|g| g.is_running()).unwrap_or(false);
        let knowledge_reason = knowledge.and_then(|g| g.down_reason);
        drop(reg);
        if !knowledge_running {
            // D7: no un «skipping» mudo: la razon cerrada y su arreglo, o el
            // hecho de que es lazy y simplemente aun no ha arrancado.
            match knowledge_reason {
                Some(razon) => tracing::warn!(
                    "⚠️ Auto-linking omitido: el guild 'knowledge' esta caido ({razon:?}). {}",
                    razon.diagnostico()
                ),
                None => tracing::warn!(
                    "⚠️ Auto-linking omitido: el guild 'knowledge' aun no esta en marcha (arrancara al primer uso si es lazy); se reintentara en el proximo arranque pasado el cooldown"
                ),
            }
            return;
        }
        tracing::info!("🕸️ Starting auto-linking from existing nodes...");
        let result = silva_clone.retrograde_extract_triples(50, |snippet: String| {
            let reg = registry_clone.clone();
            async move {
                let params = CallToolRequestParams::new("extract_triples").with_arguments(serde_json::json!({"text": snippet, "max_triples": 5}).as_object().cloned().unwrap_or_default());
                let res = reg.call_tool("knowledge", params).await?;
                // If the call returned a guild error (disconnected), propagate as Err
                // so retrograde_extract_triples stops the loop early
                let is_err = res.is_error == Some(true);
                let text = res.content.into_iter()
                    .filter_map(|c: rmcp::model::ContentBlock| c.as_text().map(|t| t.text.clone()))
                    .next();
                match text {
                    Some(t) if !is_err => Ok(t),
                    Some(t) if t.contains("disconnected") || t.contains("GUILD_ERROR") =>
                        Err(anyhow::anyhow!("knowledge guild error: {t}")),
                    Some(t) => Ok(t),
                    None => Err(anyhow::anyhow!("no content")),
                }
            }
        }).await;
        match result {
            Ok(count) => {
                tracing::info!("✅ Auto-linking complete: {} edges added from existing nodes", count);
                let _ = broadcast_clone.send(serde_json::json!({
                    "type": "graph_autolinked",
                    "data": { "edges_added": count, "ts": chrono::Utc::now().timestamp() }
                }));
            }
            Err(e) => {
                tracing::error!("❌ Auto-linking failed: {}", e);
            }
        }
        write_autolink_last_run(&cooldown_path);
    });

    // --- M18-1 AutoResearch Daemon Spawning ---
    let ar_silva = state.silva.clone();
    let data_dir = std::path::PathBuf::from("data");
    // D-160: se pasa el MATCHER, no una copia del motor: el daemon lo pide
    // sólo cuando va a usarlo, así no impide que el TTL lo libere.
    let ar_matcher = state.matcher.clone();
    // D-160 f2: se pasa el SLOT, no una copia del motor (si no, lo retiene para
    // siempre y el TTL del reranker nunca libera RAM).
    let ar_reranker = if let Some(ref s) = server {
        s.read().await.reranker.clone()
    } else {
        std::sync::Arc::new(crate::router::embeddings::RerankerSlot::new())
    };
    tokio::spawn(async move {
        let idle_lab = std::sync::Arc::new(crate::memory::idle_lab::IdleLab::new(ar_silva, &data_dir));
        crate::memory::autoresearch::autoresearch_daemon(idle_lab, ar_matcher, ar_reranker).await;
    });

    // M14-F Phase 3: P2P dispatch listener
    let p2p_state = state.clone();
    tokio::spawn(async move {
        let p2p_cfg = p2p_state.config.read().await.p2p.clone();
        if !p2p_cfg.enabled {
            tracing::info!("P2P dispatch listener: disabled by config");
            return;
        }
        use std::net::SocketAddr;
        let addr: SocketAddr = match format!("0.0.0.0:{}", p2p_cfg.listen_port).parse() {
            Ok(a) => a,
            Err(e) => {
                tracing::error!("P2P dispatch listener: invalid addr: {}", e);
                return;
            }
        };
        let identity = p2p_state.node_identity.clone();
        // ADR-019 step 2 gate + 2026-08-12 RCE-audit approval check — built by
        // the shared factories below so the T1277-C e2e test drives THE SAME
        // closures production runs (exact guild.tool allow-list, deny-by-default,
        // denials audited, fail-closed on empty approved set).
        let handler = build_p2p_dispatch_gate_handler(
            p2p_state.registry.clone(),
            p2p_state.peer_db.clone(),
            p2p_state.config.clone(),
        );
        let approved_x25519 = build_p2p_approved_peers(p2p_state.peer_db.clone());
        match start_p2p_listener_noise(addr, identity, handler, approved_x25519).await {
            Ok((handle, bound_addr)) => {
                tracing::info!("P2P dispatch listener started on {}", bound_addr);
                if let Err(e) = handle.await {
                    tracing::error!("P2P dispatch listener exited: {:?}", e);
                }
            }
            Err(e) => {
                tracing::error!("Failed to start P2P dispatch listener: {}", e);
            }
        }
    });
    // ------------------------------------------

    // D-39: construir el repo map DESPUÉS de que el listener esté bound.
    // Antes se construía en línea antes de `start_http_server` y bloqueaba el
    // arranque completo (946 s con el árbol real; ver log del 23-oct). La
    // señal `bound_tx` la envía `start_http_server` tras escribir
    // `data/active_port.json`.
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel::<()>();
    let repo_map_task = state.repo_map.clone();
    tokio::spawn(async move {
        if bound_rx.await.is_err() {
            return;
        }
        let root = find_workspace_root();
        match tokio::task::spawn_blocking(move || crate::repo_map::RepoMap::build(&root)).await {
            Ok(map) => {
                info!(
                    "🗺️  Repo map built: {} files, {} dirs, {} lines ({}ms)",
                    map.total_files, map.total_dirs, map.total_lines, map.build_duration_ms
                );
                repo_map_task.set_ready(map);
            }
            Err(e) => {
                tracing::warn!(
                    "🗺️  Repo map build failed: {e}; /api/v1/repo-map responderá 503"
                );
                repo_map_task.set_failed(e.to_string());
            }
        }
    });

    start_http_server(host, port, port_retry_secs, state, Some(bound_tx))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// T1277-C: the production P2P dispatch handler, extracted from the listener
/// spawn so the e2e integration test (ADR-019 step 2 debt: "sin test
/// end-to-end del dispatch P2P") wires THE SAME closure the kernel runs.
/// The handler receives the caller's X25519 static key (revealed by the Noise
/// handshake and already approval-checked in tylluan-link) and enforces the
/// peer's dispatch allow-list (deny-by-default; denials are audited).
/// Oleada3-D: with the operator's Nebula circle enabled, `authorize_peer`
/// also decides (member bound to the authenticated peer; dangerous
/// families need `allow_dangerous_dispatch`). Circle absent/off keeps the
/// allow-list behaviour unchanged. The denial reason audited for the
/// operator is plain language; the requester still gets the generic error.
pub fn build_p2p_dispatch_gate_handler(
    registry: RegistryHandle,
    gate_peers: std::sync::Arc<crate::federation::PeerDb>,
    config: Arc<RwLock<crate::config::TylluanConfig>>,
) -> P2pHandlerFn {
    Arc::new(move |req: tylluan_link::dispatch::GuildDispatchRequest, caller_x25519: String| {
        let reg = registry.clone();
        let gate_peers = gate_peers.clone();
        let config = config.clone();
        Box::pin(async move {
            let circle = config.read().await.federation.circle.clone();
            let (peer_label, allowed, deny_reason) = {
                let peers = gate_peers.load_all().unwrap_or_default();
                match crate::federation::permissions::peer_by_x25519(&peers, &caller_x25519) {
                    Some(peer) => {
                        let now_unix = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        match crate::federation::nebula::authorize_peer(
                            circle.as_ref(),
                            peer,
                            &crate::federation::nebula::CircleAction::Dispatch {
                                guild: req.guild.clone(),
                                tool: req.tool.clone(),
                            },
                            now_unix,
                        ) {
                            Some(decision) => (
                                peer.name.clone(),
                                decision.allowed,
                                decision.reasons.join("; "),
                            ),
                            None => (
                                peer.name.clone(),
                                peer.permissions.may_dispatch(&req.guild, &req.tool),
                                "tool not allowed by peer policy".to_string(),
                            ),
                        }
                    }
                    None => (
                        format!("x25519:{caller_x25519}"),
                        false,
                        "tool not allowed by peer policy".to_string(),
                    ),
                }
            };
            if !allowed {
                crate::federation::permissions::audit_permission_denied(
                    &peer_label,
                    "dispatch",
                    &req.guild,
                    &req.tool,
                    &deny_reason,
                );
                return tylluan_link::dispatch::GuildDispatchResponse {
                    request_id: req.request_id,
                    success: false,
                    result: serde_json::Value::Null,
                    error: Some("tool not allowed by peer policy".to_string()),
                    executor_id: "local".to_string(),
                    duration_ms: 0,
                };
            }
            let tool_req = CallToolRequestParams::new(req.tool.clone()).with_arguments(req.args.as_object().cloned().unwrap_or_default());
            let start = std::time::Instant::now();
            match reg.call_tool(&req.guild, tool_req).await {
                Ok(res) => {
                    let dur = start.elapsed().as_millis() as u64;
                    tylluan_link::dispatch::GuildDispatchResponse {
                        request_id: req.request_id,
                        success: !res.is_error.unwrap_or(false),
                        result: serde_json::json!(res.content),
                        error: None,
                        executor_id: "local".to_string(),
                        duration_ms: dur,
                    }
                }
                Err(e) => {
                    let dur = start.elapsed().as_millis() as u64;
                    tylluan_link::dispatch::GuildDispatchResponse {
                        request_id: req.request_id,
                        success: false,
                        result: serde_json::Value::Null,
                        error: Some(e.to_string()),
                        executor_id: "local".to_string(),
                        duration_ms: dur,
                    }
                }
            }
        })
    })
}

/// T1277-C: production approved-peer closure, extracted for the same reason
/// (the listener spawn and the e2e test must share ONE implementation).
/// Peer authorization (fix of the 2026-08-12 RCE audit): only peers whose
/// Ed25519 pubkey is stored AND approved in peers.db can execute guilds. The
/// Noise XK handshake reveals the initiator's X25519 static key; we compare it
/// against the X25519 form of every approved peer's Ed25519 pubkey. Empty set =
/// fail-closed: nothing executes even if the listener is force-enabled.
pub fn build_p2p_approved_peers(
    p2p_peers: std::sync::Arc<crate::federation::PeerDb>,
) -> tylluan_link::p2p::ApprovedPeersFn {
    Arc::new(move || {
        let peers = p2p_peers.load_all().unwrap_or_default();
        peers
            .iter()
            .filter(|p| p.approved && !p.ed25519_pubkey.is_empty())
            .filter_map(|p| tylluan_link::noise::x25519_from_ed25519_hex(&p.ed25519_pubkey))
            .collect::<Vec<[u8; 32]>>()
    })
}

/// True iff `file_path` canonicalizes to somewhere inside `base` — the containment
/// check that keeps the unauthenticated static-asset fallback from serving anything
/// outside `dashboard/dist` (e.g. a `..`-laden request for `.tylluan-token`).
/// canonicalize() fails closed on a path that doesn't exist, so this also subsumes
/// the old `file_path.is_file()` existence check.
fn is_static_path_contained(file_path: &std::path::Path, base: &std::path::Path) -> bool {
    match (file_path.canonicalize(), base.canonicalize()) {
        (Ok(canon_file), Ok(canon_base)) => canon_file.starts_with(&canon_base),
        _ => false,
    }
}

/// Build the FULL production router (public routes + bearer-auth-protected
/// API v1/MCP/SSE + fallback). `pub` so integration tests (WS7 adversarial
/// battery) can drive the real middleware stack — handlers-only tests on
/// `api_v1_routes()` bypass auth entirely by construction.
pub fn build_router(state: Arc<HttpState>) -> Router {
    // T-DSH-86: Host validation is only meaningful when the kernel is bound to
    // loopback. Warn once at startup (router build) when it is not; Origin
    // validation stays active either way.
    if let Ok(config) = state.config.try_read()
        && !auth::is_loopback_hostname(&config.nexus.host)
    {
        tracing::warn!(
            host = %config.nexus.host,
            "MCP origin guard: kernel host is not loopback; Host validation disabled for \
             /messages,/mcp,/api/v1/mcp,/sse,/sse/download (Origin validation remains active)"
        );
    }
    // CORS: Only known localhost origins (dashboard dev:5173, prod:3030, kernel:47004/3030)
    let cors = CorsLayer::new()
        .allow_origin([
            "http://127.0.0.1:47004".parse::<HeaderValue>().unwrap(),
            "http://localhost:47004".parse::<HeaderValue>().unwrap(),
            "http://127.0.0.1:3030".parse::<HeaderValue>().unwrap(),
            "http://localhost:3030".parse::<HeaderValue>().unwrap(),
            "http://127.0.0.1:5173".parse::<HeaderValue>().unwrap(),
            "http://localhost:5173".parse::<HeaderValue>().unwrap(),
            "http://127.0.0.1:3000".parse::<HeaderValue>().unwrap(),
            "http://localhost:3000".parse::<HeaderValue>().unwrap(),
        ])
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
            Method::PATCH,
        ])
        .allow_headers([
            CONTENT_TYPE,
            AUTHORIZATION,
            HeaderName::from_static("x-agent-id"),
            // Oleada 2 bloque 1: CSRF de la sesion del panel (cookie).
            HeaderName::from_static(panel_session::CSRF_HEADER),
        ])
        // Cookie de sesion del panel en dev cross-origin (5173 -> 47004);
        // los origenes ya son lista explicita loopback, nunca comodin.
        .allow_credentials(true);

    // 1. Public Routes
    let oauth_state = state.oauth.clone();
    let oauth_routes = Router::new()
        .route("/.well-known/oauth-authorization-server", get(oauth::metadata_handler))
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::protected_resource_handler),
        )
        .route(
            "/oauth/authorize",
            get(oauth::authorize_handler).post(oauth::authorize_decision_handler),
        )
        .route("/oauth/token", post(oauth::token_handler))
        .route("/oauth/revoke", post(oauth::revoke_handler))
        .with_state(oauth_state);

    let public_routes = Router::new()
        // Oleada 2 bloque 1: login del panel (auth propia, clase Public).
        .route("/api/v1/panel/session/login", post(panel_session::login_handler))
        .route("/api/v1/panel/session/pair", post(pairing::pair_handler))
        .route("/api/v1/panel/session/pair/status", get(pairing::status_handler))
        .route("/health", get(health_handler))
        .route("/discovery", get(discovery_handler))
        .route("/api/v1/mcp/probe", get(api_v1::probe_handler))
        .route("/.well-known/agent-card.json", get(a2a::agent_card_handler))
        .merge(oauth_routes);

    #[cfg(feature = "observability")]
    let public_routes = public_routes.route("/metrics", get(crate::metrics_exporter::metrics_handler));

    // 2. Protected Routes (API v1 + MCP + SSE)
    let protected_routes = api_v1::api_v1_routes()
        .merge(sse::sse_routes())
        .route("/messages", any(api_v1::mcp_handler))
        .route("/mcp", any(api_v1::mcp_handler))
        .route("/api/v1/mcp", any(api_v1::mcp_handler))
        .route("/a2a", post(a2a::a2a_jsonrpc_handler))
        // Oleada 2 bloque 1: sesion del panel (cookie HttpOnly o bearer).
        .route("/api/v1/panel/session/me", get(panel_session::me_handler))
        .route("/api/v1/panel/session/logout", post(panel_session::logout_handler))
        .route(
            "/api/v1/panel/session/revoke-all",
            post(panel_session::revoke_all_handler),
        )
        // ADR-019/OAuth Fase 1(b): the operator-class gate runs INSIDE bearer
        // auth (bearer installs ACL_AUTH_KIND first — the last layer added is
        // the outermost). It refuses OAuth-JWT/peer auth on management paths.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::operator_gate_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth_middleware,
        ));

    // 3. Assemble and Static Assets
    // IMPORTANT: In Axum, .fallback_service() overwrites .fallback(). Using both means the
    // last one wins. We use only .fallback() with smart routing:
    //   - /api/* routes that weren't matched → 404 (never index.html, would hide auth errors)
    //   - Real static assets (JS/CSS) → read from disk via ServeDir tower service
    //   - SPA client-side routes → index.html
    let static_dir = find_workspace_root().join("dashboard/dist");

    Router::new()
        .merge(public_routes)
        .merge(protected_routes)
        // index.html never cached — assets use content-hash and can cache forever
        .route("/", axum::routing::get(serve_index))
        .route("/index.html", axum::routing::get(serve_index))
        .fallback_service(
            tower::service_fn(move |req: axum::extract::Request| {
                let path = req.uri().path().to_owned();
                let static_dir_inner = static_dir.clone();
                async move {
                    // API routes not matched by registered handlers → 404
                    // (never fall through to index.html, that would hide auth errors)
                    if path.starts_with("/api/") {
                        let resp = axum::http::Response::builder()
                            .status(404)
                            .header("Content-Type", "application/json")
                            .body(axum::body::Body::from("{\"error\":\"not_found\"}"))
                            .unwrap();
                        return Ok::<_, std::convert::Infallible>(resp);
                    }
                    // Try embedded assets first (bundled-dashboard feature)
                    #[cfg(feature = "bundled-dashboard")]
                    {
                        let asset_path = path.trim_start_matches('/');
                        if let Some(asset) = DashboardAssets::get(asset_path) {
                            let mime = mime_guess::from_path(asset_path)
                                .first_or_octet_stream()
                                .to_string();
                            let resp = axum::http::Response::builder()
                                .status(200)
                                .header("Content-Type", mime)
                                .header("Cache-Control", "public, max-age=31536000, immutable")
                                .body(axum::body::Body::from(asset.data.to_vec()))
                                .unwrap();
                            return Ok(resp);
                        }
                    }
                    // Static assets (JS/CSS/fonts) — serve from disk.
                    // SECURITY: `path` comes straight from the request URI, so a raw `..`
                    // segment (e.g. GET /../../.tylluan-token) must never resolve outside
                    // static_dir_inner — see is_static_path_contained().
                    let file_path = static_dir_inner.join(path.trim_start_matches('/'));
                    if is_static_path_contained(&file_path, &static_dir_inner)
                        && let Ok(bytes) = tokio::fs::read(&file_path).await {
                            let mime = match file_path.extension().and_then(|e| e.to_str()) {
                                Some("js")   => "application/javascript; charset=utf-8",
                                Some("css")  => "text/css; charset=utf-8",
                                Some("html") => "text/html; charset=utf-8",
                                Some("svg")  => "image/svg+xml",
                                Some("png")  => "image/png",
                                Some("ico")  => "image/x-icon",
                                Some("woff2")=> "font/woff2",
                                Some("woff") => "font/woff",
                                _            => "application/octet-stream",
                            };
                            let resp = axum::http::Response::builder()
                                .status(200)
                                .header("Content-Type", mime)
                                .header("Cache-Control", "public, max-age=31536000, immutable")
                                .body(axum::body::Body::from(bytes))
                                .unwrap();
                            return Ok(resp);
                        }
                    // SPA client-side routes → index.html
                    #[cfg(feature = "bundled-dashboard")]
                    {
                        if let Some(asset) = DashboardAssets::get("index.html") {
                            let resp = axum::http::Response::builder()
                                .status(200)
                                .header("Content-Type", "text/html; charset=utf-8")
                                .header("Cache-Control", "no-cache, no-store, must-revalidate")
                                .body(axum::body::Body::from(asset.data.to_vec()))
                                .unwrap();
                            return Ok(resp);
                        }
                    }
                    let index_path = static_dir_inner.join("index.html");
                    match tokio::fs::read(&index_path).await {
                        Ok(bytes) => {
                            let resp = axum::http::Response::builder()
                                .status(200)
                                .header("Content-Type", "text/html; charset=utf-8")
                                .header("Cache-Control", "no-cache, no-store, must-revalidate")
                                .body(axum::body::Body::from(bytes))
                                .unwrap();
                            Ok(resp)
                        }
                        Err(_) => {
                            let resp = axum::http::Response::builder()
                                .status(404)
                                .body(axum::body::Body::empty())
                                .unwrap();
                            Ok(resp)
                        }
                    }
                }
            })
        )
        // H-29: sanea cuerpos 500 antes de comprimir (capa interior).
        .layer(middleware::from_fn(sanitize_500_middleware))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(cors)
        // C-04/A-15: rate limit por IP de la superficie pública/bypass
        // (federación, enroll, OAuth, health...). Interior al guard de
        // Host: un rebinding rechazado no consume cuota.
        .layer(middleware::from_fn(auth::public_surface_rate_limit_middleware))
        // T-DSH-86: MCP/SSE Origin/Host guard. Added AFTER `cors` so it is the
        // outermost layer (runs before CORS and before the auth layers inside
        // `protected_routes`); the middleware itself filters by path so the rest
        // of the API and federation/p2p are untouched.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::validate_mcp_origin_host_middleware,
        ))
        .layer(middleware::from_fn(force_utf8_middleware))
        // H-14: limite global de cuerpo 16 MiB (antes 50). La unica ruta que
        // necesita mas es la subida multipart de ingest (100 MiB, capa propia
        // en api_v1/routes.rs). Sin timeout global: mataria SSE, canvas WS y
        // llamadas largas a guilds; los timeouts viven en cada handler/guild.
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        // Oleada 2 bloque 1: cookie de sesion del panel. HttpOnly (JS no
        // la lee: un XSS no se lleva la credencial), SameSite=Strict,
        // Path=/. Secure y TTL son interruptores del operador
        // ([security.panel_session]); se leen al construir el router,
        // cambiarlos pide reiniciar el kernel. enabled/csrf se leen en
        // vivo en login/middleware.
        .layer({
            let (ttl_hours, cookie_secure) = state
                .config
                .try_read()
                .map(|config| {
                    (
                        config.security.panel_session.ttl_hours_clamped(),
                        config.security.panel_session.cookie_secure,
                    )
                })
                .unwrap_or((12, false));
            tower_sessions::SessionManagerLayer::new(state.panel_sessions.clone())
                .with_name(panel_session::PANEL_SESSION_COOKIE)
                .with_http_only(true)
                .with_same_site(tower_sessions::cookie::SameSite::Strict)
                .with_secure(cookie_secure)
                .with_path("/")
                .with_expiry(tower_sessions::Expiry::OnInactivity(
                    time::Duration::hours(ttl_hours as i64),
                ))
        })
        .with_state(state)
}


async fn serve_index() -> impl IntoResponse {
    #[cfg(feature = "bundled-dashboard")]
    {
        if let Some(asset) = DashboardAssets::get("index.html") {
            return axum::response::Response::builder()
                .status(200)
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Cache-Control", "no-cache, no-store, must-revalidate")
                .body(axum::body::Body::from(asset.data.to_vec()))
                .expect("valid index response builder");
        }
    }
    let index_path = find_workspace_root().join("dashboard/dist/index.html");
    match tokio::fs::read(&index_path).await {
        Ok(bytes) => axum::response::Response::builder()
            .status(200)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Cache-Control", "no-cache, no-store, must-revalidate")
            .body(axum::body::Body::from(bytes))
            .expect("valid index response builder"),
        Err(_) => axum::response::Response::builder()
            .status(404)
            .body(axum::body::Body::from("Dashboard not built. Run: cd dashboard && pnpm build"))
            .expect("valid 404 response builder"),
    }
}

#[derive(Deserialize)]
pub struct HealthQuery {
    pub verbose: Option<bool>,
}

/// D212 (DEC-20261118-18): qué tan listo está el kernel para trabajo real.
///
/// - `ok`: arrancó y todos sus guilds `always_on` están arriba, ninguno en backoff.
/// - `degraded`: sirve, pero algo falta (guilds caídos o en backoff). **Sigue siendo 200**:
///   un kernel degradado atiende memoria y recall, y los instaladores no deben abortar.
/// - `failed`: no arrancó, o no queda ni un guild vivo cuando hay guilds. **También 200**:
///   el CI lo midió (push 375): con un 503 el Boot smoke y el Install Smoke, que arrancan el
///   kernel SIN guilds a propósito, esperan un 200 y se cuelgan con el kernel vivo. La
///   verdad va en el cuerpo (`readiness`), el código HTTP solo dice que el proceso responde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Ok,
    Degraded,
    Failed,
}

impl Readiness {
    pub fn as_str(self) -> &'static str {
        match self {
            Readiness::Ok => "ok",
            Readiness::Degraded => "degraded",
            Readiness::Failed => "failed",
        }
    }

    /// Siempre 200 mientras el proceso responde: la salud va en el cuerpo, no en el código.
    ///
    /// Devuelve el `StatusCode` de **axum** explícitamente: en este módulo el nombre
    /// `StatusCode` a secas es el de `reqwest` y no encaja con `into_response()`.
    pub fn http_status(self) -> axum::http::StatusCode {
        axum::http::StatusCode::OK
    }
}

/// D212 v2: resumen de los guilds **`always_on`** a partir del JSON de `list_guilds`.
///
/// Devuelve `(total, arriba, en_backoff, nombres_caidos)`.
///
/// Por qué existe esta función y no se cuenta en el handler: el error de la v1 fue contar
/// **todos** los guilds. La mayoría son lazy y no corren hasta que se usan, así que un
/// kernel sano con 47 lazy parados salía `failed` (503). El mapeo se testea aparte,
/// con datos con la misma forma que los reales.
pub fn always_on_summary(guilds: &[serde_json::Value]) -> (usize, usize, usize, Vec<String>) {
    let mut total = 0usize;
    let mut arriba = 0usize;
    let mut en_backoff = 0usize;
    let mut caidos: Vec<String> = Vec::new();

    for g in guilds {
        // Solo los que el operador declaró `always_on`: un lazy parado no es un problema.
        if !g.get("always_on").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        total += 1;
        let corriendo = g.get("running").and_then(|v| v.as_bool()).unwrap_or(false);
        if corriendo {
            arriba += 1;
        } else if let Some(nombre) = g.get("name").and_then(|v| v.as_str()) {
            caidos.push(nombre.to_string());
        }
        if g.get("crash_backoff").and_then(|v| v.as_bool()).unwrap_or(false) {
            en_backoff += 1;
        }
    }

    (total, arriba, en_backoff, caidos)
}

/// D212: la decisión, pura y testeable sin servidor.
///
/// `guilds_in_backoff` es independiente de `guilds_up` a propósito: un guild puede estar
/// **arriba** y tener crashes previos, y otro puede estar caído dentro de la ventana de
/// backoff. La mutación del TL (guild en backoff => degraded) cae con la rama explícita.
/// D212/NET3: la misma decisión, pero sabiendo además si el registro **contestó**.
///
/// `guilds_total == 0` es legítimo (perfil mínimo, sin `always_on`) y da `Ok`; que el actor
/// del registro esté muerto también da cero guilds, y eso **no** es lo mismo: no saber el
/// estado de las guilds es `failed`, porque es justo cuando `/health` más se consulta.
// ─── D4996: el health no puede quedarse mudo esperando al registro ────────────
//
// `list_guilds` pasa por el actor del registro. Durante el arranque, el spawn de
// gremios retiene el guardian `write()` del registro (`main.rs:1667/1691/1744`,
// `supervisor.rs:177`), asi que ese `await` puede quedarse colgado minutos.
// Medido el 2026-11-23 en instancia propia: el puerto aceptaba a los 119,8 s y el
// primer 200 de `/health` no llegaba hasta los 199,5 s (**79,7 s mudo**). El
// contrato del endpoint dice que contesta SIEMPRE 200 y que la verdad va en
// `readiness`; un cerrojo retenido no es una excepcion a eso, es «no lo se», y
// «no lo se» ya es `Failed` desde NET3: el mapeo es el mismo que un actor muerto.
//
// Devuelve `(registro_ok, guilds)`.
/// Limite comun para **cualquier** consulta al actor del registro desde un handler.
///
/// D4996 lo puso en `/health`; D4998 lo extiende a los demas consumidores que se quedaban
/// colgados durante el arranque (el spawn de gremios retiene el `write()` del registro).
pub const REGISTRO_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

/// **D4999**: límite para **cualquier** consulta al actor del registro, con forma genérica.
///
/// `None` = no contestó (error del actor o límite agotado). Cada llamante decide su valor por
/// defecto — igual que antes del parche — pero deja de quedarse colgado, que es lo que pasaba
/// durante el arranque cuando el spawn de gremios retiene el `write()` del registro.
pub async fn registro_con_limite<F, E, T>(
    consulta: F,
    limite: std::time::Duration,
    que: &str,
) -> Option<T>
where
    F: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    match tokio::time::timeout(limite, consulta).await {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) => {
            tracing::warn!("D4999: el registro no responde en {que} ({e})");
            None
        }
        Err(_) => {
            tracing::warn!(
                "D4999: el registro no contesto en {} ms en {que} (cerrojo del registro retenido?)",
                limite.as_millis()
            );
            None
        }
    }
}

pub async fn guilds_para_health<F, E>(
    consulta: F,
    limite: std::time::Duration,
) -> (bool, Vec<serde_json::Value>)
where
    F: std::future::Future<Output = Result<Vec<serde_json::Value>, E>>,
    E: std::fmt::Display,
{
    match tokio::time::timeout(limite, consulta).await {
        Ok(Ok(lista)) => (true, lista),
        Ok(Err(e)) => {
            tracing::warn!("D212: el registro de guilds no responde ({e}); readiness = failed");
            (false, Vec::new())
        }
        Err(_) => {
            tracing::warn!(
                "D212: el registro de guilds no contesto en {} ms (cerrojo del registro retenido?); readiness = failed",
                limite.as_millis()
            );
            (false, Vec::new())
        }
    }
}

/// **D4998**: lo mismo que `guilds_para_health` pero para `guild_stats() -> (total, activos)`.
///
/// `None` = el registro no contesto (error o limite). El llamante decide el valor por
/// defecto, igual que antes del parche, pero **sin quedarse colgado**.
pub async fn stats_con_limite<F, E>(
    consulta: F,
    limite: std::time::Duration,
) -> Option<(usize, usize)>
where
    F: std::future::Future<Output = Result<(usize, usize), E>>,
    E: std::fmt::Display,
{
    match tokio::time::timeout(limite, consulta).await {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) => {
            tracing::warn!("D4998: el registro de guilds no responde ({e})");
            None
        }
        Err(_) => {
            tracing::warn!(
                "D4998: el registro de guilds no contesto en {} ms (cerrojo del registro retenido?)",
                limite.as_millis()
            );
            None
        }
    }
}

/// D7: sesiones persistidas no recuperadas al arrancar (SQLite ocupada tras
/// los reintentos acotados). Antes era solo un warn y /health decia ok: el
/// operador no sabia que las sesiones anteriores se habian perdido. Ahora
/// degrada readiness y sale como `sesiones: "degradadas"` en /health.
static SESIONES_DEGRADADAS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn marcar_sesiones_degradadas(degradadas: bool) {
    SESIONES_DEGRADADAS.store(degradadas, std::sync::atomic::Ordering::Relaxed);
}

pub fn sesiones_degradadas() -> bool {
    SESIONES_DEGRADADAS.load(std::sync::atomic::Ordering::Relaxed)
}

/// D7: una degradacion declarada fuera de los guilds (sesiones perdidas,
/// reranker en fallback) convierte `ok` en `degraded`; nunca enmascara un
/// `failed` ni inventa un fallo donde solo hay degradacion.
pub fn readiness_con_degradacion(base: Readiness, degradado_extra: bool) -> Readiness {
    if degradado_extra && base == Readiness::Ok {
        Readiness::Degraded
    } else {
        base
    }
}

pub fn readiness_tras_consulta(
    boot_ready: bool,
    registro_disponible: bool,
    guilds_total: usize,
    guilds_up: usize,
    guilds_in_backoff: usize,
) -> Readiness {
    if !registro_disponible {
        return Readiness::Failed;
    }
    readiness_of(boot_ready, guilds_total, guilds_up, guilds_in_backoff)
}

pub fn readiness_of(
    boot_ready: bool,
    guilds_total: usize,
    guilds_up: usize,
    guilds_in_backoff: usize,
) -> Readiness {
    if !boot_ready {
        return Readiness::Failed;
    }
    if guilds_total == 0 {
        // Sin guilds registrados no hay nada que degradar (perfil mínimo).
        return Readiness::Ok;
    }
    if guilds_up == 0 {
        return Readiness::Failed;
    }
    if guilds_up < guilds_total || guilds_in_backoff > 0 {
        return Readiness::Degraded;
    }
    Readiness::Ok
}

/// D1 (oportunidades desde logs, 2026-12-16): estado de los embeddings en
/// lenguaje llano para `/health`. Antes la degradación a BM25-only solo
/// vivía en el log: el operador creía tener búsqueda por significado sin
/// tenerla (paráfrasis 0,00 con health en verde).
///
/// - `activo`: motor cargado, o soltado por TTL pero recargable al usarse
///   (U-HEALTH-F1: solo si la última carga no falló; que exista un loader
///   no basta para declarar activo un motor que nunca cargó).
/// - `apagado`: apagado a propósito por configuración (perfil portable,
///   `embedding_model = "none"` o `vector_dimensions = 0`): no degrada.
/// - `degradado`: configurado pero sin motor (modelo incompleto, sin ONNX,
///   descarga fallida…): degrada readiness, nunca en silencio.
///
/// `configurado = None` significa «no se pudo leer la configuración»: sin
/// motor eso se declara degradado, no se inventa un apagado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddingsEstado {
    pub estado: &'static str,
    pub aviso: &'static str,
}

pub fn embeddings_estado(
    configurado: Option<bool>,
    motor_cargado: bool,
    motor_recargable: bool,
    ultima_carga_fallo: bool,
) -> EmbeddingsEstado {
    if motor_cargado {
        return EmbeddingsEstado {
            estado: "activo",
            aviso: "La búsqueda por significado está activa.",
        };
    }
    if ultima_carga_fallo {
        return EmbeddingsEstado {
            estado: "degradado",
            aviso: "AVISO: la búsqueda por significado NO está funcionando; la última carga del modelo de embeddings falló y solo se busca por palabras exactas. Revisa que el modelo esté descargado e instalado.",
        };
    }
    if motor_recargable {
        return EmbeddingsEstado {
            estado: "activo",
            aviso: "La búsqueda por significado está activa; el modelo se recargará solo cuando se necesite.",
        };
    }
    match configurado {
        Some(false) => EmbeddingsEstado {
            estado: "apagado",
            aviso: "La búsqueda por significado está apagada por configuración; solo se busca por palabras exactas. Es lo esperado en el perfil portable.",
        },
        _ => EmbeddingsEstado {
            estado: "degradado",
            aviso: "AVISO: la búsqueda por significado NO está funcionando; solo se busca por palabras exactas. Revisa que el modelo de embeddings esté descargado e instalado.",
        },
    }
}

/// U106: `ok` de un pilar en /health?verbose dice si el pilar RESPONDE, no
/// si tiene contenido. Antes silva era `node_count > 0` (una instalacion
/// nueva, vacia y sana, salia con el pilar caido) y guilds `active > 0`
/// (perfil minimo/lazy sin guilds arriba = falso caido), mientras un error
/// real de conteo se tapaba con unwrap_or(0) y se confundia con vacio.
/// MUTACION: volver a `> 0` pone rojo u106_pilar_vacio_sano_no_es_caido.
pub fn pilar_silva_ok(conteo_ok: bool) -> bool { conteo_ok }
pub fn pilar_guilds_ok(total: usize, active: usize) -> bool { total == 0 || active > 0 }

/// D1: un embeddings degradado degrada readiness (BM25 sigue respondiendo,
/// así que no es `failed`); activo/apagado no tocan el veredicto de guilds.
pub fn readiness_con_embeddings(base: Readiness, embeddings: EmbeddingsEstado) -> Readiness {
    if embeddings.estado == "degradado" && base == Readiness::Ok {
        Readiness::Degraded
    } else {
        base
    }
}

/// Lee de la config viva si los embeddings están configurados (misma regla
/// que el doctor, U21). `None` si el cerrojo está retenido: health no se
/// cuelga ni inventa.
fn embeddings_configurados(state: &HttpState) -> Option<bool> {
    state.config.try_read().ok().map(|c| {
        !c.memory.embedding_model.is_empty()
            && c.memory.embedding_model != "none"
            && c.memory.vector_dimensions != 0
    })
}

fn embeddings_estado_actual(state: &HttpState) -> EmbeddingsEstado {
    // peek_engine: observar no debe tocar la marca de uso del TTL (D-160).
    embeddings_estado(
        embeddings_configurados(state),
        state.matcher.peek_engine().is_some(),
        state.matcher.engine_reloadable(),
        state.matcher.engine_load_failed(),
    )
}

/// Standard health response payload returned by GET /health.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub commit: String,
    /// D-39: `"building"` | `"ok"` | `"failed"`. El estado del mapa no bloquea
    /// el arranque; este campo permite distinguir «listo» de «aún construyendo»
    /// sin abrir `/health?verbose=true`.
    pub repo_map: String,
    /// T-DSH-113: estado del centinela (mode/loaded/verdicts/fallbacks), sin
    /// tokens ni rutas. `None` se omite para no romper el contrato JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentinel: Option<serde_json::Value>,
    /// D212: `ok` | `degraded` | `failed`. Es lo que deben leer doctor e instaladores
    /// (más fiable que el código HTTP, que solo distingue failed).
    pub readiness: String,
    /// D212 v2: **nombres** de los guilds `always_on` que no están arriba (incluye los que
    /// esperan backoff). Lista vacía = todos los always_on arriba. Los lazy no aparecen.
    pub guilds_down: Vec<String>,
    /// H-20261122-INSTALLPS1-WINDOWS-LIMPIO: `"missing"` si el kernel no encontró un Python 3
    /// usable (p. ej. solo el alias de la Tienda). D7: `"sin_venv"` si hay Python
    /// pero es el del sistema porque falta el `.venv` del instalador. Se omite
    /// en la instalacion sana (con .venv), para no cambiar su JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<String>,
    /// D1: `activo` | `degradado` | `apagado`. Siempre presente: la
    /// degradación a solo-palabras nunca es silenciosa.
    #[serde(default)]
    pub embeddings: String,
    /// D1: el mismo estado en lenguaje llano para el operador.
    #[serde(default)]
    pub embeddings_aviso: String,
    /// D7: `"degradadas"` si las sesiones persistidas no se pudieron recuperar
    /// al arrancar (SQLite ocupada). Se omite cuando se recuperaron.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sesiones: Option<String>,
    /// D2: estado del reranker en una palabra: `activo`, `desactivado`
    /// (por config, no es fallo) o `degradado_rrf` (deberia estar y el
    /// recall ordena solo con RRF; la causa y el arreglo van en
    /// /health?verbose=true). Se omite si aun no se intento cargar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reranker: Option<String>,
}

/// U55 (T6646): lista `down` para /health?verbose — name, restarts_5m,
/// crash_backoff y reason_code del conjunto CERRADO. D7: ademas
/// `diagnostico`, el arreglo en lenguaje llano de esa razon (texto fijo del
/// conjunto cerrado, sin rutas). Sin texto libre del error: el detalle
/// (last_error redactado) vive solo en /api/v1/guilds (autenticada, clase A).
pub fn guilds_down_summary(
    all: &[crate::registry::guild_process::GuildStatus],
) -> Vec<serde_json::Value> {
    all.iter()
        .filter(|g| !g.running)
        .map(|g| serde_json::json!({
            "name": g.name,
            "restarts_5m": g.restarts_5m,
            "crash_backoff": g.crash_backoff,
            "reason_code": g.down_reason,
            "diagnostico": g.down_reason.map(|r| r.diagnostico()),
        }))
        .collect()
}

/// Oleada 4-D (pentest C43/A60/A61): ¿puede esta petición ver el
/// diagnóstico detallado sin ser operador? Solo si el operador encendió
/// «diagnóstico público» (`[security] public_diagnostics = true`) o si
/// presenta el token maestro. Sin eso, `/health` y `/discovery` dicen
/// solo estado/protocolo: sin versión, commit, guilds caídas por nombre,
/// sentinel ni catálogo. El operador conserva `/health?verbose=true`.
fn public_diagnostics_decision(
    public_diagnostics: bool,
    bearer: Option<&str>,
    master_token: Option<&str>,
) -> bool {
    public_diagnostics
        || matches!((bearer, master_token),
            (Some(b), Some(m)) if !m.is_empty()
                && crate::security::guard::ExecutionGuard::secure_compare(b, m))
}

fn public_diagnostics_allowed(state: &HttpState, headers: &axum::http::HeaderMap) -> bool {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    public_diagnostics_decision(
        state.config.try_read().map(|c| c.security.public_diagnostics).unwrap_or(false),
        bearer,
        state.auth_token.as_deref(),
    )
}

async fn health_handler(
    State(state): State<Arc<HttpState>>,
    Query(query): Query<HealthQuery>,
    headers: axum::http::HeaderMap,
    request: axum::extract::Request,
) -> impl IntoResponse {
    let ready = state.health_ready.load(std::sync::atomic::Ordering::Acquire);

    // H-13: el detalle verbose (componentes, guilds caidos, telemetria) no
    // es publico: solo loopback o token maestro. El /health pelado sigue
    // publico para instaladores y probes.
    if query.verbose.unwrap_or(false) {
        let bearer = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let peer_loopback = auth::peer_is_loopback(&request);
        let host_allowed = match headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok()) {
            None => true, // sin Host (HTTP/1.0 local): manda el peer
            Some(host) => {
                let (configured, allowed) = state.config.try_read()
                    .map(|c| (c.nexus.host.clone(), c.nexus.allowed_hosts.clone()))
                    .unwrap_or_else(|_| ("127.0.0.1".to_string(), Vec::new()));
                auth::host_is_allowed(host, &configured, &allowed)
            }
        };
        if !health_verbose_allowed(peer_loopback, host_allowed, bearer, state.auth_token.as_deref()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "error": "verbose_health_requires_auth",
                    "message": "/health?verbose=true requires a loopback peer or the master token."
                })),
            )
                .into_response();
        }
    }

    if query.verbose.unwrap_or(false) {
        let node_count_res = state.silva.node_count().await;
        let silva_ok = pilar_silva_ok(node_count_res.is_ok());
        let node_count = node_count_res.unwrap_or(0);
        let edge_count = state.silva.edge_count().await.unwrap_or(0);
        let (total_guilds, active_guilds) =
            stats_con_limite(state.registry.guild_stats(), REGISTRO_TIMEOUT)
                .await
                .unwrap_or((0, 0));

        // D1: peek (sin tocar TTL) + estado llano activo|degradado|apagado.
        let emb = embeddings_estado_actual(&state);
        let embedding_model = state
            .matcher
            .peek_engine()
            .map(|eng| eng.engine_id())
            .unwrap_or_default();
        let embeddings_loaded = emb.estado == "activo";
        // D2: estado del reranker (causa + arreglo en el JSON verbose).
        let reranker_estado = state.server.as_ref()
            .and_then(|s| s.try_read().ok())
            .map(|s| s.reranker.estado())
            .unwrap_or(crate::router::embeddings::RerankerEstado::SinInicializar);
        let reranker_loaded = reranker_estado == crate::router::embeddings::RerankerEstado::Activo;

        // D3: cobertura vectorial medible (memoria antigua sin vector).
        let skip_types = state
            .config
            .try_read()
            .map(|c| c.memory.reindex_skip_types.clone())
            .unwrap_or_default();
        let cobertura = state
            .silva
            .embedding_coverage(&skip_types)
            .await
            .map(|c| c.to_json())
            .unwrap_or(serde_json::Value::Null);

        // Mesh status: active P2P sessions + DHT peers
        let p2p_sessions = state.p2p_pool.try_lock().map(|p| p.len()).unwrap_or(0);
        let dht_peers = state.dht_routing_table.try_read().map(|t| t.peer_count()).unwrap_or(0);

        // H2 (revisión de Buffy, turno 1234): CONTRACT-01 fija exactamente 6
        // herramientas soberanas — el health lo expone Y lo chequea (la
        // promesa del mensaje de 44d5828, ahora verdadera y pinada por test
        // en tests/health_sovereign_count.rs).
        let sovereign_tool_count =
            crate::transport::server::TylluanServer::sovereign_tool_names().len();

        // D-23: desajuste del índice FTS (`nodes_fts_docsize` vs `nodes`).
        // Contar filas del índice con `SELECT COUNT(*) FROM nodes_fts` lee la
        // tabla de contenido y por eso mentía: siempre coincidía.
        let fts = state.silva.fts_desync().await.unwrap_or_default();

        // D-39: el repo map se construye en segundo plano tras abrir el puerto.
        let repo_map = state.repo_map.get();
        let repo_map_status = state.repo_map.status();

        // D1: apagado a propósito (portable) no es degradación; degradado sí.
        let overall = if !ready { "warming_up" }
            else if emb.estado != "degradado" && active_guilds > 0 { "healthy" }
            else if embeddings_loaded || active_guilds > 0 { "degraded" }
            else { "critical" };

        // U55 (T6646): /health?verbose dice POR QUÉ está caído cada guild —
        // reason_code del conjunto cerrado, sin texto libre (superficie clase A).
        let guilds_status = registro_con_limite(
            state.registry.status_all(),
            REGISTRO_TIMEOUT,
            "health/guilds_down",
        )
        .await
        .unwrap_or_default();
        let guilds_down = guilds_down_summary(&guilds_status);

        return (StatusCode::OK, Json(serde_json::json!({
            "status": overall,
            "version": env!("CARGO_PKG_VERSION"),
            "commit": env!("TYLLUAN_GIT_COMMIT"),
            "boot_ready": ready,
            "embeddings": emb.estado,
            "embeddings_aviso": emb.aviso,
            "components": {
                "kernel": { "ok": ready },
                // D-39: mapa del repo — se construye tras abrir el puerto.
                "repo_map": {
                    "ok": repo_map.is_some(),
                    "status": repo_map_status,
                    "files": repo_map.as_ref().map(|m| m.total_files).unwrap_or(0),
                    "dirs": repo_map.as_ref().map(|m| m.total_dirs).unwrap_or(0),
                    "lines": repo_map.as_ref().map(|m| m.total_lines).unwrap_or(0),
                    "build_duration_ms": repo_map.as_ref().map(|m| m.build_duration_ms).unwrap_or(0),
                    "error": state.repo_map.failure(),
                },
                "embeddings": { "ok": embeddings_loaded, "estado": emb.estado, "aviso": emb.aviso, "model": embedding_model, "cobertura": cobertura },
                // D2: causa + arreglo en lenguaje llano, no solo ok=false.
                "reranker":   {
                    "ok": reranker_loaded,
                    "model": "jina-reranker-v1-turbo-en",
                    "estado": reranker_estado.codigo(),
                    "detalle": reranker_estado.health_json(),
                },
                "silva":      { "ok": silva_ok, "nodes": node_count, "edges": edge_count },
                "guilds":     { "ok": pilar_guilds_ok(total_guilds, active_guilds), "active": active_guilds, "total": total_guilds, "down": guilds_down },
                "mesh":       { "ok": p2p_sessions > 0 || dht_peers > 0,
                                "p2p_sessions": p2p_sessions, "dht_peers": dht_peers },
                "sovereign_tools": {
                    "ok": sovereign_tool_count == 6,
                    "count": sovereign_tool_count,
                },
                // D-23: el índice FTS es `ok` solo si nodos e índice coinciden.
                "silva_index": {
                    "ok": fts.total() == 0,
                    "fts_desync": fts.total(),
                    "fts_orphans": fts.orphan,
                    "fts_missing": fts.missing,
                },
                // D-5: uso real del recall (llamadas, vacías, latencia). En
                // memoria del proceso: se reinicia con el kernel, por diseño.
                "recall": crate::recall_telemetry::recall_telemetry().to_json(),
                // D-14/C4: el juez (Layer 4 + puerta de escritura) por fin deja
                // rastro: llamadas, fallos por tipo y latencia. Sin texto.
                "judge": crate::security::judge_telemetry::judge_telemetry().to_json(),
                // WS5: canonical identity of this running system — every
                // benchmark/audit result can cite this instead of prose.
                // T-DSH-167 (F5 Pulso): bucles periodicos registrados que
                // llevan mas de 2x su intervalo sin latido (vacio = todos ok).
                "stale_loops": crate::runtime::tasks::global().stale_loops(),
                "system_snapshot": crate::router::system_snapshot::global_json()
            }
        }))).into_response();
    }

    let repo_map_status = state.repo_map.status();
    // D1: estado de embeddings siempre visible, también sin verbose.
    let emb = embeddings_estado_actual(&state);
    // D-39: `starting` = el kernel ya acepta peticiones pero el repo map sigue
    // construyéndose; `ok` solo cuando ambos están listos. El campo `repo_map`
    // expone el subestado aunque `status` ya sea `ok`.
    // D1: embeddings degradado => `degraded`, nunca `ok` en silencio.
    let status = if !ready {
        "warming_up"
    } else if repo_map_status == "building" {
        "starting"
    } else if emb.estado == "degradado" {
        "degraded"
    } else {
        "ok"
    };
    // D212 v2: solo cuentan los `always_on`. Ningún lazy parado puede degradar el health.
    // NET3 (Hermes T4669): si el actor del registro no contesta, `list_guilds` devuelve Err.
    // El `unwrap_or_default()` de la v4 lo convertía en **cero guilds**, y `readiness_of(..,
    // 0, 0, 0)` responde `Ok` a propósito (perfil mínimo) -> `/health` decía que todo iba bien
    // justo cuando no había forma de saberlo.
    // D4996: y si no contesta *nunca* (cerrojo del registro retenido por el arranque de
    // gremios), el handler se quedaba colgado 79,7 s medidos. Con el límite, contesta 200
    // con `readiness: failed` en vez de no contestar.
    let (registro_ok, guilds) =
        guilds_para_health(state.registry.list_guilds(None), REGISTRO_TIMEOUT).await;
    let (total, up, en_backoff, caidos) = always_on_summary(&guilds);
    // D7: sesiones perdidas al arrancar degradan aunque los guilds esten bien.
    // D2: reranker en fallback RRF (deberia estar y no esta) tambien degrada;
    // desactivado por config o liberado por TTL, no.
    // D1: embeddings degradados (configurados sin motor) tambien degradan.
    let reranker_estado = state.server.as_ref()
        .and_then(|s| s.try_read().ok())
        .map(|s| s.reranker.estado())
        .unwrap_or(crate::router::embeddings::RerankerEstado::SinInicializar);
    let readiness = readiness_con_degradacion(
        readiness_con_embeddings(
            readiness_tras_consulta(ready, registro_ok, total, up, en_backoff),
            emb,
        ),
        sesiones_degradadas() || reranker_estado.degradado(),
    );

    let resp = HealthResponse {
        status: status.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        commit: env!("TYLLUAN_GIT_COMMIT").to_string(),
        repo_map: repo_map_status.to_string(),
        sentinel: Some(crate::security::sentinel::health_json()),
        readiness: readiness.as_str().to_string(),
        guilds_down: caidos,
        python: if crate::registry::guild_process::python_no_disponible() {
            Some("missing".to_string())
        } else if crate::registry::guild_process::python_sin_venv() {
            Some("sin_venv".to_string())
        } else {
            None
        },
        embeddings: emb.estado.to_string(),
        embeddings_aviso: emb.aviso.to_string(),
        sesiones: sesiones_degradadas().then(|| "degradadas".to_string()),
        reranker: match reranker_estado {
            crate::router::embeddings::RerankerEstado::SinInicializar => None,
            ref estado => Some(estado.codigo().to_string()),
        },
    };
    if !public_diagnostics_allowed(&state, &headers) {
        // Detalle reducido público: estado y readiness bastan para
        // instaladores/probes; el resto es inventario para un guest.
        return (readiness.http_status(), Json(serde_json::json!({
            "status": resp.status,
            "readiness": resp.readiness,
        }))).into_response();
    }
    (readiness.http_status(), Json(resp)).into_response()
}

/// Returns the 6 sovereign MCP tools for agent discovery.
async fn discovery_handler(
    State(state): State<Arc<HttpState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if !public_diagnostics_allowed(&state, &headers) {
        return (StatusCode::OK, Json(serde_json::json!({
            "server": "tylluan-nexus-sovereign",
            "protocol": "MCP",
            "endpoints": { "sse": "/sse", "messages": "/messages", "health": "/health" }
        }))).into_response();
    }
    (StatusCode::OK, Json(serde_json::json!({
        "server": "tylluan-nexus-sovereign",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": "MCP",
        "tools": [
            { "name": "tylluan_do",       "description": "Execute tasks via natural language routing to Python guilds" },
            { "name": "tylluan_remember", "description": "Store knowledge in SilvaDB long-term memory" },
            { "name": "tylluan_recall",   "description": "Retrieve knowledge from SilvaDB via hybrid BM25+vector search" },
            { "name": "tylluan_think",    "description": "Structured multi-step reasoning with hypothesis tracking" },
            { "name": "tylluan_graph",    "description": "Query and traverse the knowledge graph (PPR, BFS, edges)" },
            { "name": "tylluan_decide",   "description": "Answer a bounded typed question (choice, score, boolean) from a closed set, or abstain" }
        ],
        "endpoints": {
            "sse":      "/sse",
            "messages": "/messages",
            "health":   "/health"
        }
    }))).into_response()
}

pub(crate) fn find_workspace_root() -> std::path::PathBuf {
    let mut root = std::env::current_dir().unwrap_or_default();
    for _ in 0..5 {
        if root.join("tylluan.toml").exists() { return root; }
        if let Some(parent) = root.parent() { root = parent.to_path_buf(); } else { break; }
    }
    std::env::current_dir().unwrap_or_default()
}


/// H-29: mensaje genérico único para errores internos al cliente.
pub(crate) const GENERIC_500: &str = "internal error";

/// H-29: sanea el cuerpo de una respuesta 500. Si es JSON objeto, conserva
/// la forma (claves como `ok`/`success`/`status`) pero sustituye el texto
/// de `error`/`message`/`detail`/`errors` por el genérico: el detalle
/// (rutas, BD, errores de librería) solo va al log del servidor. Si no es
/// JSON objeto, devuelve el genérico en JSON.
pub(crate) fn sanitize_500_body(body: &[u8]) -> Vec<u8> {
    if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(obj) = value.as_object_mut()
    {
        let mut touched = false;
        for key in ["error", "message", "detail"] {
            if obj.contains_key(key) {
                obj.insert(
                    key.to_string(),
                    serde_json::Value::String(GENERIC_500.to_string()),
                );
                touched = true;
            }
        }
        if obj.contains_key("errors") {
            obj.insert(
                "errors".to_string(),
                serde_json::json!([GENERIC_500]),
            );
            touched = true;
        }
        if touched {
            // Salida determinista: cedar-policy activa
            // serde_json/preserve_order en el workspace (unificacion de
            // features) y el orden de claves dejaria de ser alfabetico.
            let mut entries: Vec<(String, serde_json::Value)> =
                obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let sorted: serde_json::Map<String, serde_json::Value> =
                entries.into_iter().collect();
            return serde_json::to_vec(&serde_json::Value::Object(sorted))
                .unwrap_or_else(|_| br#"{"error":"internal error"}"#.to_vec());
        }
    }
    br#"{"error":"internal error"}"#.to_vec()
}

/// H-29: middleware que aplica [`sanitize_500_body`] a toda respuesta 500
/// (los handlers devuelven `e.to_string()` en decenas de sitios; sanear en
/// el borde cubre también los futuros). El cuerpo original se loguea
/// truncado a nivel error. 4xx y 502/503 no se tocan: sus mensajes son
/// parte del contrato con el cliente.
async fn sanitize_500_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let response = next.run(req).await;
    if response.status() != StatusCode::INTERNAL_SERVER_ERROR {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": GENERIC_500})),
            )
                .into_response();
        }
    };
    let detail: String = String::from_utf8_lossy(&bytes).chars().take(2048).collect();
    tracing::error!("HTTP 500 {method} {path}: {detail}");
    let sanitized = sanitize_500_body(&bytes);
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    axum::response::Response::from_parts(parts, axum::body::Body::from(sanitized))
}

async fn force_utf8_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> impl IntoResponse {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    if let Some(ct) = headers.get(header::CONTENT_TYPE)
        && let Ok(ct_str) = ct.to_str()
            && ct_str.contains("application/json") && !ct_str.contains("charset") {
                let new_ct = format!("{ct_str}; charset=utf-8");
                if let Ok(hv) = header::HeaderValue::from_str(&new_ct) {
                    headers.insert(header::CONTENT_TYPE, hv);
                }
            }
    response
}

/// JSON response with UTF-8 charset forced (fixes Windows client encoding issues)
#[derive(Debug)]
pub struct Utf8Json<T: Serialize>(pub T);

impl<T: Serialize> IntoResponse for Utf8Json<T> {
    fn into_response(self) -> axum::response::Response {
        let json = serde_json::to_string(&self.0).unwrap_or_default();
        let mut response = json.into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        response
    }
}

#[cfg(test)]
mod tests {
    use super::{health_verbose_allowed, previous_kernel_shutdown_request};

    #[test]
    fn h13_health_verbose_solo_loopback_o_maestro() {
        assert!(health_verbose_allowed(true, true, None, Some("maestro")));
        assert!(health_verbose_allowed(false, false, Some("maestro"), Some("maestro")));
        assert!(!health_verbose_allowed(false, true, None, Some("maestro")));
        assert!(!health_verbose_allowed(false, true, Some("guest"), Some("maestro")));
        assert!(!health_verbose_allowed(false, true, Some("maestro"), None));
        assert!(!health_verbose_allowed(false, true, Some(""), Some("")));
        // A-18: rebinding — peer loopback pero Host atacante: denegado.
        assert!(!health_verbose_allowed(true, false, None, Some("maestro")));
        // Con token maestro el Host no importa (cliente autenticado).
        assert!(health_verbose_allowed(true, false, Some("maestro"), Some("maestro")));
    }

    #[test]
    fn h17_shutdown_al_kernel_anterior_lleva_el_token_maestro() {
        let client = reqwest::Client::new();
        let req = previous_kernel_shutdown_request(&client, 47005, Some("tok-maestro"))
            .build()
            .expect("request valida");
        assert_eq!(req.url().as_str(), "http://127.0.0.1:47005/api/v1/admin/shutdown");
        assert_eq!(
            req.headers().get(reqwest::header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
            Some("Bearer tok-maestro")
        );
        let sin_token = previous_kernel_shutdown_request(&client, 47005, None)
            .build()
            .expect("request valida");
        assert!(sin_token.headers().get(reqwest::header::AUTHORIZATION).is_none());
    }

    /// U106: pilar vacio pero que responde no es pilar caido; el que no
    /// responde (error de conteo) o con guilds registrados y ninguno
    /// arriba, si.
    #[test]
    fn u106_pilar_vacio_sano_no_es_caido() {
        assert!(pilar_silva_ok(true), "silva vacia (0 nodos) que cuenta bien esta sana");
        assert!(!pilar_silva_ok(false), "error al contar = pilar caido");
        assert!(pilar_guilds_ok(0, 0), "perfil minimo sin guilds no es caida");
        assert!(pilar_guilds_ok(10, 1));
        assert!(!pilar_guilds_ok(10, 0), "guilds registrados y ninguno arriba = caido");
    }

    /// D212 (DEC-20261118-18): la tabla de decisión, sin servidor.
    #[test]
    fn d212_readiness_tabla() {
        // Arrancó y todo arriba.
        assert_eq!(readiness_of(true, 10, 10, 0), Readiness::Ok);
        // Sin guilds registrados (perfil mínimo) no hay nada que degradar.
        assert_eq!(readiness_of(true, 0, 0, 0), Readiness::Ok);
        // No arrancó -> failed, aunque haya guilds.
        assert_eq!(readiness_of(false, 10, 10, 0), Readiness::Failed);
        // Hay guilds pero ninguno vivo -> failed.
        assert_eq!(readiness_of(true, 10, 0, 0), Readiness::Failed);
        // Falta uno por arrancar -> degraded.
        assert_eq!(readiness_of(true, 10, 9, 0), Readiness::Degraded);
    }

    /// **Mutación del TL**: un guild en backoff tiene que dar `degraded`.
    ///
    /// El caso es el que se escapa de mirar solo `up < total`: el guild puede estar
    /// **contando como arriba** (o ser el único caído sin que el total lo delate) y aun
    /// así estar esperando el backoff T13. Si alguien quita `guilds_in_backoff > 0` de la
    /// condición, este test cae.
    #[test]
    fn d212_guild_en_backoff_degrada() {
        assert_eq!(
            readiness_of(true, 10, 10, 1),
            Readiness::Degraded,
            "un guild en backoff (aunque todos los demás estén arriba) degrada el health"
        );
        assert_eq!(readiness_of(true, 3, 3, 2), Readiness::Degraded);
    }

    /// **NET3 de Hermes (T4669)**: con el registro caído `list_guilds` falla, y la v4 lo
    /// convertía en cero guilds -> `/health` respondía `ok` con el registro muerto.
    ///
    /// Mutación: devolver `readiness_of(boot_ready, 0, 0, 0)` en vez de `Failed` cuando el
    /// registro no contesta deja este test en rojo.
    #[test]
    fn d212_net3_registro_caido_no_es_ok() {
        assert_eq!(readiness_tras_consulta(true, false, 0, 0, 0), Readiness::Failed);
        assert_eq!(readiness_tras_consulta(true, false, 10, 10, 0), Readiness::Failed);
        // El caso legítimo de «no hay guilds» (perfil mínimo) sigue siendo `ok`.
        assert_eq!(readiness_tras_consulta(true, true, 0, 0, 0), Readiness::Ok);
        assert_eq!(readiness_tras_consulta(true, true, 3, 3, 0), Readiness::Ok);
        assert_eq!(readiness_tras_consulta(true, true, 3, 2, 0), Readiness::Degraded);
    }

    /// D1: las 3 configs del experimento (sin motor con embeddings
    /// configurados, portable apagado, motor presente) se distinguen y el
    /// aviso es lenguaje llano, no jerga.
    #[test]
    fn d1_embeddings_tres_estados() {
        // Modelo incompleto / sin ONNX: configurado pero sin motor.
        let degradado = embeddings_estado(Some(true), false, false, false);
        assert_eq!(degradado.estado, "degradado");
        assert!(degradado.aviso.contains("NO está funcionando"), "{}", degradado.aviso);
        assert!(degradado.aviso.contains("palabras exactas"), "{}", degradado.aviso);
        // Portable: apagado a propósito, no es un fallo.
        let apagado = embeddings_estado(Some(false), false, false, false);
        assert_eq!(apagado.estado, "apagado");
        assert!(apagado.aviso.contains("apagada por configuración"), "{}", apagado.aviso);
        // Motor cargado.
        assert_eq!(embeddings_estado(Some(true), true, false, false).estado, "activo");
        // Motor soltado por TTL pero recargable: activo, no degradado.
        let dormido = embeddings_estado(Some(true), false, true, false);
        assert_eq!(dormido.estado, "activo");
        assert!(dormido.aviso.contains("recargará solo"), "{}", dormido.aviso);
        // U-HEALTH-F1: recargable pero la última carga falló: degradado,
        // nunca «activo» por el mero hecho de existir un loader.
        let fallo = embeddings_estado(Some(true), false, true, true);
        assert_eq!(fallo.estado, "degradado");
        assert!(fallo.aviso.contains("última carga"), "{}", fallo.aviso);
        assert_eq!(
            readiness_con_embeddings(Readiness::Ok, fallo),
            Readiness::Degraded,
            "carga fallida degrada readiness"
        );
        // Config ilegible y sin motor: degradado, nunca inventar apagado.
        assert_eq!(embeddings_estado(None, false, false, false).estado, "degradado");
    }

    /// D1: degradado degrada readiness sin tumbarla a failed (BM25 sigue);
    /// apagado/activo no degradan; failed manda sobre degradado.
    #[test]
    fn d1_embeddings_degradado_degrada_readiness() {
        let degradado = embeddings_estado(Some(true), false, false, false);
        let apagado = embeddings_estado(Some(false), false, false, false);
        let activo = embeddings_estado(Some(true), true, false, false);
        assert_eq!(readiness_con_embeddings(Readiness::Ok, degradado), Readiness::Degraded);
        assert_eq!(readiness_con_embeddings(Readiness::Ok, apagado), Readiness::Ok);
        assert_eq!(readiness_con_embeddings(Readiness::Ok, activo), Readiness::Ok);
        assert_eq!(readiness_con_embeddings(Readiness::Failed, degradado), Readiness::Failed);
        assert_eq!(readiness_con_embeddings(Readiness::Degraded, activo), Readiness::Degraded);
    }

    /// **D4996**: un registro que no contesta **no cuelga** `/health`.
    ///
    /// Medido el 2026-11-23 en instancia propia: con el spawn de gremios reteniendo el
    /// `write()` del registro, el puerto aceptaba a los 119,8 s y el primer 200 de
    /// `/health` llegaba a los 199,5 s (79,7 s mudo). Ningún cliente podía distinguir
    /// «aún no» de «colgado».
    ///
    /// Mutación: cambiar la rama `Err(_)` por `(true, Vec::new())` (decir «el registro
    /// contestó, sin guilds») deja este test en rojo — es exactamente el fallo NET3 otra
    /// vez, pero por la puerta del tiempo en vez de por la del `Err`.
    #[tokio::test]
    async fn d4996_un_registro_que_no_contesta_no_cuelga_el_health() {
        let limite = std::time::Duration::from_millis(50);
        let inicio = std::time::Instant::now();
        let (ok, guilds) = guilds_para_health(
            async {
                std::future::pending::<Result<Vec<serde_json::Value>, std::io::Error>>().await
            },
            limite,
        )
        .await;
        assert!(!ok, "un registro que no contesta NO es un registro sano");
        assert!(guilds.is_empty(), "sin respuesta no hay guilds que resumir");
        assert!(
            inicio.elapsed() < std::time::Duration::from_secs(2),
            "el handler tiene que rendirse en ~{} ms, tardo {:?}",
            limite.as_millis(),
            inicio.elapsed()
        );
    }

    /// **D4996 (el otro lado)**: si el registro contesta dentro del límite, la lista se usa
    /// tal cual y `registro_ok` es `true` — el límite no puede degradar un kernel sano.
    ///
    /// Mutación: invertir las dos ramas del `match` deja este test en rojo.
    #[tokio::test]
    async fn d4996_un_registro_que_contesta_se_usa() {
        let (ok, guilds) = guilds_para_health(
            async {
                Ok::<_, std::io::Error>(vec![
                    g("bash", true, true, false),
                    g("lazy", false, false, false),
                ])
            },
            std::time::Duration::from_secs(2),
        )
        .await;
        assert!(ok);
        assert_eq!(guilds.len(), 2);
        let (total, up, backoff, caidos) = always_on_summary(&guilds);
        assert_eq!((total, up, backoff), (1, 1, 0));
        assert!(caidos.is_empty());
    }

    /// **D4998 (H-HER-U-01 de Hermes)**: `guild_stats()` pasa por el mismo actor del registro,
    /// así que se quedaba colgada igual que `/health` y, con `unwrap_or((0, 0))`, además
    /// mentía («cero guilds» cuando en realidad era «no lo sé», el patrón NET3).
    ///
    /// Mutación: cambiar la rama `Err(_)` por `Some((0, 0))` deja este test en rojo.
    #[tokio::test]
    async fn d4998_stats_sin_respuesta_no_cuelga_ni_inventa() {
        let limite = std::time::Duration::from_millis(50);
        let inicio = std::time::Instant::now();
        let r = stats_con_limite(
            async { std::future::pending::<Result<(usize, usize), std::io::Error>>().await },
            limite,
        )
        .await;
        assert_eq!(r, None, "sin respuesta no hay estadisticas que inventar");
        assert!(
            inicio.elapsed() < std::time::Duration::from_secs(2),
            "el limite tiene que cortar en ~{} ms, tardo {:?}",
            limite.as_millis(),
            inicio.elapsed()
        );
    }

    /// **D4998 (el otro lado)**: si el registro contesta, las cifras se usan tal cual.
    ///
    /// Mutación: invertir las ramas del `match` deja este test en rojo.
    #[tokio::test]
    async fn d4998_stats_que_contestan_se_usan() {
        let r = stats_con_limite(
            async { Ok::<_, std::io::Error>((50, 20)) },
            std::time::Duration::from_secs(2),
        )
        .await;
        assert_eq!(r, Some((50, 20)));
    }

    /// **D4999**: el helper genérico que ahora usan los 13 sitios del actor del registro
    /// (`status_all` en handlers, apagado ordenado, api_inference...). Sin respuesta no
    /// inventa un valor y corta en el límite.
    ///
    /// Mutación: cambiar la rama `Err(_)` por `Some(...)` con un valor por defecto deja este
    /// test en rojo (sería volver al `unwrap_or_default()` que mentía).
    #[tokio::test]
    async fn d4999_registro_con_limite_corta_y_no_inventa() {
        let limite = std::time::Duration::from_millis(50);
        let inicio = std::time::Instant::now();
        let r: Option<u32> = registro_con_limite(
            async { std::future::pending::<Result<u32, std::io::Error>>().await },
            limite,
            "test",
        )
        .await;
        assert_eq!(r, None, "sin respuesta no hay valor que devolver");
        assert!(
            inicio.elapsed() < std::time::Duration::from_secs(2),
            "el límite tiene que cortar en ~{} ms, tardó {:?}",
            limite.as_millis(),
            inicio.elapsed()
        );
    }

    /// **D4999 (el otro lado)**: si el actor contesta, el valor se usa tal cual.
    ///
    /// Mutación: invertir las ramas del `match` deja este test en rojo.
    #[tokio::test]
    async fn d4999_registro_con_limite_usa_la_respuesta() {
        let r = registro_con_limite(
            async { Ok::<_, std::io::Error>(7u32) },
            std::time::Duration::from_secs(2),
            "test",
        )
        .await;
        assert_eq!(r, Some(7));
    }

    /// Construye el JSON de un guild como lo devuelve `list_guilds`.
    fn g(nombre: &str, always_on: bool, running: bool, backoff: bool) -> serde_json::Value {
        serde_json::json!({
            "name": nombre,
            "always_on": always_on,
            "running": running,
            "crash_backoff": backoff,
            "tool_count": 0,
        })
    }

    /// **D212 v2 (defecto que devolvió el TL)**: 50 guilds, 3 always_on arriba y 47 lazy
    /// parados => `ok`. Es el caso de producción; la v1 contaba los 50 y daba `failed`.
    ///
    /// **Mutación**: quitar el `if !always_on { continue }` de `always_on_summary` hace que
    /// salga total=50, arriba=3 => `degraded`, y este test cae.
    #[test]
    fn d212_v2_50_guilds_3_always_on_da_ok() {
        let mut guilds = vec![
            g("filesystem", true, true, false),
            g("coloquio", true, true, false),
            g("memory", true, true, false),
        ];
        for i in 0..47 {
            guilds.push(g(&format!("lazy_{i}"), false, false, false));
        }
        let (total, arriba, backoff, caidos) = always_on_summary(&guilds);
        assert_eq!((total, arriba, backoff), (3, 3, 0), "solo cuentan los always_on");
        assert!(caidos.is_empty());
        assert_eq!(readiness_of(true, total, arriba, backoff), Readiness::Ok);
    }

    /// Un always_on en backoff degrada (la mutación del TL de la v1 sigue viva).
    #[test]
    fn d212_v2_backoff_en_always_on_degrada() {
        let guilds = vec![
            g("filesystem", true, true, false),
            g("coloquio", true, false, true),
            g("lazy_1", false, false, false),
        ];
        let (total, arriba, backoff, caidos) = always_on_summary(&guilds);
        assert_eq!((total, arriba, backoff), (2, 1, 1));
        assert_eq!(caidos, vec!["coloquio".to_string()]);
        assert_eq!(readiness_of(true, total, arriba, backoff), Readiness::Degraded);
    }

    /// Sin ningún always_on no hay nada que degradar (perfil mínimo / solo lazy).
    #[test]
    fn d212_v2_sin_always_on_da_ok() {
        let guilds: Vec<_> = (0..50).map(|i| g(&format!("lazy_{i}"), false, false, false)).collect();
        let (total, arriba, backoff, caidos) = always_on_summary(&guilds);
        assert_eq!((total, arriba, backoff), (0, 0, 0));
        assert!(caidos.is_empty());
        assert_eq!(readiness_of(true, total, arriba, backoff), Readiness::Ok);
    }

    /// El código HTTP es SIEMPRE 200 (también con `failed`): el Boot smoke y el Install Smoke
    /// del CI arrancan el kernel sin guilds y esperan un 200 (regresión del push 375).
    /// Mutación: devolver 503 para `Failed` deja este test en rojo.
    #[test]
    fn d212_http_status_siempre_200() {
        assert_eq!(Readiness::Ok.http_status(), StatusCode::OK);
        assert_eq!(Readiness::Degraded.http_status(), StatusCode::OK);
        assert_eq!(Readiness::Failed.http_status(), StatusCode::OK);
        assert_eq!(Readiness::Ok.as_str(), "ok");
        assert_eq!(Readiness::Degraded.as_str(), "degraded");
        assert_eq!(Readiness::Failed.as_str(), "failed");
    }
    use super::*;

    /// D7: una degradacion declarada (sesiones perdidas por SQLite ocupada,
    /// reranker en fallback) degrada un `ok`, pero no enmascara un `failed`
    /// ni degrada si no hay degradacion.
    #[test]
    fn d7_readiness_con_degradacion() {
        assert_eq!(readiness_con_degradacion(Readiness::Ok, true), Readiness::Degraded);
        assert_eq!(readiness_con_degradacion(Readiness::Ok, false), Readiness::Ok);
        assert_eq!(readiness_con_degradacion(Readiness::Degraded, true), Readiness::Degraded);
        assert_eq!(readiness_con_degradacion(Readiness::Failed, true), Readiness::Failed);
    }

    /// D7: /health?verbose dice el arreglo en lenguaje llano por guild caido
    /// (diagnostico del conjunto cerrado), sin texto libre ni rutas.
    #[test]
    fn d7_guilds_down_lleva_diagnostico_accionable() {
        use crate::registry::guild_process::{DownReason, GuildStatus};
        let statuses = vec![GuildStatus {
            name: "lento".to_string(), running: false, always_on: true, tools_count: 0,
            idle_seconds: 0, restarts_5m: 1, total_calls: 0, last_latency_ms: None,
            launcher_type: "python".to_string(), capabilities: None, agent_roles: vec![],
            down_reason: Some(DownReason::HandshakeTimeout), crash_backoff: false,
        }];
        let down = guilds_down_summary(&statuses);
        assert_eq!(down[0]["reason_code"], serde_json::json!("handshake_timeout"));
        let diag = down[0]["diagnostico"].as_str().expect("diagnostico presente");
        assert!(diag.contains("handshake_secs"), "el arreglo nombra el knob: {diag}");
        assert!(!diag.contains("/home"), "sin rutas en health: {diag}");
    }

    #[test]
    fn test_find_workspace_root_from_nested_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let root_path = temp.path();

        // 1. Create root markers: tylluan.toml and .tylluan/agents.toml
        std::fs::write(root_path.join("tylluan.toml"), "[silva]\n").unwrap();
        let tylluan_dir = root_path.join(".tylluan");
        std::fs::create_dir_all(&tylluan_dir).unwrap();
        std::fs::write(
            tylluan_dir.join("agents.toml"),
            "[agents.claude-code]\nrole = \"tech-lead\"\n",
        ).unwrap();

        // 2. Create nested CWD simulating tylluan-mcp.bat spawn (crates/tylluan-kernel)
        let nested = root_path.join("crates").join("tylluan-kernel");
        std::fs::create_dir_all(&nested).unwrap();

        // 3. Save original CWD and switch to nested CWD
        let orig_cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&nested).unwrap();

        // 4. Test find_workspace_root() traverses up to root_path
        let found_root = find_workspace_root();
        
        // 5. Test AgentsContract::load() successfully loads .tylluan/agents.toml from found_root
        let contract = crate::security::agents_contract::AgentsContract::load(&found_root);

        // Restore original CWD before assertions
        let _ = std::env::set_current_dir(&orig_cwd);

        assert_eq!(found_root.canonicalize().unwrap(), root_path.canonicalize().unwrap());
        assert_eq!(contract.agents.len(), 1);
        assert!(contract.agents.contains_key("claude-code"));
    }

    #[test]
    fn test_static_path_traversal_rejected() {
        // Regression guard for the unauthenticated static-asset fallback (findings audit,
        // 2026-09-30): a raw `..` segment from the request URI must never resolve outside
        // the dashboard's static_dir, e.g. GET /../../.tylluan-token must not read the token.
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("dashboard_dist");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("app.js"), b"console.log(1)").unwrap();

        // A secret living just outside the static dir, as .tylluan-token does relative
        // to dashboard/dist in production.
        std::fs::write(temp.path().join("secret.token"), b"top-secret").unwrap();

        let traversal_target = base.join("..").join("secret.token");
        assert!(
            !is_static_path_contained(&traversal_target, &base),
            "path traversal outside static_dir must be rejected"
        );
    }

    #[test]
    fn test_static_path_legitimate_asset_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("dashboard_dist");
        let nested = base.join("assets");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("app.js"), b"console.log(1)").unwrap();

        let legit = base.join("assets").join("app.js");
        assert!(
            is_static_path_contained(&legit, &base),
            "a real nested asset inside static_dir must still be served"
        );
    }

    #[test]
    fn test_static_path_nonexistent_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("dashboard_dist");
        std::fs::create_dir_all(&base).unwrap();

        let missing = base.join("does-not-exist.js");
        assert!(!is_static_path_contained(&missing, &base));
    }

    fn test_identity() -> tylluan_link::identity::NodeIdentity {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("identity.key");
        // Leak the tempdir so the file stays alive for the identity's lifetime in the test.
        std::mem::forget(temp);
        tylluan_link::identity::NodeIdentity::load_or_create(&path).unwrap()
    }

    #[tokio::test]
    async fn test_gossip_decrypt_plaintext_passthrough_no_prefix() {
        // H-11: con el opt-in explícito, el payload legacy sin
        // discriminador pasa tal cual; sin opt-in se rechaza (test siguiente).
        let identity = test_identity();
        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local".into()));
        let plain = br#"{"type":"Push","sender_id":"x"}"#.to_vec();

        let result = gossip_decrypt_plaintext(&plain, "", true, &identity, &rt).await;
        assert_eq!(result, Some(plain));
    }

    #[tokio::test]
    async fn test_gossip_plaintext_rejected_without_opt_in() {
        // H-11 regresión: por defecto (allow_plaintext=false) un JSON en
        // claro sin discriminador NO se acepta como gossip.
        let identity = test_identity();
        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local".into()));
        let plain = br#"{"type":"Push","sender_id":"x"}"#.to_vec();
        let result = gossip_decrypt_plaintext(&plain, "", false, &identity, &rt).await;
        assert_eq!(result, None);
        // Y el default de configuración es apagado.
        assert!(!crate::config::GossipConfig::default().allow_plaintext);
    }

    #[test]
    fn test_gossip_addr_allowed_public_vs_private() {
        // H-11: públicas sí; no públicas solo aprobadas/configuradas.
        let approved: std::collections::HashSet<String> =
            ["pk-aprobada".to_string()].into_iter().collect();
        let configured: std::collections::HashSet<String> =
            ["192.168.1.50:47004".to_string()].into_iter().collect();
        assert!(!gossip_addr_allowed("203.0.113.9:47004", None, &approved, &configured), "TEST-NET es documentación, no pública");
        assert!(gossip_addr_allowed("8.8.8.8:47004", None, &approved, &configured));
        for addr in ["127.0.0.1:47004", "10.0.0.5:47004", "172.16.0.9:47004", "192.168.1.9:47004", "169.254.1.1:47004", "100.64.1.1:47004", "[::1]:47004", "[fe80::1]:47004", "[fd00::1]:47004", "0.0.0.0:47004", "no-es-direccion", "8.8.8.8:0"] {
            assert!(!gossip_addr_allowed(addr, None, &approved, &configured), "{addr} debe rechazarse sin aprobación");
            assert!(!gossip_addr_allowed(addr, Some("pk-ajena"), &approved, &configured), "{addr} con pubkey ajena debe rechazarse");
        }
        // Aprobado por pubkey o configurado por el operador: LAN válida.
        assert!(gossip_addr_allowed("192.168.1.9:47004", Some("pk-aprobada"), &approved, &configured));
        assert!(gossip_addr_allowed("192.168.1.50:47004", None, &approved, &configured));
    }

    #[test]
    fn b30_gossip_entry_privada_exige_firma_de_par_aprobado() {
        let identity = test_identity();
        let approved: std::collections::HashSet<String> =
            [identity.public_key_hex().to_string()].into_iter().collect();
        let configured: std::collections::HashSet<String> = Default::default();
        let mut entry = tylluan_link::gossip::GossipEntry {
            node_id: String::new(),
            addr: "192.168.1.50:47004".into(),
            capabilities: vec!["mesh".into()],
            hardware: tylluan_link::gossip::HardwareCaps::default(),
            clock: 3,
            ed25519_pubkey: None,
            signature: None,
        };
        // Ataque: copiar la pubkey aprobada sin poseer la clave.
        entry.ed25519_pubkey = Some(identity.public_key_hex().to_string());
        entry.node_id = identity.node_id().to_string();
        assert!(
            !gossip_entry_allowed(&entry, &approved, &configured),
            "pubkey copiada sin firma no siembra ruta privada"
        );
        // Legitimo: el dueno firma su entrada y pasa.
        entry.sign(&identity);
        assert!(gossip_entry_allowed(&entry, &approved, &configured));
        // Firmada pero no aprobada: la privada sigue sin valer.
        let nadie: std::collections::HashSet<String> = Default::default();
        assert!(!gossip_entry_allowed(&entry, &nadie, &configured));
        // Direccion configurada por el operador: vale sin firma.
        let mut sin_firma = entry.clone();
        sin_firma.ed25519_pubkey = None;
        sin_firma.signature = None;
        let configured: std::collections::HashSet<String> =
            ["192.168.1.50:47004".to_string()].into_iter().collect();
        assert!(gossip_entry_allowed(&sin_firma, &nadie, &configured));
    }

    #[tokio::test]
    async fn test_gossip_decrypt_plaintext_chacha_fallback_roundtrip() {
        let identity = test_identity();
        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local".into()));
        let secret = "test-shared-secret";
        let plain = b"hello gossip";

        let enc = crate::federation::encrypt_payload(plain, secret).unwrap();
        let mut wire = vec![GOSSIP_DISCR_CHACHA];
        wire.extend_from_slice(&[b'0'; NODE_ID_BYTES]);
        wire.extend_from_slice(&enc);

        let result = gossip_decrypt_plaintext(&wire, secret, false, &identity, &rt).await;
        assert_eq!(result, Some(plain.to_vec()));
    }

    #[tokio::test]
    async fn test_gossip_decrypt_plaintext_chacha_wrong_secret_fails() {
        let identity = test_identity();
        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local".into()));
        let plain = b"hello gossip";
        let enc = crate::federation::encrypt_payload(plain, "real-secret").unwrap();
        let mut wire = vec![GOSSIP_DISCR_CHACHA];
        wire.extend_from_slice(&[b'0'; NODE_ID_BYTES]);
        wire.extend_from_slice(&enc);

        let result = gossip_decrypt_plaintext(&wire, "wrong-secret", false, &identity, &rt).await;
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn test_gossip_decrypt_plaintext_noise_roundtrip_with_known_pubkey() {
        // Two distinct identities: A encrypts to B, B decrypts using its own
        // identity + A's pubkey looked up from the routing table.
        let identity_a = test_identity();
        let identity_b = test_identity();
        let sender_id = "sender-node-aaaaaaaaaaaaaaaaaaaa"; // 32 ascii chars

        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local-b".into()));
        rt.write().await.insert(
            sender_id,
            "127.0.0.1:1".parse().unwrap(),
            vec!["mesh".into()],
            Some(identity_a.public_key_hex().to_string()),
        );

        let plain = b"secret gossip payload";
        let enc = tylluan_link::noise::noise_encrypt_payload(plain, &identity_a, identity_b.public_key_hex()).unwrap();
        let mut wire = vec![GOSSIP_DISCR_NOISE];
        wire.extend_from_slice(sender_id.as_bytes());
        wire.extend_from_slice(&enc);

        let result = gossip_decrypt_plaintext(&wire, "", false, &identity_b, &rt).await;
        assert_eq!(result, Some(plain.to_vec()));
    }

    #[tokio::test]
    async fn test_gossip_decrypt_plaintext_noise_unknown_pubkey_fails() {
        // Sender not in the routing table -- Noise decrypt must not be attempted
        // (no pubkey to associate), so this returns None rather than panicking
        // or falling through silently.
        let identity_b = test_identity();
        let rt = tokio::sync::RwLock::new(tylluan_link::dht::RoutingTable::new("local-b".into()));
        let mut wire = vec![GOSSIP_DISCR_NOISE];
        wire.extend_from_slice(&[b'z'; NODE_ID_BYTES]);
        wire.extend_from_slice(&[0u8; 60]); // dummy ciphertext, never reached

        let result = gossip_decrypt_plaintext(&wire, "", false, &identity_b, &rt).await;
        assert_eq!(result, None);
    }

    #[test]
    fn oleada4d_diagnostico_publico_apagado_por_defecto_y_operador_pasa() {
        // Guest sin credencial: detalle reducido.
        assert!(!public_diagnostics_decision(false, None, Some("maestro")));
        assert!(!public_diagnostics_decision(false, Some("otro"), Some("maestro")));
        // Operador con token maestro: detalle completo sin interruptor.
        assert!(public_diagnostics_decision(false, Some("maestro"), Some("maestro")));
        // Interruptor del operador encendido: detalle público (su red, su decisión).
        assert!(public_diagnostics_decision(true, None, Some("maestro")));
    }

    #[test]
    fn test_sanitize_500_body_hides_detail_keeps_shape() {
        // H-29: el detalle interno no llega al cliente; la forma sí.
        let out = sanitize_500_body(
            br#"{"ok":false,"error":"sqlite: no such table en /home/x/data/silva.db","errors":["ruta /secreta"]}"#,
        );
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"], "internal error");
        assert_eq!(v["errors"][0], "internal error");
        assert!(!String::from_utf8_lossy(&out).contains("silva.db"));
        // Texto plano y JSON sin claves de error también se genericizan.
        assert_eq!(
            sanitize_500_body(b"panic en /ruta/interna"),
            br#"{"error":"internal error"}"#.to_vec()
        );
        assert_eq!(
            sanitize_500_body(br#"{"success":false,"message":"detalle"}"#),
            br#"{"message":"internal error","success":false}"#.to_vec()
        );
    }

    #[test]
    fn test_gossip_entry_without_pubkey_field_deserializes() {
        // Backward compat: a GossipEntry JSON from an old peer that predates the
        // ed25519_pubkey field must still deserialize (serde default = None).
        let json = r#"{"node_id":"x","addr":"127.0.0.1:1","capabilities":[],"clock":1}"#;
        let entry: tylluan_link::gossip::GossipEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.ed25519_pubkey, None);
    }

    /// C-04: slowloris — una conexión que gotea cabeceras se cierra por
    /// header_read_timeout, y el semáforo rechaza conexiones por encima
    /// del tope en vez de encolarlas.
    #[tokio::test]
    async fn c04_slowloris_y_tope_de_conexiones() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/health", get(|| async { "ok" }));
        let shutdown = tokio_util::sync::CancellationToken::new();
        let server = tokio::spawn(serve_hardened(
            listener,
            app,
            shutdown.clone(),
            std::time::Duration::from_millis(300),
            1,
        ));

        // Conexión 1: cabeceras incompletas (slowloris), ocupa el único hueco.
        let mut slow = tokio::net::TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n").await.unwrap();
        // Conexión 2: por encima del tope -> cerrada al aceptar.
        let mut extra = tokio::net::TcpStream::connect(addr).await.unwrap();
        extra.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut buf = Vec::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(3), extra.read_to_end(&mut buf))
            .await.expect("la conexion extra no debe colgar").unwrap_or(0);
        assert_eq!(n, 0, "conexion sobre el tope debe cerrarse sin respuesta: {:?}", String::from_utf8_lossy(&buf));

        // La slowloris muere por header_read_timeout (300 ms), no cuelga.
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), slow.read_to_end(&mut buf))
            .await.expect("slowloris debe cerrarse por timeout de cabeceras");

        // Y una petición normal sigue funcionando tras liberar el hueco.
        let mut ok = tokio::net::TcpStream::connect(addr).await.unwrap();
        ok.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut buf = Vec::new();
        ok.read_to_end(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf).contains("200"), "{}", String::from_utf8_lossy(&buf));

        shutdown.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), server).await;
    }

    #[tokio::test]
    async fn test_bind_http_listener_fails_clear_when_port_occupied() {
        let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = squatter.local_addr().unwrap().port();
        let err = bind_http_listener("127.0.0.1", port, 0).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("ocupado"), "mensaje poco claro: {msg}");
        assert!(msg.contains(&port.to_string()), "falta el puerto: {msg}");
        assert!(msg.contains("No arranco en otro puerto"), "falta la politica: {msg}");
    }

    #[tokio::test]
    async fn test_http_failure_ends_shutdown_wait() {
        let (tx, mut rx) = tokio::sync::watch::channel::<Option<String>>(None);
        tx.send(Some("bind failed".to_string())).unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let failure = wait_for_shutdown(None, &mut rx, &cancel, true).await;
        assert_eq!(failure.as_deref(), Some("bind failed"));
    }

    #[tokio::test]
    async fn test_cancel_ends_shutdown_wait_without_http_failure() {
        let (_tx, mut rx) = tokio::sync::watch::channel::<Option<String>>(None);
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        assert!(
            wait_for_shutdown(None, &mut rx, &cancel, true).await.is_none(),
            "D-46: una parada normal no debe reportarse como fallo HTTP"
        );
    }

    #[tokio::test]
    async fn test_bind_http_listener_retries_until_released() {
        let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = squatter.local_addr().unwrap().port();
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(squatter);
        });
        let listener = bind_http_listener("127.0.0.1", port, 3)
            .await
            .expect("debe bindear cuando el puerto se libera");
        assert_eq!(listener.local_addr().unwrap().port(), port);
        release.await.unwrap();
    }

    #[test]
    fn test_autolink_should_run_cooldown() {
        assert!(autolink_should_run(None, 1_000, 100));
        assert!(!autolink_should_run(Some(950), 1_000, 100));
        assert!(autolink_should_run(Some(900), 1_000, 100));
        assert!(autolink_should_run(Some(1_000), 1_000, 0));
    }

    #[test]
    fn test_autolink_last_run_roundtrip() {
        let path = std::env::temp_dir().join(format!("tylluan-autolink-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_autolink_last_run(&path), None);
        write_autolink_last_run(&path);
        assert!(read_autolink_last_run(&path).is_some());
        let _ = std::fs::remove_file(&path);
    }
}
