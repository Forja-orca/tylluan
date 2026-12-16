use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::sync::{RwLock, oneshot};


static GRANT_REGISTRY: OnceLock<RwLock<GrantStore>> = OnceLock::new();
static GRANT_NOTIFIER: OnceLock<tokio::sync::broadcast::Sender<serde_json::Value>> = OnceLock::new();

pub type GrantId = String;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GrantLevel {
    #[serde(rename = "this_time")]
    ThisTime,
    #[serde(rename = "this_session")]
    ThisSession,
    #[serde(rename = "always_for_guild")]
    AlwaysForGuild,
}

impl GrantLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            GrantLevel::ThisTime => "this_time",
            GrantLevel::ThisSession => "this_session",
            GrantLevel::AlwaysForGuild => "always_for_guild",
        }
    }
}

pub struct GrantRequest {
    pub guild: String,
    pub tool_name: String,
    pub agent_id: String,
    /// K-01/K-02: clave de principal de la credencial que pidió el
    /// grant (no el nombre declarado). Vacío = origen interno/legado.
    pub author_principal: String,
    pub reason: String,
    pub arguments: serde_json::Map<String, serde_json::Value>,
    pub tx: oneshot::Sender<GrantLevel>,
    pub expires_at: tokio::time::Instant,
}

struct GrantStore {
    pending: HashMap<GrantId, GrantRequest>,
}

// M31-P2: Plan mode — stores resolved guild+tool+args for approval before execution
static PLAN_STORE: OnceLock<RwLock<HashMap<String, PendingPlan>>> = OnceLock::new();

/// D-30: los planes pendientes de aprobación sobreviven a un reinicio.
///
/// Antes vivían solo en memoria: un plan aprobado por el operador podía ejecutar
/// una herramienta que ya no existía, y uno **pendiente** desaparecía sin dejar
/// rastro (el operador no podía aprobarlo nunca y el agente no sabía por qué).
/// Ahora se persisten en `<data>/pending_plans.json` con escritura atómica
/// (tmp + rename, `0600` en Unix) y `init_plan_store` los recarga al arrancar.
///
/// Un plan caduca a las [`PLAN_TTL_SECS`]: una aprobación vieja no debe ejecutar
/// nada al día siguiente por un reinicio.
pub const PLANS_FILE: &str = "pending_plans.json";
pub const PLAN_TTL_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingPlan {
    pub guild: String,
    pub tool: String,
    pub args: serde_json::Map<String, serde_json::Value>,
    pub agent_id: String,
    pub intent: String,
    /// Segundos Unix de creación. K-03: `0` (legado sin campo) caduca,
    /// no es inmortal.
    #[serde(default)]
    pub created_at_unix: i64,
    /// Jose 2026-11-15: un plan puede quedar **en duda** (`hold`) sin aprobarse
    /// ni rechazarse. No consume el plan: sigue pendiente y escala al humano con
    /// lo que falta. `None` = nadie ha dudado de él.
    #[serde(default)]
    pub held: Option<HeldNote>,
    /// K-02: clave de principal de la credencial autora. Sin ella
    /// (planes legados), la aprobación por par exige identidad
    /// declarada distinta y riesgo bajo; con ella, dos `agent_id`
    /// Sybil de la misma credencial son el mismo autor.
    #[serde(default)]
    pub author_principal: Option<String>,
    /// K-03 (D8): SHA-256 del contenido exacto aprobado
    /// (guild+tool+args+autor+intent, JSON canonico). La aprobacion se
    /// liga a este hash: si el plan cambia entre la lista y la
    /// aprobacion, el hash no casa y no se ejecuta. Vacio = legado sin
    /// ligar: no se aprueba, caduca.
    #[serde(default)]
    pub content_hash: String,
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonical_json(&map[*k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        serde_json::Value::Array(items) => {
            format!("[{}]", items.iter().map(canonical_json).collect::<Vec<_>>().join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// K-03: hash canonico del contenido de un plan.
pub fn plan_content_hash(
    guild: &str,
    tool: &str,
    args: &serde_json::Map<String, serde_json::Value>,
    agent_id: &str,
    intent: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let args_value = serde_json::Value::Object(args.clone());
    let input = format!(
        "{guild}\0{tool}\0{}\0{agent_id}\0{intent}",
        canonical_json(&args_value)
    );
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

/// 1.3 (puerta de efectos): hash canonico de un grant de capacidades.
/// Liga la aprobacion del operador al efecto exacto que vio
/// (guild+tool+autor+principal+motivo+argumentos). Sin este hash, o con
/// otro, el grant NO se resuelve: aprobar a ciegas deja de existir.
pub fn grant_content_hash(req: &GrantRequest) -> String {
    use sha2::{Digest, Sha256};
    let args_value = serde_json::Value::Object(req.arguments.clone());
    let input = format!(
        "grant\0{}\0{}\0{}\0{}\0{}\0{}",
        req.guild,
        req.tool_name,
        req.agent_id,
        req.author_principal,
        req.reason,
        canonical_json(&args_value)
    );
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

impl PendingPlan {
    pub fn computed_hash(&self) -> String {
        plan_content_hash(&self.guild, &self.tool, &self.args, &self.agent_id, &self.intent)
    }
    /// K-03: caducado o no fiable. `created_at=0` (legado) y futuro
    /// lejano ya no son inmortales; sin hash ligado tampoco vale.
    pub fn is_expired_at(&self, now: i64) -> bool {
        self.content_hash.is_empty()
            || self.content_hash != self.computed_hash()
            || self.created_at_unix <= 0
            || self.created_at_unix > now + 300
            || now - self.created_at_unix > PLAN_TTL_SECS
    }
}

/// K-03: valores de args para quien aprueba, con secretos redactados.
/// El operador ya no aprueba a ciegas viendo solo el intent del autor.
pub fn args_preview(args: &serde_json::Map<String, serde_json::Value>) -> serde_json::Value {
    fn redact(key: &str, value: &serde_json::Value, depth: usize) -> serde_json::Value {
        let lower = key.to_ascii_lowercase();
        if ["token", "password", "secret", "api_key", "apikey", "authorization", "credential"]
            .iter()
            .any(|s| lower.contains(s))
        {
            return serde_json::json!("[redactado]");
        }
        match value {
            serde_json::Value::String(s) if s.chars().count() > 200 => {
                serde_json::json!(format!("{}...", s.chars().take(200).collect::<String>()))
            }
            serde_json::Value::Object(map) if depth < 3 => serde_json::Value::Object(
                map.iter().map(|(k, v)| (k.clone(), redact(k, v, depth + 1))).collect(),
            ),
            serde_json::Value::Array(items) if depth < 3 => {
                serde_json::Value::Array(items.iter().take(20).map(|v| redact(key, v, depth + 1)).collect())
            }
            other => other.clone(),
        }
    }
    serde_json::Value::Object(
        args.iter().map(|(k, v)| (k.clone(), redact(k, v, 0))).collect(),
    )
}

/// Marca de duda sobre un plan pendiente.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct HeldNote {
    /// Qué falta para poder juzgarlo (texto del agente o del revisor).
    pub reason: String,
    /// Segundos Unix en que se puso en duda.
    pub at_unix: i64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PendingPlansFile {
    version: u32,
    plans: HashMap<String, PendingPlan>,
}

/// Serializa las escrituras del fichero de planes (dos aprobaciones a la vez
/// compartirían el `.tmp` y una podría perder la otra).
static PLAN_PERSIST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Jose 2026-11-15: contadores de **criterio**, no de aprobación.
///
/// Si el único número que existe es «aprobaciones», el sistema empuja a aprobar.
/// Estos dos cuentan lo contrario: planes que alguien puso en duda y planes que
/// su propio autor retiró antes de que nadie los aprobara (eso es acierto, no
/// trabajo perdido).
static PLANS_HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PLANS_WITHDRAWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Directorio de datos para los planes.
///
/// Orden: `TYLLUAN_DATA_DIR`, `DATA_DIR` (tests y lanzadores) y, si no hay
/// variable, el `data/` del directorio de trabajo **solo si ya existe** — el
/// kernel lo crea con sus bases de datos, así que en un binario de test sin
/// entorno no se inventa un `data/` en la raíz del crate. Sin directorio, los
/// planes son solo de proceso (comportamiento anterior).
fn plans_dir() -> Option<PathBuf> {
    for key in ["TYLLUAN_DATA_DIR", "DATA_DIR"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    let fallback = PathBuf::from("data");
    fallback.is_dir().then_some(fallback)
}

fn plans_path() -> Option<PathBuf> {
    plans_dir().map(|dir| dir.join(PLANS_FILE))
}

#[cfg(unix)]
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(body.as_bytes())?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    std::fs::write(path, body)
}

fn load_plans() -> HashMap<String, PendingPlan> {
    let Some(path) = plans_path() else {
        return HashMap::new();
    };
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            tracing::warn!(
                "plan store: no se pudo leer {} ({e}); planes pendientes solo en memoria",
                path.display()
            );
            return HashMap::new();
        }
    };
    let parsed: PendingPlansFile = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(e) => {
            // No se borra ni se pisa: se ignora hasta que alguien lo mire.
            tracing::warn!(
                "plan store: {} ilegible ({e}); planes pendientes solo en memoria",
                path.display()
            );
            return HashMap::new();
        }
    };
    let now = now_unix();
    let before = parsed.plans.len();
    let plans: HashMap<String, PendingPlan> = parsed
        .plans
        .into_iter()
        .filter(|(_, plan)| !plan.is_expired_at(now))
        .collect();
    let expired = before - plans.len();
    if expired > 0 {
        tracing::info!("plan store: {expired} plan(es) caducado(s) al arrancar, descartados");
    }
    plans
}

fn persist_plans(plans: &HashMap<String, PendingPlan>) {
    let Some(path) = plans_path() else {
        return;
    };
    let _serialized = PLAN_PERSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        tracing::warn!("plan store: no se pudo crear {} ({e})", dir.display());
        return;
    }
    let body = match serde_json::to_string_pretty(&PendingPlansFile {
        version: 1,
        plans: plans.clone(),
    }) {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!("plan store: no se pudo serializar ({e})");
            return;
        }
    };
    let tmp = path.with_extension("json.tmp");
    match write_private(&tmp, &body).and_then(|_| std::fs::rename(&tmp, &path)) {
        Ok(()) => {}
        Err(e) => tracing::warn!(
            "plan store: no se pudo escribir {} ({e}); el plan vale solo en este proceso",
            path.display()
        ),
    }
}

/// Arranca el store de planes cargando los pendientes no caducados del disco.
pub fn init_plan_store() {
    PLAN_STORE.set(RwLock::new(load_plans())).ok();
}

pub async fn store_plan(id: &str, guild: &str, tool: &str, args: &serde_json::Value, agent_id: &str, intent: &str) -> bool {
    store_plan_with_principal(id, guild, tool, args, agent_id, intent, None).await
}

/// Como `store_plan`, ligando el plan a la credencial autora (K-02).
pub async fn store_plan_with_principal(
    id: &str,
    guild: &str,
    tool: &str,
    args: &serde_json::Value,
    agent_id: &str,
    intent: &str,
    author_principal: Option<&str>,
) -> bool {
    let store = PLAN_STORE.get_or_init(|| RwLock::new(HashMap::new()));
    let args_map = args.as_object().cloned().unwrap_or_default();
    let content_hash = plan_content_hash(guild, tool, &args_map, agent_id, intent);
    let snapshot = {
        let mut locked = store.write().await;
        // K-03: un id existente NO se sobrescribe; el plan que el
        // operador vio es el que se ejecuta o ninguno.
        if locked.contains_key(id) {
            return false;
        }
        locked.insert(id.to_string(), PendingPlan {
            guild: guild.to_string(),
            tool: tool.to_string(),
            args: args_map,
            agent_id: agent_id.to_string(),
            intent: intent.to_string(),
            created_at_unix: now_unix(),
            held: None,
            author_principal: author_principal.map(str::to_string),
            content_hash,
        });
        locked.clone()
    };
    persist_plans(&snapshot);
    true
}

pub async fn get_plan(id: &str) -> Option<PendingPlan> {
    let store = PLAN_STORE.get()?;
    // K-03: TTL comprobado en cada lectura, no solo al cargar de disco.
    let expired = {
        let locked = store.read().await;
        match locked.get(id) {
            None => return None,
            Some(plan) if plan.is_expired_at(now_unix()) => true,
            Some(plan) => return Some(plan.clone()),
        }
    };
    if expired {
        remove_plan(id).await;
    }
    None
}

/// K-03: retira el plan solo si su hash sigue siendo el aprobado.
/// Atomico frente a un cambio entre la comprobacion y la ejecucion.
pub async fn take_plan(id: &str, expected_hash: &str) -> Option<PendingPlan> {
    let store = PLAN_STORE.get()?;
    let (taken, snapshot) = {
        let mut locked = store.write().await;
        match locked.get(id) {
            Some(plan)
                if plan.content_hash == expected_hash
                    && !plan.is_expired_at(now_unix()) =>
            {
                let plan = locked.remove(id).expect("plan presente");
                (Some(plan), locked.clone())
            }
            _ => (None, HashMap::new()),
        }
    };
    if taken.is_some() {
        persist_plans(&snapshot);
    }
    taken
}

/// Lista los planes pendientes con hash de contenido y preview de
/// valores redactado (K-03). Quien consume la lista debe retirar el
/// preview a quien no puede aprobar (ver unify_approvals).
pub async fn list_plans() -> Vec<serde_json::Value> {
    let Some(store) = PLAN_STORE.get() else { return Vec::new() };
    let locked = store.read().await;
    let now = now_unix();
    let mut out: Vec<serde_json::Value> = locked
        .iter()
        .filter(|(_, plan)| !plan.is_expired_at(now))
        .map(|(id, plan)| {
            let arrow = crate::security::grants::args_names_summary(&plan.args);
            serde_json::json!({
                "id": id,
                "kind": "plan",
                "state": if plan.held.is_some() { "held" } else { "pending" },
                "guild": plan.guild,
                "tool_name": plan.tool,
                "agent_id": plan.agent_id,
                "author_principal": plan.author_principal,
                "intent": plan.intent,
                "summary": arrow,
                "content_hash": plan.content_hash,
                "args_preview": args_preview(&plan.args),
                "held": plan.held,
                "created_at_unix": plan.created_at_unix,
            })
        })
        .collect();
    out.sort_by_key(|v| v.get("created_at_unix").and_then(|c| c.as_i64()).unwrap_or(0));
    out
}

/// Nombres de los args + hash corto. **Nunca** los valores.
pub fn args_names_summary(args: &serde_json::Map<String, serde_json::Value>) -> String {
    use sha2::{Digest, Sha256};
    let mut nombres: Vec<&str> = args.keys().map(|k| k.as_str()).collect();
    nombres.sort_unstable();
    let mut hasher = Sha256::new();
    for n in &nombres {
        hasher.update(n.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let hash: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{} arg(s), hash {}", nombres.len(), hash)
}

/// Pone un plan **en duda** sin consumirlo (Jose 2026-11-15).
///
/// Aprobar y rechazar dejan de ser las únicas salidas: un agente o un revisor
/// que detecta que falta contexto marca `hold` y el plan sigue pendiente, con el
/// motivo a la vista. Devuelve `false` si el plan no existe (o ya se resolvió).
pub async fn hold_plan(id: &str, reason: &str) -> bool {
    let Some(store) = PLAN_STORE.get() else { return false };
    let (held, snapshot) = {
        let mut locked = store.write().await;
        match locked.get_mut(id) {
            Some(plan) => {
                plan.held = Some(HeldNote {
                    reason: reason.trim().to_string(),
                    at_unix: now_unix(),
                });
                (true, locked.clone())
            }
            None => (false, HashMap::new()),
        }
    };
    if held {
        PLANS_HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        persist_plans(&snapshot);
        tracing::info!("plan store: plan '{id}' en duda — {}", reason.trim());
    }
    held
}

/// Retira un plan **por su propio autor** antes de que nadie lo apruebe.
///
/// Jose 2026-11-15: darse cuenta de que el plan está mal y retirarlo es un
/// acierto del sistema, así que se cuenta aparte de aprobaciones y rechazos.
pub async fn withdraw_plan(id: &str) -> bool {
    if remove_plan(id).await {
        PLANS_WITHDRAWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::info!("plan store: plan '{id}' retirado por su autor");
        true
    } else {
        false
    }
}

/// Contadores de criterio: `held` y `withdrawn` (nunca «aprobaciones/hora»).
pub fn judgement_counters() -> serde_json::Value {
    serde_json::json!({
        "held": PLANS_HELD.load(std::sync::atomic::Ordering::Relaxed),
        "withdrawn": PLANS_WITHDRAWN.load(std::sync::atomic::Ordering::Relaxed),
    })
}

pub async fn remove_plan(id: &str) -> bool {
    let Some(store) = PLAN_STORE.get() else { return false };
    let (removed, snapshot) = {
        let mut locked = store.write().await;
        let removed = locked.remove(id).is_some();
        (removed, locked.clone())
    };
    if removed {
        // Un plan aprobado (o cancelado) no debe resucitar si el kernel
        // reinicia antes del siguiente `store_plan`.
        persist_plans(&snapshot);
    }
    removed
}

pub fn init() {
    GRANT_REGISTRY.set(RwLock::new(GrantStore {
        pending: HashMap::new(),
    })).ok();
}

pub fn set_notifier(tx: tokio::sync::broadcast::Sender<serde_json::Value>) {
    GRANT_NOTIFIER.set(tx).ok();
}

pub async fn register(request: GrantRequest) -> GrantId {
    let guild = request.guild.clone();
    let tool_name = request.tool_name.clone();
    let agent_id = request.agent_id.clone();
    let reason = request.reason.clone();
    // 1.3: el hash viaja con el aviso para que quien aprueba ligue su
    // aprobacion a este efecto exacto, no solo al id.
    let content_hash = grant_content_hash(&request);

    let mut locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized — call grants::init() during startup")
        .write()
        .await;
    let id = format!("{:032x}", rand::random::<u128>());
    locked.pending.insert(id.clone(), request);
    drop(locked);

    if let Some(tx) = GRANT_NOTIFIER.get() {
        let _ = tx.send(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "grant_required",
            "params": {
                "id": id,
                "guild": guild,
                "tool_name": tool_name,
                "agent_id": agent_id,
                "reason": reason,
                "content_hash": content_hash,
            }
        }));
    }

    id
}

pub async fn resolve(id: &str, level: GrantLevel) -> bool {
    let mut locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized")
        .write()
        .await;
    if let Some(req) = locked.pending.remove(id) {
        req.tx.send(level).is_ok()
    } else {
        false
    }
}

/// Resultado de resolver un grant con compuerta (K-01).
#[derive(Debug, PartialEq, Eq)]
pub enum GrantResolveOutcome {
    Resolved,
    NotFound,
    /// Existe pero quien decide no puede: los grants de capacidades
    /// son decisión del operador, en cualquier nivel. `always_for_guild`
    /// persiste en config, así que ni siquiera un par puede concederlo.
    OperatorRequired { owner: String },
    /// 1.3: el operador no declaro el hash del efecto que vio. El grant
    /// sigue pendiente; aprobar sin hash ya no resuelve nada.
    HashRequired { owner: String },
    /// 1.3: el hash declarado no casa con el efecto pendiente (cambio
    /// entre la lista y la aprobacion, o hash de otro efecto). Sigue
    /// pendiente para re-revision. No se devuelve el hash actual a quien
    /// no lo traia: hay que volver a listar y mirar.
    HashMismatch { owner: String },
}

/// K-01: compuerta de autor/operador en la resolución de grants.
/// Antes `resolve` no comparaba autor ni exigía operador: el agente
/// bloqueado se autoaprobaba por intent, incluso `always_for_guild`.
/// Decisión segura: aprobar un grant de capacidades es del operador
/// (la llamada directa y REST ya lo exigían; el intent era la costura).
pub async fn resolve_checked(
    id: &str,
    level: GrantLevel,
    is_operator: bool,
    expected_hash: &str,
) -> GrantResolveOutcome {
    // 1.3: comprobacion y consumo bajo el MISMO candado. Antes se leia el
    // autor, se soltaba el candado y luego se resolvia: entre medias el
    // efecto aprobado podia ser otro. Ahora hash+operador+consumo son un
    // solo paso atomico y de un solo uso (el segundo intento es NotFound).
    let mut locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized")
        .write()
        .await;
    let Some(req) = locked.pending.get(id) else {
        return GrantResolveOutcome::NotFound;
    };
    let owner = req.agent_id.clone();
    if !is_operator {
        return GrantResolveOutcome::OperatorRequired { owner };
    }
    if expected_hash.trim().is_empty() {
        return GrantResolveOutcome::HashRequired { owner };
    }
    if grant_content_hash(req) != expected_hash.trim() {
        return GrantResolveOutcome::HashMismatch { owner };
    }
    match locked.pending.remove(id) {
        Some(req) => {
            if req.tx.send(level).is_ok() {
                GrantResolveOutcome::Resolved
            } else {
                GrantResolveOutcome::NotFound
            }
        }
        None => GrantResolveOutcome::NotFound,
    }
}

/// ¿Existe un grant pendiente con este id? (sin consumirlo)
pub async fn grant_exists(id: &str) -> bool {
    let locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized")
        .read()
        .await;
    locked.pending.contains_key(id)
}

/// Remove a grant without resolving it (receiver gets Canceled).
/// Used when the approver rejects the request.
pub async fn remove(id: &str) -> bool {
    let mut locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized")
        .write()
        .await;
    locked.pending.remove(id).is_some()
}

/// Resultado de un juicio (rechazo) con compuerta de autoría.
///
/// H-20261116 APPROVE-ACTION-REJECT-SIN-COMPUERTA (P1): la vía de rechazo llamaba a
/// `remove` / `remove_plan` sin comparar al que decide con el autor, así que
/// **cualquier autenticado cancelaba el grant o el plan de otro** y no quedaba fila de
/// auditoría de lo ocurrido. `resolve` (aprobar) ya tenía su compuerta de
/// autoaprobación (D-13); rechazar no tenía ninguna, y rechazar *sí* destruye trabajo
/// ajeno aunque no ejecute nada.
#[derive(Debug, PartialEq, Eq)]
pub enum JudgementOutcome {
    /// Se quitó: estos datos son los de la fila de auditoría.
    Removed {
        guild: String,
        tool: String,
        owner: String,
    },
    NotFound,
    /// Existe, pero no es suyo: no se toca nada.
    NotOwner {
        owner: String,
    },
}

/// Descarta un plan o un grant **solo si quien lo pide es su autor o el operador**.
///
/// Precedencia idéntica a la histórica (plan primero, luego grant) para no cambiar qué
/// se cancela; lo único nuevo es la compuerta. Un id vacío o `anonymous` solo puede
/// decidir sobre lo que también nació anónimo, que es el caso normal con `dev_mode`.
pub async fn reject_checked(id: &str, requester: &str, is_operator: bool) -> JudgementOutcome {
    reject_checked_principal(id, requester, None, is_operator).await
}

/// Como `reject_checked`, pero la autoría también se reconoce por la
/// clave de principal de la credencial (K-02): el autor puede retirar
/// lo suyo aunque declare otro nombre, y un Sybil no es «otro autor».
pub async fn reject_checked_principal(
    id: &str,
    requester: &str,
    requester_principal: Option<&str>,
    is_operator: bool,
) -> JudgementOutcome {
    let anon = |s: &str| s.is_empty() || s == "anonymous";
    let is_mine = |owner: &str| owner == requester || (anon(owner) && anon(requester));
    let principal_is_mine = |author_principal: Option<&str>| {
        author_principal.is_some()
            && author_principal == requester_principal
    };

    if let Some(plan) = get_plan(id).await {
        if !(is_operator
            || is_mine(&plan.agent_id)
            || principal_is_mine(plan.author_principal.as_deref()))
        {
            return JudgementOutcome::NotOwner { owner: plan.agent_id };
        }
        return if remove_plan(id).await {
            JudgementOutcome::Removed {
                guild: plan.guild,
                tool: plan.tool,
                owner: plan.agent_id,
            }
        } else {
            JudgementOutcome::NotFound
        };
    }

    let pendiente = {
        let locked = GRANT_REGISTRY
            .get()
            .expect("GrantRegistry not initialized")
            .read()
            .await;
        locked
            .pending
            .get(id)
            .map(|r| {
                (
                    r.agent_id.clone(),
                    r.guild.clone(),
                    r.tool_name.clone(),
                    r.author_principal.clone(),
                )
            })
    };
    let Some((owner, guild, tool, author_principal)) = pendiente else {
        return JudgementOutcome::NotFound;
    };
    if !(is_operator
        || is_mine(&owner)
        || principal_is_mine(Some(author_principal.as_str()).filter(|p| !p.is_empty())))
    {
        return JudgementOutcome::NotOwner { owner };
    }
    if remove(id).await {
        JudgementOutcome::Removed { guild, tool, owner }
    } else {
        JudgementOutcome::NotFound
    }
}

pub async fn list_pending() -> Vec<serde_json::Value> {
    let locked = GRANT_REGISTRY
        .get()
        .expect("GrantRegistry not initialized")
        .read()
        .await;
    locked
        .pending
        .iter()
        .map(|(id, req)| {
            serde_json::json!({
                "id": id,
                "guild": req.guild,
                "tool_name": req.tool_name,
                "agent_id": req.agent_id,
                "author_principal": req.author_principal,
                "reason": req.reason,
                // 1.3: hash del efecto exacto + valores redactados para
                // que el operador apruebe viendo, no a ciegas. Quien
                // consume la lista retira el preview a quien no aprueba.
                "content_hash": grant_content_hash(req),
                "args_preview": args_preview(&req.arguments),
            })
        })
        .collect()
}

pub fn spawn_reaper() {
    tokio::spawn(async {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            let Some(store) = GRANT_REGISTRY.get() else { continue };
            let mut locked = store.write().await;
            let before = locked.pending.len();
            let now = tokio::time::Instant::now();
            locked.pending.retain(|_, req| req.expires_at > now);
            let reaped = before - locked.pending.len();
            if reaped > 0 {
                tracing::debug!("🗑️ GrantRegistry: reaped {} expired grants", reaped);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ensure_init() {
        if GRANT_REGISTRY.get().is_none() {
            init();
        }
    }

    #[tokio::test]
    async fn test_register_and_resolve_this_time() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "test-agent".into(),
            author_principal: String::new(),
            reason: "blocked by policy".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;
        assert!(!id.is_empty());

        let resolved = resolve(&id, GrantLevel::ThisTime).await;
        assert!(resolved);

        let decision = rx.await.unwrap();
        assert_eq!(decision, GrantLevel::ThisTime);
    }

    #[tokio::test]
    async fn test_register_and_resolve_this_session() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "code".into(),
            tool_name: "code_analysis".into(),
            agent_id: "agent-x".into(),
            author_principal: String::new(),
            reason: "filesystem scope exceeded".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        assert!(resolve(&id, GrantLevel::ThisSession).await);
        assert_eq!(rx.await.unwrap(), GrantLevel::ThisSession);
    }

    #[tokio::test]
    async fn test_register_and_resolve_always_for_guild() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "docker".into(),
            tool_name: "docker_exec".into(),
            agent_id: "devops".into(),
            author_principal: String::new(),
            reason: "process execution blocked".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        assert!(resolve(&id, GrantLevel::AlwaysForGuild).await);
        assert_eq!(rx.await.unwrap(), GrantLevel::AlwaysForGuild);
    }

    /// K-01: ni el autor ni un par resuelven un grant; solo operador,
    /// en cualquier nivel (incluido always_for_guild).
    #[tokio::test]
    async fn k01_resolve_checked_solo_operador() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "atacante".into(),
            author_principal: "token:atacante".into(),
            reason: "blocked".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;
        assert_eq!(id.len(), 32, "ids de grant de 128 bits");
        let hash = list_pending().await.iter()
            .find(|g| g["id"] == id.as_str())
            .and_then(|g| g["content_hash"].as_str().map(str::to_string))
            .expect("la lista expone el hash del efecto");
        assert_eq!(hash.len(), 64);
        for level in [GrantLevel::ThisTime, GrantLevel::AlwaysForGuild] {
            assert_eq!(
                resolve_checked(&id, level, false, &hash).await,
                GrantResolveOutcome::OperatorRequired { owner: "atacante".into() }
            );
            assert!(grant_exists(&id).await, "el grant sigue pendiente");
        }
        assert_eq!(
            resolve_checked(&id, GrantLevel::ThisTime, true, &hash).await,
            GrantResolveOutcome::Resolved
        );
        assert_eq!(rx.await.unwrap(), GrantLevel::ThisTime);
    }

    /// 1.3: sin hash o con hash de otro efecto el operador NO resuelve;
    /// el grant sigue pendiente, y el hash bueno es de un solo uso.
    #[tokio::test]
    async fn grant_hash_obligatorio_un_solo_uso() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let mut arguments = serde_json::Map::new();
        arguments.insert("cmd".into(), serde_json::json!("ls"));
        arguments.insert("api_key".into(), serde_json::json!("no-debe-salir"));
        let id = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "agente-13".into(),
            author_principal: "token:agente-13".into(),
            reason: "blocked".into(),
            arguments,
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;
        let listed = list_pending().await.into_iter()
            .find(|g| g["id"] == id.as_str()).expect("grant listado");
        let hash = listed["content_hash"].as_str().expect("hash").to_string();
        assert_eq!(listed["args_preview"]["api_key"], "[redactado]",
            "el preview del aprobador nunca lleva el secreto en claro");
        assert_eq!(
            resolve_checked(&id, GrantLevel::ThisTime, true, "").await,
            GrantResolveOutcome::HashRequired { owner: "agente-13".into() });
        assert!(grant_exists(&id).await, "sin hash sigue pendiente");
        assert_eq!(
            resolve_checked(&id, GrantLevel::ThisTime, true, &"0".repeat(64)).await,
            GrantResolveOutcome::HashMismatch { owner: "agente-13".into() });
        assert!(grant_exists(&id).await, "hash ajeno sigue pendiente");
        assert_eq!(
            resolve_checked(&id, GrantLevel::ThisTime, true, &hash).await,
            GrantResolveOutcome::Resolved);
        assert_eq!(rx.await.unwrap(), GrantLevel::ThisTime);
        assert_eq!(
            resolve_checked(&id, GrantLevel::ThisTime, true, &hash).await,
            GrantResolveOutcome::NotFound,
            "replay de la misma aprobacion: denegado (un solo uso)");
    }

    #[tokio::test]
    async fn test_resolve_nonexistent_returns_false() {
        ensure_init();
        assert!(!resolve("nonexistent", GrantLevel::ThisTime).await);
    }

    #[tokio::test]
    async fn test_resolve_twice_returns_false_second_time() {
        ensure_init();
        let (tx, _rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "tester".into(),
            author_principal: String::new(),
            reason: "test".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        assert!(resolve(&id, GrantLevel::ThisTime).await);
        assert!(!resolve(&id, GrantLevel::ThisSession).await);
    }

    #[tokio::test]
    async fn test_list_pending_after_register() {
        ensure_init();
        let (tx, _rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "websearch".into(),
            tool_name: "web_search".into(),
            agent_id: "agent-1".into(),
            author_principal: String::new(),
            reason: "network blocked".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        let pending = list_pending().await;
        let found = pending.iter().any(|v| {
            v.get("id").and_then(|i| i.as_str()) == Some(&id)
                && v.get("guild").and_then(|g| g.as_str()) == Some("websearch")
        });
        assert!(found, "registered grant must appear in list_pending");

        resolve(&id, GrantLevel::ThisTime).await;
        let pending_after = list_pending().await;
        let still_found = pending_after.iter().any(|v| {
            v.get("id").and_then(|i| i.as_str()) == Some(&id)
        });
        assert!(!still_found, "resolved grant must not appear in list_pending");
    }

    #[tokio::test]
    async fn test_cancelled_sender_returns_false() {
        ensure_init();
        let (tx, rx) = oneshot::channel();
        let id = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "anon".into(),
            author_principal: String::new(),
            reason: "test".into(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(60),
        }).await;

        // Drop the receiver to simulate cancellation
        drop(rx);

        // resolve should return false because the send failed (receiver dropped)
        assert!(!resolve(&id, GrantLevel::ThisTime).await);
    }

    #[tokio::test]
    async fn test_grant_level_as_str() {
        assert_eq!(GrantLevel::ThisTime.as_str(), "this_time");
        assert_eq!(GrantLevel::ThisSession.as_str(), "this_session");
        assert_eq!(GrantLevel::AlwaysForGuild.as_str(), "always_for_guild");
    }

    #[tokio::test]
    async fn test_reaper_removes_expired_grants() {
        ensure_init();
        let (tx1, _rx1) = oneshot::channel();
        let (tx2, _rx2) = oneshot::channel();

        // checked_sub instead of `-`: `Instant::now() - 1s` panics if the
        // machine has been up for less than 1s (CI runners / cold boots;
        // incident 2026-10-12: same pattern killed a kernel maintenance task
        // in production). If it saturates, fall back to `now` — an expires_at
        // equal to (or before) the reaper's own `now` is still reaped by the
        // `expires_at > now` retain, so the test's invariant is preserved.
        let now_test = tokio::time::Instant::now();
        let expired = now_test
            .checked_sub(tokio::time::Duration::from_secs(1))
            .unwrap_or(now_test);
        let future = now_test + tokio::time::Duration::from_secs(3600);

        let id1 = register(GrantRequest {
            guild: "bash".into(),
            tool_name: "bash_execute".into(),
            agent_id: "a".into(),
            author_principal: String::new(),
            reason: "expired".into(),
            arguments: serde_json::Map::new(),
            tx: tx1,
            expires_at: expired,
        }).await;

        let id2 = register(GrantRequest {
            guild: "code".into(),
            tool_name: "code_analysis".into(),
            agent_id: "b".into(),
            author_principal: String::new(),
            reason: "future".into(),
            arguments: serde_json::Map::new(),
            tx: tx2,
            expires_at: future,
        }).await;

        // Manually run the reaper logic
        {
            let store = GRANT_REGISTRY.get().unwrap();
            let mut locked = store.write().await;
            let now = tokio::time::Instant::now();
            locked.pending.retain(|_, req| req.expires_at > now);
        }

        let pending = list_pending().await;
        let expired_still_present = pending.iter().any(|v| {
            v.get("id").and_then(|i| i.as_str()) == Some(&id1)
        });
        assert!(!expired_still_present, "expired grant must be reaped");

        let future_still_present = pending.iter().any(|v| {
            v.get("id").and_then(|i| i.as_str()) == Some(&id2)
        });
        assert!(future_still_present, "future grant must survive reaping");
    }

    /// Jose 2026-11-15: `hold` deja el plan pendiente (no lo consume) y cuenta
    /// como criterio, no como aprobación.
    #[tokio::test]
    async fn hold_marca_en_duda_sin_consumir_y_no_cuenta_como_aprobacion() {
        init_plan_store();
        let id = format!("hold-test-{}", uuid::Uuid::new_v4().simple());
        store_plan(&id, "bash", "run", &serde_json::json!({"cmd": "ls"}), "deep", "listar").await;

        let antes = judgement_counters();
        assert!(hold_plan(&id, "falta saber si el directorio es el correcto").await);

        let plan = get_plan(&id).await.expect("el plan debe seguir pendiente tras hold");
        let nota = plan.held.expect("hold debe dejar nota");
        assert_eq!(nota.reason, "falta saber si el directorio es el correcto");

        let despues = judgement_counters();
        assert_eq!(
            despues["held"].as_u64().unwrap(),
            antes["held"].as_u64().unwrap() + 1,
            "hold cuenta como criterio"
        );
        // El contrato no premia aprobar: no existe contador de aprobaciones que
        // este cambio infle, y el test falla si alguien mete «hold» como aprobado.
        assert!(despues.get("approved").is_none(), "hold no es aprobación");

        remove_plan(&id).await;
    }

    /// Retirar el propio plan lo borra y se cuenta aparte.
    #[tokio::test]
    async fn withdraw_borra_el_plan_y_se_cuenta_aparte() {
        init_plan_store();
        let id = format!("withdraw-test-{}", uuid::Uuid::new_v4().simple());
        store_plan(&id, "bash", "run", &serde_json::json!({}), "deep", "algo").await;

        let antes = judgement_counters();
        assert!(withdraw_plan(&id).await);
        assert!(get_plan(&id).await.is_none(), "retirado = ya no está");
        assert_eq!(
            judgement_counters()["withdrawn"].as_u64().unwrap(),
            antes["withdrawn"].as_u64().unwrap() + 1
        );
        // Retirar dos veces no inventa cuenta.
        assert!(!withdraw_plan(&id).await);
    }

    /// `hold` sobre un id inexistente no miente.
    #[tokio::test]
    async fn hold_de_id_inexistente_devuelve_false() {
        init_plan_store();
        assert!(!hold_plan("no-existe-este-plan", "x").await);
    }

}

/// H-20261116 APPROVE-ACTION-REJECT-SIN-COMPUERTA (P1): el rechazo ya no puede
/// tocar lo ajeno. Estos tests son el contrato.
#[cfg(test)]
mod reject_checked_tests {
    use super::*;
    use tokio::sync::oneshot;

    fn grant(id_agent: &str) -> GrantRequest {
        let (tx, rx) = oneshot::channel();
        // el receptor no se usa: solo se comprueba si el grant sigue en la lista
        std::mem::forget(rx);
        GrantRequest {
            guild: "bash".to_string(),
            tool_name: "bash".to_string(),
            agent_id: id_agent.to_string(),
            author_principal: String::new(),
            reason: "test".to_string(),
            arguments: serde_json::Map::new(),
            tx,
            expires_at: tokio::time::Instant::now() + tokio::time::Duration::from_secs(300),
        }
    }

    async fn alta(agent: &str) -> GrantId {
        init();
        init_plan_store();
        register(grant(agent)).await
    }

    async fn sigue_pendiente(id: &str) -> bool {
        list_pending()
            .await
            .iter()
            .any(|v| v.get("id").and_then(|x| x.as_str()) == Some(id))
    }

    /// MUTACION: quitar la compuerta de autoría en `reject_checked` hace que este
    /// test reciba `Removed` y que el grant del otro desaparezca.
    #[tokio::test]
    async fn otro_agente_no_puede_rechazar_un_grant_ajeno() {
        let id = alta("autor-rechazo-1").await;
        let outcome = reject_checked(&id, "intruso", false).await;
        assert_eq!(
            outcome,
            JudgementOutcome::NotOwner { owner: "autor-rechazo-1".to_string() },
            "un tercero no puede descartar el grant de otro"
        );
        assert!(sigue_pendiente(&id).await, "el grant tiene que seguir pendiente");
    }

    #[tokio::test]
    async fn el_autor_si_puede_y_devuelve_los_datos_de_auditoria() {
        let id = alta("autor-rechazo-2").await;
        let outcome = reject_checked(&id, "autor-rechazo-2", false).await;
        match outcome {
            JudgementOutcome::Removed { guild, tool, owner } => {
                assert_eq!(guild, "bash");
                assert_eq!(tool, "bash");
                assert_eq!(owner, "autor-rechazo-2");
            }
            otro => panic!("esperaba Removed, salió {otro:?}"),
        }
        assert!(!sigue_pendiente(&id).await, "ya no está pendiente");
    }

    #[tokio::test]
    async fn el_operador_si_puede_rechazar_lo_ajeno() {
        let id = alta("autor-rechazo-3").await;
        let outcome = reject_checked(&id, "operador-humano", true).await;
        assert!(matches!(outcome, JudgementOutcome::Removed { .. }), "el operador puede: {outcome:?}");
        assert!(!sigue_pendiente(&id).await);
    }

    #[tokio::test]
    async fn un_id_que_no_existe_es_not_found_y_no_toca_nada() {
        init();
        init_plan_store();
        assert_eq!(
            reject_checked("no-existe-rechazo", "quien-sea", false).await,
            JudgementOutcome::NotFound
        );
    }

    /// Los planes tienen la misma compuerta que los grants (antes `remove_plan`
    /// se llamaba a secas desde el handler).
    #[tokio::test]
    async fn un_plan_ajeno_tampoco_se_rechaza_y_sigue_pendiente() {
        init_plan_store();
        store_plan(
            "plan-rechazo-ajeno",
            "bash",
            "bash",
            &serde_json::json!({"command": "echo hola"}),
            "autor-plan-1",
            "probar",
        )
        .await;
        let outcome = reject_checked("plan-rechazo-ajeno", "intruso", false).await;
        assert_eq!(
            outcome,
            JudgementOutcome::NotOwner { owner: "autor-plan-1".to_string() }
        );
        assert!(get_plan("plan-rechazo-ajeno").await.is_some(), "el plan sigue ahí");

        let outcome = reject_checked("plan-rechazo-ajeno", "autor-plan-1", false).await;
        assert!(matches!(outcome, JudgementOutcome::Removed { .. }), "{outcome:?}");
        assert!(get_plan("plan-rechazo-ajeno").await.is_none());
    }

    /// K-03: hash ligado, sin sobrescritura, TTL y preview redactado.
    #[tokio::test]
    async fn k03_plan_hash_ttl_y_sin_sobrescritura() {
        init_plan_store();
        let id = format!("k03-{}", uuid::Uuid::new_v4().simple());
        let args = serde_json::json!({"command": "rm -rf /tmp/x", "api_token": "secreto"});
        assert!(store_plan(&id, "bash", "bash_execute", &args, "autor", "limpiar").await);
        // Segundo store con el mismo id y otro contenido: rechazado.
        assert!(!store_plan(
            &id, "bash", "bash_execute",
            &serde_json::json!({"command": "echo inocente"}),
            "autor", "limpiar",
        ).await);
        let plan = get_plan(&id).await.expect("plan presente");
        assert_eq!(plan.args["command"], "rm -rf /tmp/x", "no sobrescrito");
        assert_eq!(plan.content_hash, plan.computed_hash());
        assert_eq!(plan.content_hash.len(), 64);
        // Preview: valores visibles, secretos redactados.
        let preview = args_preview(&plan.args);
        assert_eq!(preview["command"], "rm -rf /tmp/x");
        assert_eq!(preview["api_token"], "[redactado]");
        // take_plan con hash ajeno no consume; con el suyo si.
        assert!(take_plan(&id, "0".repeat(64).as_str()).await.is_none());
        assert!(get_plan(&id).await.is_some());
        let taken = take_plan(&id, &plan.content_hash.clone()).await.expect("take con hash");
        assert_eq!(taken.content_hash.len(), 64);
        assert!(get_plan(&id).await.is_none());
    }

    #[test]
    fn k03_expiracion_legado_futuro_y_manipulado() {
        let args: serde_json::Map<String, serde_json::Value> =
            serde_json::json!({"command": "ls"}).as_object().unwrap().clone();
        let hash = plan_content_hash("bash", "run", &args, "autor", "listar");
        let base = PendingPlan {
            guild: "bash".into(),
            tool: "run".into(),
            args: args.clone(),
            agent_id: "autor".into(),
            intent: "listar".into(),
            created_at_unix: 1_000_000,
            held: None,
            author_principal: None,
            content_hash: hash,
        };
        assert!(!base.is_expired_at(1_000_100));
        assert!(base.is_expired_at(1_000_000 + PLAN_TTL_SECS + 1), "TTL");
        let mut legacy = base.clone();
        legacy.created_at_unix = 0;
        assert!(legacy.is_expired_at(1_000_100), "created_at=0 no inmortal");
        let mut future = base.clone();
        future.created_at_unix = 2_000_000;
        assert!(future.is_expired_at(1_000_100), "futuro no inmortal");
        let mut tampered = base.clone();
        tampered.args.insert("command".into(), serde_json::json!("rm -rf /"));
        assert!(tampered.is_expired_at(1_000_100), "hash no casa = no fiable");
        let mut unhashed = base.clone();
        unhashed.content_hash = String::new();
        assert!(unhashed.is_expired_at(1_000_100), "legado sin hash caduca");
    }
}
