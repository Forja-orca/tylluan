use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::transport::http::HttpState;
use crate::memory::silva::SilvaDB;

/// Reintentos de la rehidratacion de arranque y espera entre ellos (ms); ver
/// `rehydrate_if_free_with_retry`. 240 x 500 ms = tope de 120 s.
pub const REHYDRATE_REINTENTOS: u32 = 240;
pub const REHYDRATE_ESPERA_MS: u64 = 500;

// Comprobaciones en compilacion: la espera entre intentos debe ser corta (el puerto no se
// abre hasta que acaba la rehidratacion) y el tope total, acotado. Con 4 x 30 s el puerto
// se abria 30 s tarde y el humo de CI lo cazo; volver a eso ya no compila.
const _: () = assert!(REHYDRATE_ESPERA_MS <= 1000);
const _: () = assert!(REHYDRATE_REINTENTOS as u64 * REHYDRATE_ESPERA_MS <= 130_000);
const _: () = assert!(REHYDRATE_REINTENTOS as u64 * REHYDRATE_ESPERA_MS >= 60_000);

/// An autonomous agent session — one per watcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub agent_id: String,
    pub started_at_unix: u64,
    pub last_heartbeat_unix: u64,
    pub responses_sent: u32,
    pub max_responses: u32,
    pub status: String,
}

/// Global registry for autonomous agent watchers.
#[derive(Clone)]
pub struct AgentRegistry {
    pub active: Arc<AtomicBool>,
    pub sessions: Arc<dashmap::DashMap<String, AgentSession>>,
    pub max_responses: Arc<dashmap::DashMap<String, u32>>,
    pub ttl_secs: u64,
    /// T-DSH-152: handle opcional a SilvaDB para persistir las sesiones en
    /// `silva.db` (tabla aditiva `agent_sessions`) y que sobrevivan al
    /// reinicio del kernel. `None` en los estados de test que no la necesitan.
    silva: Arc<std::sync::Mutex<Option<Arc<SilvaDB>>>>,
}

impl AgentRegistry {
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            sessions: Arc::new(dashmap::DashMap::new()),
            max_responses: Arc::new(dashmap::DashMap::new()),
            ttl_secs,
            silva: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// T-DSH-152: enlaza el registro con SilvaDB (lo llama el builder de
    /// `HttpState` en produccion, y los tests que quieren persistencia).
    pub fn set_silva(&self, silva: Arc<SilvaDB>) {
        if let Ok(mut guard) = self.silva.lock() {
            *guard = Some(silva);
        }
    }

    fn silva_handle(&self) -> Option<Arc<SilvaDB>> {
        self.silva.lock().ok().and_then(|guard| guard.clone())
    }

    /// T-DSH-152: escribe (upsert) la sesion en `agent_sessions`. Un fallo se
    /// registra y no rompe la respuesta: la sesion sigue viva en memoria.
    pub async fn persist_session(&self, session: &AgentSession) {
        let Some(silva) = self.silva_handle() else {
            return;
        };
        let conn = silva.conn.lock().await;
        if let Err(e) = conn.execute(
            "INSERT INTO agent_sessions
                (agent_id, started_at_unix, last_heartbeat_unix, responses_sent, max_responses, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, datetime('now'))
             ON CONFLICT(agent_id) DO UPDATE SET
                started_at_unix = excluded.started_at_unix,
                last_heartbeat_unix = excluded.last_heartbeat_unix,
                responses_sent = excluded.responses_sent,
                max_responses = excluded.max_responses,
                status = excluded.status,
                updated_at = datetime('now')",
            rusqlite::params![
                session.agent_id,
                session.started_at_unix as i64,
                session.last_heartbeat_unix as i64,
                session.responses_sent as i64,
                session.max_responses as i64,
                session.status,
            ],
        ) {
            tracing::warn!("T-DSH-152: no se pudo persistir la sesion de agente: {e}");
        }
    }

    /// T-DSH-152: recarga en memoria las sesiones persistidas. Lo llama el
    /// arranque del kernel (tras construir `HttpState`); devuelve cuantas
    /// sesiones se recuperaron. Sin SilvaDB enlazada es un no-op.
    pub async fn rehydrate(&self) -> anyhow::Result<usize> {
        let Some(silva) = self.silva_handle() else {
            return Ok(0);
        };
        // U-KERNEL-COLGADO-R3 (b, lote 51): etiqueta para el perro guardian.
        silva.set_op_label("rehydrate");
        let loaded: Vec<AgentSession> = {
            let conn = silva.conn.lock().await;
            let mut stmt = conn.prepare(
                "SELECT agent_id, started_at_unix, last_heartbeat_unix,
                        responses_sent, max_responses, status
                 FROM agent_sessions",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(AgentSession {
                    agent_id: row.get(0)?,
                    started_at_unix: row.get::<_, i64>(1)? as u64,
                    last_heartbeat_unix: row.get::<_, i64>(2)? as u64,
                    responses_sent: row.get::<_, i64>(3)? as u32,
                    max_responses: row.get::<_, i64>(4)? as u32,
                    status: row.get(5)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let count = loaded.len();
        for session in loaded {
            self.max_responses
                .insert(session.agent_id.clone(), session.max_responses);
            self.sessions.insert(session.agent_id.clone(), session);
        }
        if self.sessions.iter().any(|entry| entry.status == "active") {
            self.active.store(true, Ordering::Release);
        }
        Ok(count)
    }

    /// U-KERNEL-COLGADO-R3 (a, lote 51): rehidratacion ACOTADA. La variante
    /// rehydrate() espera sin tope el candado unico de silva y, llamada desde la
    /// construccion de HttpState (http/mod.rs), retrasaba la apertura del puerto
    /// (arranque fallido del 14-dic: 14 min sin puerto). Esta variante intenta el
    /// candado sin bloquear y reintenta `retries` veces con `delay`: nunca supera
    /// ~retries*delay y nunca deja una tarea esperando el candado indefinidamente
    /// (mismo patron de load_sessions_if_free_with_retry).
    /// Reintentos y espera entre ellos de la rehidratacion de arranque. El tope total
    /// (reintentos x espera = 120 s) acota el hueco antes de abrir el puerto, pero la
    /// espera entre intentos debe ser CORTA: con 4 x 30 s el puerto se abria 30 s tarde
    /// en cuanto el candado estaba ocupado al primer intento (lo cazo el humo de CI).
    pub async fn rehydrate_if_free_with_retry(
        &self,
        retries: u32,
        delay: std::time::Duration,
    ) -> anyhow::Result<usize> {
        let Some(silva) = self.silva_handle() else {
            return Ok(0);
        };
        silva.set_op_label("rehydrate");
        let mut intento = 0u32;
        loop {
            match silva.conn.try_lock() {
                Ok(conn) => {
                    let mut stmt = conn.prepare(
                        "SELECT agent_id, started_at_unix, last_heartbeat_unix, responses_sent, max_responses, status FROM agent_sessions",
                    )?;
                    let rows = stmt.query_map([], |row| {
                        Ok(AgentSession {
                            agent_id: row.get(0)?,
                            started_at_unix: row.get::<_, i64>(1)? as u64,
                            last_heartbeat_unix: row.get::<_, i64>(2)? as u64,
                            responses_sent: row.get::<_, i64>(3)? as u32,
                            max_responses: row.get::<_, i64>(4)? as u32,
                            status: row.get(5)?,
                        })
                    })?;
                    let loaded: Vec<AgentSession> = rows.collect::<Result<Vec<_>, _>>()?;
                    let count = loaded.len();
                    for session in loaded {
                        self.max_responses.insert(session.agent_id.clone(), session.max_responses);
                        self.sessions.insert(session.agent_id.clone(), session);
                    }
                    if self.sessions.iter().any(|entry| entry.status == "active") {
                        self.active.store(true, Ordering::Release);
                    }
                    return Ok(count);
                }
                Err(_ocupado) if intento < retries => {
                    intento += 1;
                    tracing::warn!("T-DSH-152: candado de silva ocupado; rehidratacion reintento {intento}/{retries} en {delay:?}");
                    tokio::time::sleep(delay).await;
                }
                Err(_) => {
                    anyhow::bail!("candado de silva ocupado: rehidratacion de sesiones de agente agotada tras {retries} reintentos");
                }
            }
        }
    }

    pub fn is_session_valid(&self, agent_id: &str) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let Some(entry) = self.sessions.get(agent_id) else {
            return false;
        };
        if entry.status != "active" {
            return false;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now > entry.started_at_unix + self.ttl_secs {
            return false;
        }
        if entry.responses_sent >= entry.max_responses {
            return false;
        }
        true
    }
}

#[derive(Deserialize)]
pub struct StartSessionRequest {
    pub agent_id: String,
    #[serde(default = "default_max_responses")]
    pub max_responses: u32,
}

fn default_max_responses() -> u32 { 50 }

#[derive(Deserialize)]
pub struct StopSessionRequest {
    pub agent_id: String,
}

#[derive(Deserialize)]
pub struct HeartbeatRequest {
    pub agent_id: String,
}

#[derive(Serialize)]
pub struct StatsResponse {
    pub active: bool,
    pub ttl_secs: u64,
    pub session_count: usize,
    pub sessions: Vec<AgentSummary>,
}

#[derive(Serialize)]
pub struct AgentSummary {
    pub agent_id: String,
    pub status: String,
    pub responses_sent: u32,
    pub max_responses: u32,
    pub uptime_secs: u64,
}

/// POST /api/v1/agents/session/start
pub async fn agent_session_start_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<StartSessionRequest>,
) -> axum::response::Response {
    if req.agent_id.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "agent_id is required"
        }))).into_response();
    }

    // RUNTIME-CARDS + U-RT-ALTA (T7150): el owner se valida ANTES de crear la
    // sesion (si no, un intento denegado dejaria una sesion huerfana insertada).
    let caller = super::api_agent_cards::caller_identity();
    if caller.bound_agent_id.is_empty() && !caller.is_operator {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({
            "error": "this token has no ACL agent identity for card writes"
        }))).into_response();
    }
    // F2 (deep2): un token de agente solo abre sesion para SI MISMO.
    if !caller.is_operator && !caller.bound_agent_id.is_empty() && !crate::transport::http::auth::principal::same_agent_id(&req.agent_id, &caller.bound_agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({
            "error": "session agent_id must match the token identity"
        }))).into_response();
    }
    let card_link = state.agent_cards.card_for_agent(&req.agent_id).ok().flatten();
    if !caller.is_operator
        && let Some(card_id) = &card_link
    {
        let owner = state.agent_cards.owner_of(card_id).ok().flatten().unwrap_or_default();
        let forbidden = owner.is_empty() || owner == "operator" || !crate::transport::http::auth::principal::same_agent_id(&owner, &caller.bound_agent_id);
        if forbidden {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "this card belongs to another owner"
            }))).into_response();
        }
    }

    if state.agent_registry.sessions.contains_key(&req.agent_id) {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("session already exists for agent '{}'", req.agent_id)
        }))).into_response();
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let session = AgentSession {
        agent_id: req.agent_id.clone(),
        started_at_unix: now,
        last_heartbeat_unix: now,
        responses_sent: 0,
        max_responses: req.max_responses,
        status: "active".to_string(),
    };

    state.agent_registry.max_responses.insert(req.agent_id.clone(), req.max_responses);
    state.agent_registry.sessions.insert(req.agent_id.clone(), session.clone());
    state.agent_registry.active.store(true, Ordering::Release);
    // T-DSH-152: persistir para sobrevivir al reinicio del kernel.
    state.agent_registry.persist_session(&session).await;

    // RUNTIME-CARDS: la sesion se apunta en la card (el dueño ya se valido ANTES).
    if let Some(card_id) = card_link {
        let _ = state.agent_cards.open_session(&card_id, &req.agent_id, &req.agent_id, now, None, None);
    }

    (StatusCode::OK, Json(serde_json::json!({
        "session_id": req.agent_id.clone(),
        "agent_id": req.agent_id,
        "status": "active",
        "max_responses": req.max_responses,
        "ttl_secs": state.agent_registry.ttl_secs,
    }))).into_response()
}

/// POST /api/v1/agents/session/stop
pub async fn agent_session_stop_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<StopSessionRequest>,
) -> axum::response::Response {
    // F3 (deep2): stop con las mismas reglas que start (401/F2/owner).
    let caller = super::api_agent_cards::caller_identity();
    if caller.bound_agent_id.is_empty() && !caller.is_operator {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({
            "error": "this token has no ACL agent identity for card writes"
        }))).into_response();
    }
    if !caller.is_operator && !caller.bound_agent_id.is_empty() && !crate::transport::http::auth::principal::same_agent_id(&req.agent_id, &caller.bound_agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({
            "error": "session agent_id must match the token identity"
        }))).into_response();
    }
    if !caller.is_operator
        && let Ok(Some(card_id)) = state.agent_cards.card_for_agent(&req.agent_id)
    {
        let owner = state.agent_cards.owner_of(&card_id).ok().flatten().unwrap_or_default();
        let forbidden = owner.is_empty() || owner == "operator" || !crate::transport::http::auth::principal::same_agent_id(&owner, &caller.bound_agent_id);
        if forbidden {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "this card belongs to another owner"
            }))).into_response();
        }
    }
    let mut entry = match state.agent_registry.sessions.get_mut(&req.agent_id) {
        Some(e) => e,
        None => return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("no session found for agent '{}'", req.agent_id)
        }))).into_response(),
    };

    entry.status = "stopped".to_string();
    let persisted = entry.clone();
    drop(entry);

    let has_active = state.agent_registry.sessions.iter().any(|s| s.status == "active");
    if !has_active {
        state.agent_registry.active.store(false, Ordering::Release);
    }
    // T-DSH-152: persistir el estado "stopped".
    state.agent_registry.persist_session(&persisted).await;

    // RUNTIME-CARDS: al desconectar, cierra la sesion en su card.
    let stop_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Ok(Some(card_id)) = state.agent_cards.card_for_agent(&req.agent_id) {
        let _ = state.agent_cards.close_session(&card_id, &req.agent_id, stop_now);
    }

    (StatusCode::OK, Json(serde_json::json!({
        "status": "stopped",
        "agent_id": req.agent_id
    }))).into_response()
}

/// GET /api/v1/agents/session
pub async fn agent_session_list_handler(
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let agents: Vec<AgentSession> = state.agent_registry.sessions.iter()
        .map(|entry| {
            let mut s = entry.clone();
            if s.status == "active" && now > s.started_at_unix + state.agent_registry.ttl_secs {
                s.status = "expired".to_string();
            }
            s
        })
        .collect();

    (StatusCode::OK, Json(serde_json::json!({ "sessions": agents })))
}

/// GET /api/v1/agents/stats
pub async fn agent_stats_handler(
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let sessions: Vec<AgentSummary> = state.agent_registry.sessions.iter()
        .map(|entry| {
            let uptime = now.saturating_sub(entry.started_at_unix);
            AgentSummary {
                agent_id: entry.agent_id.clone(),
                status: entry.status.clone(),
                responses_sent: entry.responses_sent,
                max_responses: entry.max_responses,
                uptime_secs: uptime,
            }
        })
        .collect();

    (StatusCode::OK, Json(serde_json::json!(StatsResponse {
        active: state.agent_registry.active.load(Ordering::Acquire),
        ttl_secs: state.agent_registry.ttl_secs,
        session_count: sessions.len(),
        sessions,
    })))
}

/// POST /api/v1/agents/heartbeat
pub async fn agent_heartbeat_handler(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<HeartbeatRequest>,
) -> axum::response::Response {
    // A-09: heartbeat solo de la sesión propia u operador.
    let principal = crate::transport::http::auth::Principal::capture();
    if !principal.owns_agent_resource(&req.agent_id) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "access_denied"}))).into_response();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut entry = match state.agent_registry.sessions.get_mut(&req.agent_id) {
        Some(e) => e,
        None => return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("no session found for agent '{}'", req.agent_id)
        }))).into_response(),
    };

    if entry.status != "active" {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("session '{}' is not active (status={})", req.agent_id, entry.status)
        }))).into_response();
    }

    if now > entry.started_at_unix + state.agent_registry.ttl_secs {
        entry.status = "expired".to_string();
        let persisted = entry.clone();
        drop(entry);
        state.agent_registry.persist_session(&persisted).await;
        return (StatusCode::GONE, Json(serde_json::json!({
            "error": "session TTL expired",
            "status": "expired",
            "agent_id": req.agent_id,
        }))).into_response();
    }

    if entry.responses_sent >= entry.max_responses {
        entry.status = "stopped".to_string();
        let persisted = entry.clone();
        drop(entry);
        state.agent_registry.persist_session(&persisted).await;
        return (StatusCode::GONE, Json(serde_json::json!({
            "error": "max_responses budget exhausted",
            "status": "stopped",
            "agent_id": req.agent_id,
        }))).into_response();
    }

    entry.last_heartbeat_unix = now;
    let persisted = entry.clone();
    drop(entry);
    // T-DSH-152: persistir el heartbeat para sobrevivir al reinicio.
    state.agent_registry.persist_session(&persisted).await;

    (StatusCode::OK, Json(serde_json::json!({
        "status": "ok",
        "active": state.agent_registry.active.load(Ordering::Acquire),
        "agent_id": req.agent_id,
        "responses_sent": persisted.responses_sent,
        "max_responses": persisted.max_responses,
        "ttl_remaining_secs": (persisted.started_at_unix + state.agent_registry.ttl_secs).saturating_sub(now),
    }))).into_response()
}

#[derive(Deserialize, Default)]
pub struct WhoamiQuery {
    pub agent_id: Option<String>,
    pub timezone: Option<String>,
}

/// GET /api/v1/whoami (read-only identity inspection, symmetric with tylluan_do whoami).
pub async fn whoami_handler(
    State(state): State<Arc<HttpState>>,
    axum::extract::Query(q): axum::extract::Query<WhoamiQuery>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    // A-09: binding manda; X-Agent-Id no reclama identidad vinculada
    // (handle_kernel_tool además corta la suplantación y exige reader+).
    let principal = crate::transport::http::auth::Principal::capture();
    let declared = q.agent_id
        .or_else(|| {
            headers.get("X-Agent-Id")
                .or_else(|| headers.get("x-agent-id"))
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        });
    let agent_id = principal.effective_agent_id(declared.as_deref());

    let server_arc = match state.server.as_ref() {
        Some(s) => s,
        None => return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
            "error": "Sovereign server not initialized"
        }))).into_response(),
    };

    let server = server_arc.read().await;
    let mut args = serde_json::Map::new();
    args.insert("agent_id".to_string(), serde_json::Value::String(agent_id));
    if let Some(tz) = q.timezone {
        args.insert("timezone".to_string(), serde_json::Value::String(tz));
    }

    match server.handle_kernel_tool("whoami", Some(args)).await {
        Ok(res) => {
            let is_error = res.is_error.unwrap_or(false);
            let text = res.content.iter()
                .find_map(|c| c.as_text().map(|t| t.text.as_str()))
                .unwrap_or("{}");
            let val: serde_json::Value = serde_json::from_str(text)
                .unwrap_or_else(|_| serde_json::json!({ "raw": text }));
            if is_error {
                (StatusCode::BAD_REQUEST, Json(val)).into_response()
            } else {
                (StatusCode::OK, Json(val)).into_response()
            }
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.to_string()
        }))).into_response(),
    }
}

#[cfg(test)]
mod r3_tests {
    use super::*;

    // ── U-KERNEL-COLGADO-R3 (a): reintento de rehydrate ──
    // MUTACION: anular el guard de reintentos deja este test en rojo
    // (devolveria Err con el candado ocupado sin esperar).
    #[tokio::test(flavor = "multi_thread")]
    async fn el_reintento_de_rehydrate_recupera_el_candado_libre() {
        let reg = AgentRegistry::new(7200);
        let silva = std::sync::Arc::new(crate::memory::silva::SilvaDB::open(":memory:").expect("db"));
        {
            let c = silva.conn.lock().await;
            c.execute_batch(
                "CREATE TABLE agent_sessions (agent_id TEXT PRIMARY KEY, started_at_unix INTEGER, last_heartbeat_unix INTEGER, responses_sent INTEGER, max_responses INTEGER, status TEXT)",
            ).unwrap();
        }
        reg.set_silva(std::sync::Arc::clone(&silva));
        let candado = std::sync::Arc::clone(&silva.conn).lock_owned().await;
        let reg2 = std::sync::Arc::new(reg);
        let h = tokio::spawn(async move {
            reg2.rehydrate_if_free_with_retry(2, std::time::Duration::from_millis(100)).await
        });
        // t≈120ms: los intentos 1 (t0) y 2 (t100) caen con el candado ocupado;
        // al soltarlo, el intento 3 (t≈200ms) prospera.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        drop(candado);
        let r = h.await.expect("la tarea de rehidratacion no debe paniquear");
        assert!(r.is_ok(), "el reintento debe prosperar al liberarse el candado: {:?}", r.err());
    }

    // ── U-KERNEL-COLGADO-R3 (b): probe_conn ve el candado ocupado y su etiqueta ──
    // MUTACION: hacer que probe_conn devuelva siempre libre deja este test en rojo.
    #[tokio::test(flavor = "multi_thread")]
    async fn probe_conn_detecta_el_candado_ocupado_y_su_etiqueta() {
        let silva = std::sync::Arc::new(crate::memory::silva::SilvaDB::open(":memory:").expect("db"));
        silva.set_op_label("prueba_x");
        let (libre_antes, op, _) = silva.probe_conn();
        assert!(libre_antes, "sin nadie reteniendo, el candado esta libre");
        assert_eq!(op, "prueba_x");
        let candado = std::sync::Arc::clone(&silva.conn).lock_owned().await;
        let (libre, op2, _) = silva.probe_conn();
        drop(candado);
        assert!(!libre, "con el candado retenido probe_conn debe verlo ocupado");
        assert_eq!(op2, "prueba_x");
    }
}