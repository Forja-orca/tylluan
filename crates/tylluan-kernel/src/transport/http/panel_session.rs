//! Oleada 2 bloque 1 — sesion del panel con cookie HttpOnly.
//!
//! Antes: el token maestro vivia en `sessionStorage`, legible por
//! cualquier JS del origen (un XSS lo leia y se lo llevaba). Ahora el
//! panel hace login una vez con el token, el kernel emite una cookie
//! de sesion `HttpOnly; SameSite=Strict; Path=/` (tower-sessions, MIT)
//! y el token maestro no vuelve a tocar el navegador: ni
//! sessionStorage, ni localStorage, ni memoria JS tras el login.
//! Un XSS ya no puede leer la credencial; como mucho puede llamar a
//! la API desde la pagina mientras la sesion vive, que es el limite
//! honesto de toda sesion web.
//!
//! Piezas:
//! - [`SqliteSessionStore`]: `SessionStore` propio sobre rusqlite
//!   (MIT). Guarda el SHA-256 del id de sesion, nunca el id en claro:
//!   robar la base no da sesiones vivas. Sesion revocable de verdad:
//!   borrar la fila la mata al instante (logout / revoke-all).
//! - Login/me/logout/revoke-all en `/api/v1/panel/session/*`.
//! - CSRF: la cookie es ambiente, asi que las peticiones mutantes
//!   autenticadas solo por cookie exigen `X-CSRF-Token` (token por
//!   sesion guardado en el servidor, entregado al panel en memoria).
//!   El Origin lo valida el guard REST mutante SOLO si la peticion lo
//!   trae (presente y no permitido = 403; ausente pasa: no se exige
//!   Origin, clientes sin navegador no lo mandan).
//! - TTL: `ttl_hours` es de INACTIVIDAD (Expiry::OnInactivity), sin TTL
//!   absoluto: el uso renueva y una sesion activa puede vivir sin tope
//!   hasta logout/revoke-all. `created_unix` se guarda pero no caduca. El bearer por cabecera no es
//!   ambiente y no lleva CSRF: agentes y curl no notan nada.
//!
//! Interruptores del operador (`[security.panel_session]`, ver
//! `config::PanelSessionConfig`): `enabled` (default true),
//! `ttl_hours` (12), `cookie_secure` (false, panel local http),
//! `csrf_protection` (true). Apagar la sesion no bloquea el uso
//! normal: el bearer sigue valiendo siempre.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use tower_sessions::{
    Session,
    session::{Id, Record},
    session_store::{Error as StoreError, Result as StoreResult, SessionStore},
};

use crate::security::guard::ExecutionGuard;
use crate::transport::http::HttpState;
use crate::transport::http::auth::{AclAuthKind, current_auth_kind};

/// Nombre de la cookie de sesion del panel.
pub const PANEL_SESSION_COOKIE: &str = "tylluan_panel_session";
/// Cabecera CSRF que el panel manda en peticiones mutantes por cookie.
pub const CSRF_HEADER: &str = "x-csrf-token";

const KEY_OPERATOR: &str = "operator";
const KEY_CSRF: &str = "csrf_token";
const KEY_CREATED_UNIX: &str = "created_unix";

fn hash_session_id(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Datos de una sesion del panel ya validada contra el store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelSessionData {
    pub csrf_token: String,
    pub created_unix: i64,
}

/// `SessionStore` propio sobre rusqlite. Clonable (Arc interno): la
/// capa de tower-sessions y el middleware comparten el mismo store.
#[derive(Clone)]
pub struct SqliteSessionStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
    /// TTL absoluto en segundos desde `created_unix`; `None` = sin tope
    /// (operador puso `absolute_ttl_hours = 0`).
    absolute_ttl_secs: Option<i64>,
}

impl std::fmt::Debug for SqliteSessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteSessionStore").finish_non_exhaustive()
    }
}

impl Default for SqliteSessionStore {
    /// Store en memoria: tests y degradacion si el fichero no abre
    /// (el login sigue funcionando en el proceso; el bearer nunca
    /// depende de esto).
    fn default() -> Self {
        Self::open_in_memory().expect("sqlite en memoria para sesiones del panel")
    }
}

impl SqliteSessionStore {
    pub fn open_in_memory() -> anyhow::Result<Self> {
        let conn = rusqlite::Connection::open_in_memory()?;
        Self::init(conn)
    }

    pub fn open(path: &std::path::Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // Debe pasar por el chokepoint de cifrado en reposo (config::open_db,
        // SECURITY.md:56 / claim encrypt-at-rest-single-choke-point): esta BD
        // guarda ids de sesión, roles y tokens CSRF en el data dir. Con
        // encrypt_at_rest=true un `Connection::open` directo la crearía en
        // claro; open_db aplica la clave SQLCipher primero, migra una base
        // en claro previa y, si el binario no soporta cifrado, falla
        // (fail-closed) y el llamador degrada a memoria.
        let conn = crate::config::open_db(path)?;
        Self::init(conn)
    }

    fn init(conn: rusqlite::Connection) -> anyhow::Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS panel_sessions (
                id_hash TEXT PRIMARY KEY,
                data TEXT NOT NULL,
                expiry_unix INTEGER NOT NULL
            );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            absolute_ttl_secs: Some(168 * 3600),
        })
    }

    /// Fija el TTL absoluto desde config (`None` = sin tope, decisión
    /// del operador). Se lee al construir el router: cambiarlo pide
    /// reiniciar, igual que `ttl_hours`.
    pub fn with_absolute_ttl_hours(mut self, hours: Option<u64>) -> Self {
        self.absolute_ttl_secs = hours.map(|h| (h as i64).saturating_mul(3600));
        self
    }

    fn absolute_expired(&self, data: &HashMap<String, serde_json::Value>) -> bool {
        let Some(ttl) = self.absolute_ttl_secs else { return false };
        // Sesiones antiguas sin created_unix: manda el TTL de
        // inactividad (no se echa a nadie por un campo que no existía).
        let Some(created) = data.get(KEY_CREATED_UNIX).and_then(|v| v.as_i64()) else {
            return false;
        };
        created.saturating_add(ttl) <= now_unix()
    }

    fn load_record(&self, id: &Id) -> StoreResult<Option<Record>> {
        let conn = self.conn.lock().map_err(|e| StoreError::Backend(e.to_string()))?;
        let row = conn.query_row(
            "SELECT data, expiry_unix FROM panel_sessions WHERE id_hash = ?1",
            rusqlite::params![hash_session_id(&id.to_string())],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        );
        match row {
            Ok((data, expiry_unix)) => {
                if expiry_unix <= now_unix() {
                    // Caducada: se borra y no autentica. Nunca se
                    // resucita una sesion vencida.
                    let _ = conn.execute(
                        "DELETE FROM panel_sessions WHERE id_hash = ?1",
                        rusqlite::params![hash_session_id(&id.to_string())],
                    );
                    return Ok(None);
                }
                let data: HashMap<String, serde_json::Value> = serde_json::from_str(&data)
                    .map_err(|e| StoreError::Decode(e.to_string()))?;
                if self.absolute_expired(&data) {
                    let _ = conn.execute(
                        "DELETE FROM panel_sessions WHERE id_hash = ?1",
                        rusqlite::params![hash_session_id(&id.to_string())],
                    );
                    return Ok(None);
                }
                let expiry_date = time::OffsetDateTime::from_unix_timestamp(expiry_unix)
                    .map_err(|e| StoreError::Decode(e.to_string()))?;
                Ok(Some(Record { id: *id, data, expiry_date }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StoreError::Backend(e.to_string())),
        }
    }

    /// Valida el valor de cookie contra el store. `None` si no existe,
    /// caduco, fue revocada o no es una sesion de operador.
    pub fn lookup_operator(&self, cookie_value: &str) -> Option<PanelSessionData> {
        let id = Id::from_str(cookie_value.trim()).ok()?;
        let record = self.load_record(&id).ok()??;
        if record.data.get(KEY_OPERATOR).and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let csrf_token = record.data.get(KEY_CSRF)?.as_str()?.to_string();
        if csrf_token.is_empty() {
            return None;
        }
        let created_unix = record
            .data
            .get(KEY_CREATED_UNIX)
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        Some(PanelSessionData { csrf_token, created_unix })
    }

    /// Revoca una sesion por su valor de cookie. `true` si existia.
    pub fn revoke_cookie(&self, cookie_value: &str) -> bool {
        let Ok(id) = Id::from_str(cookie_value.trim()) else {
            return false;
        };
        let Ok(conn) = self.conn.lock() else { return false };
        conn.execute(
            "DELETE FROM panel_sessions WHERE id_hash = ?1",
            rusqlite::params![hash_session_id(&id.to_string())],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    /// Revoca todas las sesiones del panel (boton de panico del
    /// operador). Devuelve cuantas habia.
    pub fn revoke_all(&self) -> usize {
        let Ok(conn) = self.conn.lock() else { return 0 };
        conn.execute("DELETE FROM panel_sessions", []).unwrap_or(0)
    }

    /// Sesiones vivas (sin caducar), para tests y diagnostico.
    pub fn count_active(&self) -> usize {
        let Ok(conn) = self.conn.lock() else { return 0 };
        conn.query_row(
            "SELECT COUNT(*) FROM panel_sessions WHERE expiry_unix > ?1",
            rusqlite::params![now_unix()],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| n.max(0) as usize)
        .unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl SessionStore for SqliteSessionStore {
    async fn save(&self, record: &Record) -> StoreResult<()> {
        let data =
            serde_json::to_string(&record.data).map_err(|e| StoreError::Encode(e.to_string()))?;
        // La fila nunca vive más allá del TTL absoluto, aunque el uso
        // renueve el de inactividad.
        let expiry_unix = match (self.absolute_ttl_secs,
            record.data.get(KEY_CREATED_UNIX).and_then(|v| v.as_i64())) {
            (Some(ttl), Some(created)) => record
                .expiry_date
                .unix_timestamp()
                .min(created.saturating_add(ttl)),
            _ => record.expiry_date.unix_timestamp(),
        };
        let conn = self.conn.lock().map_err(|e| StoreError::Backend(e.to_string()))?;
        conn.execute(
            "INSERT INTO panel_sessions (id_hash, data, expiry_unix) VALUES (?1, ?2, ?3)
             ON CONFLICT(id_hash) DO UPDATE SET data = excluded.data, expiry_unix = excluded.expiry_unix",
            rusqlite::params![
                hash_session_id(&record.id.to_string()),
                data,
                expiry_unix
            ],
        )
        .map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(())
    }

    async fn load(&self, session_id: &Id) -> StoreResult<Option<Record>> {
        self.load_record(session_id)
    }

    async fn delete(&self, session_id: &Id) -> StoreResult<()> {
        let conn = self.conn.lock().map_err(|e| StoreError::Backend(e.to_string()))?;
        conn.execute(
            "DELETE FROM panel_sessions WHERE id_hash = ?1",
            rusqlite::params![hash_session_id(&session_id.to_string())],
        )
        .map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(())
    }
}

/// Valor de la cookie de sesion en la peticion, si viene.
pub fn panel_session_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        if let Some((name, value)) = pair.trim().split_once('=')
            && name.trim() == PANEL_SESSION_COOKIE
        {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// CSRF de una peticion mutante autenticada por cookie: la cabecera
/// debe igualar (tiempo constante) el token guardado en la sesion.
/// El Origin lo juzga el guard REST mutante solo si viene presente.
pub fn csrf_ok(headers: &HeaderMap, session: &PanelSessionData) -> bool {
    match headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) {
        Some(presented) => ExecutionGuard::secure_compare(presented.trim(), &session.csrf_token),
        None => false,
    }
}

fn random_hex_32() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(serde::Deserialize)]
pub struct LoginRequest {
    pub token: String,
}

/// `POST /api/v1/panel/session/login` (publica con auth propia: el
/// token maestro en el cuerpo, comparado en tiempo constante, con
/// rate limit de superficie publica). Emite la cookie HttpOnly y
/// devuelve solo el token CSRF; el maestro no vuelve al navegador.
pub async fn login_handler(
    State(state): State<Arc<HttpState>>,
    session: Session,
    Json(body): Json<LoginRequest>,
) -> Response {
    let (enabled, ttl_hours, absolute_ttl_hours) = {
        let config = state.config.read().await;
        (
            config.security.panel_session.enabled,
            config.security.panel_session.ttl_hours_clamped(),
            config.security.panel_session.absolute_ttl_hours_clamped(),
        )
    };
    if !enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "panel_session_disabled",
                "message": "El login del panel por cookie esta apagado por el operador ([security.panel_session] enabled = false en tylluan.toml). El token Bearer por cabecera sigue valiendo para agentes y curl."
            })),
        )
            .into_response();
    }
    let Some(expected) = state.auth_token.as_deref().filter(|t| !t.is_empty()) else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "no_master_token",
                "message": "Este kernel no tiene token maestro configurado (dev_mode local): el panel no necesita sesion."
            })),
        )
            .into_response();
    };
    if !ExecutionGuard::secure_compare(body.token.trim(), expected) {
        tracing::warn!("panel session: login rechazado (token maestro incorrecto)");
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "invalid_token",
                "message": "Token maestro incorrecto. Es el de tu fichero .tylluan-token."
            })),
        )
            .into_response();
    }

    start_operator_session(&session, ttl_hours, absolute_ttl_hours).await
}

/// Emite la sesion de operador: cookie HttpOnly + token CSRF. Es la UNICA
/// emision de sesion: la usan el login con token maestro y el
/// emparejamiento por codigo (`pairing.rs`), asi ninguno puede divergir
/// del otro (id nuevo, CSRF, TTL).
pub(crate) async fn start_operator_session(
    session: &Session,
    ttl_hours: u64,
    absolute_ttl_hours: Option<u64>,
) -> Response {
    // Id nuevo antes de guardar identidad: una sesion fijada por un
    // tercero no se convierte en sesion de operador.
    if let Err(e) = session.cycle_id().await {
        tracing::warn!("panel session: cycle_id fallo: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "session_error" })),
        )
            .into_response();
    }
    let csrf_token = random_hex_32();
    let inserted = async {
        session.insert(KEY_OPERATOR, true).await?;
        session.insert(KEY_CSRF, csrf_token.clone()).await?;
        session.insert(KEY_CREATED_UNIX, now_unix()).await
    }
    .await;
    if let Err(e) = inserted {
        tracing::warn!("panel session: guardar sesion fallo: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "session_error" })),
        )
            .into_response();
    }
    tracing::info!("panel session: sesion de operador (cookie HttpOnly emitida)");
    // El cuerpo lleva el token CSRF: nunca cacheable por navegador/proxy.
    // MUTACION-TARGET: quitar esta cabecera pone rojo
    // panel_session_http::login_y_me_con_csrf_no_se_cachean.
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "ok": true,
            "auth_kind": "panel_session",
            "csrf_token": csrf_token,
            "ttl_hours": ttl_hours,
            "absolute_ttl_hours": absolute_ttl_hours,
        })),
    )
        .into_response()
}

/// `GET /api/v1/panel/session/me` (autenticada): quien eres y, si la
/// auth es por cookie, tu token CSRF para recuperar la sesion tras
/// recargar la pagina sin guardar nada en el navegador.
pub async fn me_handler(State(state): State<Arc<HttpState>>, headers: HeaderMap) -> Response {
    let kind = current_auth_kind();
    let csrf_token = if kind == Some(AclAuthKind::PanelSession) {
        panel_session_cookie(&headers)
            .and_then(|cookie| state.panel_sessions.lookup_operator(&cookie))
            .map(|data| data.csrf_token)
    } else {
        None
    };
    // Con cookie el cuerpo lleva el token CSRF: nunca cacheable.
    // MUTACION-TARGET: quitar esta cabecera pone rojo
    // panel_session_http::login_y_me_con_csrf_no_se_cachean.
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "authenticated": true,
            "auth_kind": match kind {
                Some(AclAuthKind::PanelSession) => "panel_session",
                Some(AclAuthKind::MasterToken) => "master_token",
                Some(AclAuthKind::DevBypass) => "dev_bypass",
                _ => "authenticated",
            },
            "csrf_token": csrf_token,
        })),
    )
        .into_response()
}

/// `POST /api/v1/panel/session/logout` (operador): revoca esta sesion
/// en el servidor al instante y limpia la cookie.
pub async fn logout_handler(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    session: Session,
) -> Response {
    if let Some(cookie) = panel_session_cookie(&headers) {
        state.panel_sessions.revoke_cookie(&cookie);
    }
    let _ = session.delete().await;
    Json(serde_json::json!({ "ok": true, "revoked": true })).into_response()
}

/// `POST /api/v1/panel/session/revoke-all` (operador): mata todas las
/// sesiones del panel. El bearer no se toca.
pub async fn revoke_all_handler(State(state): State<Arc<HttpState>>, session: Session) -> Response {
    let revoked = state.panel_sessions.revoke_all();
    let _ = session.delete().await;
    tracing::warn!("panel session: revoke-all del operador ({revoked} sesiones revocadas)");
    Json(serde_json::json!({ "ok": true, "revoked": revoked })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: Id, operator: bool, expiry_unix: i64) -> Record {
        let mut data = HashMap::new();
        data.insert(KEY_OPERATOR.to_string(), serde_json::json!(operator));
        data.insert(KEY_CSRF.to_string(), serde_json::json!("csrf-de-prueba"));
        data.insert(KEY_CREATED_UNIX.to_string(), serde_json::json!(now_unix()));
        Record {
            id,
            data,
            expiry_date: time::OffsetDateTime::from_unix_timestamp(expiry_unix).unwrap(),
        }
    }

    /// Oleada 4-D (A:C05): TTL absoluto — una sesión creada hace más
    /// del tope caduca aunque su expiry de inactividad siga vivo; la
    /// reciente pasa, y con el interruptor a 0 (sin tope) la antigua
    /// también pasa (decisión del operador).
    #[tokio::test]
    async fn oleada4d_ttl_absoluto_caduca_aunque_haya_actividad() {
        let store = SqliteSessionStore::open_in_memory().unwrap()
            .with_absolute_ttl_hours(Some(1));
        let id = Id::default();
        let mut rec = record(id, true, now_unix() + 12 * 3600);
        rec.data.insert(KEY_CREATED_UNIX.to_string(),
            serde_json::json!(now_unix() - 2 * 3600));
        store.save(&rec).await.unwrap();
        assert!(store.lookup_operator(&id.to_string()).is_none(),
            "creada hace 2 h con tope 1 h: caducada pese a inactividad viva");
        assert_eq!(store.count_active(), 0, "la fila caducada se borra");

        // Legítima reciente: pasa.
        let id2 = Id::default();
        store.save(&record(id2, true, now_unix() + 12 * 3600)).await.unwrap();
        assert!(store.lookup_operator(&id2.to_string()).is_some());

        // Interruptor a 0 (sin tope absoluto): la antigua pasa.
        let store_sin_tope = SqliteSessionStore::open_in_memory().unwrap()
            .with_absolute_ttl_hours(None);
        let id3 = Id::default();
        let mut rec3 = record(id3, true, now_unix() + 12 * 3600);
        rec3.data.insert(KEY_CREATED_UNIX.to_string(),
            serde_json::json!(now_unix() - 24 * 3600));
        store_sin_tope.save(&rec3).await.unwrap();
        assert!(store_sin_tope.lookup_operator(&id3.to_string()).is_some());
    }

    #[tokio::test]
    async fn store_guarda_hash_no_el_id_y_revoca_al_instante() {
        let store = SqliteSessionStore::default();
        let id = Id::default();
        store.save(&record(id, true, now_unix() + 3600)).await.unwrap();
        assert_eq!(store.count_active(), 1);

        // La fila guarda el hash, jamas el id que viaja en la cookie.
        {
            let conn = store.conn.lock().unwrap();
            let stored: String = conn
                .query_row("SELECT id_hash FROM panel_sessions", [], |r| r.get(0))
                .unwrap();
            assert_ne!(stored, id.to_string());
            assert_eq!(stored, hash_session_id(&id.to_string()));
            assert_eq!(stored.len(), 64);
        }

        let data = store.lookup_operator(&id.to_string()).expect("sesion viva");
        assert_eq!(data.csrf_token, "csrf-de-prueba");

        assert!(store.revoke_cookie(&id.to_string()));
        assert!(store.lookup_operator(&id.to_string()).is_none(), "revocada = muerta ya");
        assert_eq!(store.count_active(), 0);
    }

    #[tokio::test]
    async fn sesion_caducada_o_no_operador_no_autentica() {
        let store = SqliteSessionStore::default();
        let expired = Id::default();
        store.save(&record(expired, true, now_unix() - 10)).await.unwrap();
        assert!(store.lookup_operator(&expired.to_string()).is_none());

        let guest = Id::default();
        store.save(&record(guest, false, now_unix() + 3600)).await.unwrap();
        assert!(store.lookup_operator(&guest.to_string()).is_none());

        assert!(store.lookup_operator("no-es-un-id").is_none());
        assert!(store.lookup_operator("").is_none());
    }

    #[tokio::test]
    async fn revoke_all_mata_todas() {
        let store = SqliteSessionStore::default();
        for _ in 0..3 {
            store.save(&record(Id::default(), true, now_unix() + 3600)).await.unwrap();
        }
        assert_eq!(store.count_active(), 3);
        assert_eq!(store.revoke_all(), 3);
        assert_eq!(store.count_active(), 0);
    }

    #[test]
    fn csrf_exige_cabecera_exacta() {
        let data = PanelSessionData { csrf_token: "secreto-csrf".into(), created_unix: 0 };
        let mut headers = HeaderMap::new();
        assert!(!csrf_ok(&headers, &data), "sin cabecera no pasa");
        headers.insert(CSRF_HEADER, "otro".parse().unwrap());
        assert!(!csrf_ok(&headers, &data));
        headers.insert(CSRF_HEADER, "secreto-csrf".parse().unwrap());
        assert!(csrf_ok(&headers, &data));
    }

    #[test]
    fn cookie_se_parsea_entre_otras() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            format!("otra=1; {PANEL_SESSION_COOKIE}=abc123; mas=2").parse().unwrap(),
        );
        assert_eq!(panel_session_cookie(&headers).as_deref(), Some("abc123"));
        let vacias = HeaderMap::new();
        assert!(panel_session_cookie(&vacias).is_none());
    }
}
