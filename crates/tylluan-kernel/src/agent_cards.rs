//! RUNTIME-CARDS pieza 1 (orden de Jose 13-dic-2026, plan PLAN_RUNTIME_CARDS.md):
//! cards de agente estables + sesiones acumuladas + enlaces a agentes.
//!
//! Identidad (decision del TL, confirmada aqui al implementar): `card_id` =
//! BLAKE3 hex de `"tylluan-card-v1|" + harness_normalizado + "|" + nombre_normalizado`.
//! Mismo arnes + mismo nombre => misma card, para siempre; una card no se borra al
//! desconectarse; el renombrado es explicito del operador y CONSERVA card_id.
//! Sin secretos ni tokens en la card: el contexto de nacimiento (where/intent)
//! vive en la tabla pero NUNCA sale por la API.
//!
//! Store propio en `agent_cards.db` (el backup del DATA_DIR ya cubre todas las .db)
//! con migracion idempotente (CREATE TABLE IF NOT EXISTS). Los puestos del flujo
//! viven aqui tambien (tabla `runtime_posts`): cada puesto tiene 0..1 card y una
//! card esta como maximo en 1 puesto (mover = quitar del anterior).

use anyhow::{Context as _, Result};
use rusqlite::Connection;
use serde::Serialize;

/// Resumen de card para listado (contrato: GET /api/v1/agent-cards).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CardSummary {
    pub card_id: String,
    pub harness: String,
    pub name: String,
    pub born_at: u64,
    pub last_seen: u64,
    pub sessions_count: u64,
    pub post_id: Option<String>,
    pub birth_node_id: Option<String>,
    /// U-RT-ALTA: agent_id del token que la enrola (solo lectura).
    pub owner_agent_id: String,
}

/// Sesion acumulada en una card (contrato: sessions[] del detalle).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CardSession {
    pub session_id: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub harness_version: Option<String>,
    pub model: Option<String>,
    pub summary: Option<String>,
}

/// Detalle de card (contrato: GET /api/v1/agent-cards/{card_id}; el campo
/// memory.nodes_count lo anade el handler HTTP desde SilvaDB, aqui no).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CardDetail {
    #[serde(flatten)]
    pub summary: CardSummary,
    pub sessions: Vec<CardSession>,
}

/// U-RT-ALTA: errores de alta con ACL por dueño.
#[derive(Debug)]
pub enum EnrollError {
    /// La card ya existe y es de OTRO dueño: 403, no se reutiliza.
    Forbidden,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for EnrollError {
    fn from(e: anyhow::Error) -> Self {
        EnrollError::Internal(e)
    }
}

impl From<rusqlite::Error> for EnrollError {
    fn from(e: rusqlite::Error) -> Self {
        EnrollError::Internal(anyhow::anyhow!(e))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RenameError {
    /// U-RT-ALTA: renombrar la card de otro dueño = 403.
    Forbidden,
    NotFound,
    /// El nombre nuevo, con el mismo arnes, ya tiene otra card: romperia la
    /// invariante card_id = hash(arnes|nombre), asi que se rechaza.
    Collision,
    BadName,
}

fn normalized(text: &str) -> String {
    text.trim().to_lowercase()
}

/// Identidad de la card (decision TL): dominio + arnes + nombre. PUBLICA para
/// que el test de mutacion (identidad por nombre sin arnes) la caze.
pub fn card_id_for(harness: &str, name: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tylluan-card-v1|");
    hasher.update(normalized(harness).as_bytes());
    hasher.update(b"|");
    hasher.update(normalized(name).as_bytes());
    hasher.finalize().as_bytes()[..16].iter().map(|b| format!("{b:02x}")).collect::<String>()
}

/// Reserva de card: {harness, name, context:{where,intent}} -> {card_id, created}.
pub struct EnrollOutcome {
    pub card_id: String,
    pub created: bool,
}

/// Fila de puesto del flujo (E2.1: puesto reutilizable global con perfil;
/// `card_id` es el agente conectado que lo ocupa, alias historico de
/// `connected_agent_id` en rutas nuevas).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RuntimePost {
    pub post_id: String,
    pub kind: String,
    pub label: String,
    pub card_id: Option<String>,
    pub profile_id: Option<String>,
    pub enabled: bool,
    pub limit_always: bool,
    pub sort_order: i64,
    pub version: i64,
}

/// Parametros de alta de una card (clippy::too_many_arguments).
pub struct EnrollParams<'a> {
    pub harness: &'a str,
    pub name: &'a str,
    pub context_where: &'a str,
    pub context_intent: &'a str,
    pub owner_agent_id: &'a str,
    pub is_operator: bool,
    pub now_unix: u64,
}

pub struct AgentCardStore {
    conn: std::sync::Mutex<Connection>,
    /// J1: bloqueo mismo agente trabajo/revision salvo interruptor operador.
    strict_separation_same_agent: bool,
}

impl AgentCardStore {
    pub fn new(db_path: &str) -> Result<Self> {
        Self::new_with_options(db_path, true, true)
    }

    pub fn new_with_options(db_path: &str, seed_builtins: bool, strict: bool) -> Result<Self> {
        let mut conn = crate::config::open_db(std::path::Path::new(db_path))
            .with_context(|| format!("Failed to open agent cards DB: {db_path}"))?;
        // Migracion idempotente (patron AgentProfileStore).
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_cards (
                card_id TEXT PRIMARY KEY,
                harness TEXT NOT NULL,
                name TEXT NOT NULL,
                born_at_unix INTEGER NOT NULL,
                last_seen_unix INTEGER NOT NULL,
                birth_node_id TEXT,
                context_where TEXT NOT NULL DEFAULT '',
                context_intent TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS agent_card_sessions (
                session_id TEXT PRIMARY KEY,
                card_id TEXT NOT NULL REFERENCES agent_cards(card_id),
                agent_id TEXT NOT NULL DEFAULT '',
                started_at_unix INTEGER NOT NULL,
                ended_at_unix INTEGER,
                harness_version TEXT,
                model TEXT,
                summary TEXT
            );
            CREATE TABLE IF NOT EXISTS agent_card_agents (
                agent_id TEXT PRIMARY KEY,
                card_id TEXT NOT NULL REFERENCES agent_cards(card_id),
                attached_at_unix INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS runtime_posts (
                post_id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                label TEXT NOT NULL,
                card_id TEXT REFERENCES agent_cards(card_id)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_runtime_posts_card
                ON runtime_posts(card_id) WHERE card_id IS NOT NULL;",
        )?;
        // U-RT-ALTA: dueño de la card = agent_id del token (migracion idempotente).
        conn.execute_batch(
            "ALTER TABLE agent_cards ADD COLUMN owner_agent_id TEXT NOT NULL DEFAULT '';",
        )
        .ok();
        // E2.1/E2.2: copia previa con fecha antes de migrar una base con
        // datos; si la copia falla NO se migra (error, no silencio).
        // Rutas con Path, nunca concatenando cadenas (Windows).
        if let Some(label) = crate::runtime_workflows::store::backup_label(&conn) {
            let db = std::path::Path::new(db_path);
            if db.file_name().is_some() {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
                let name = db.file_name().unwrap().to_string_lossy();
                let backup = db.with_file_name(format!("{name}.{label}-{now}.bak"));
                std::fs::copy(db, &backup).with_context(|| format!(
                    "copia previa {label} fallida, no se migra: {}", backup.display()))?;
                tracing::info!("copia previa {label} de agent_cards.db en {}", backup.display());
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        crate::runtime_workflows::store::migrate_and_seed(&mut conn, now, seed_builtins)?;
        Ok(Self { conn: std::sync::Mutex::new(conn), strict_separation_same_agent: strict })
    }

    /// Mutex corto por llamada (rusqlite::Connection no es Sync). Los handlers
    /// async nunca retienen el guardia a traves de un await.
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|e| anyhow::anyhow!("agent_cards db mutex poisoned: {e}"))
    }

    /// Alta idempotente: mismo arnes + mismo nombre = misma card. Un re-enroll
    /// toca `last_seen` pero no crea nada ni borra historial.
    pub fn enroll(&self, p: EnrollParams) -> Result<EnrollOutcome, EnrollError> {
        let EnrollParams {
            harness,
            name,
            context_where,
            context_intent,
            owner_agent_id,
            is_operator,
            now_unix,
        } = p;
        let card_id = card_id_for(harness, name);
        let harness_n = normalized(harness);
        let name_n = normalized(name);
        // El UPSERT afecta 1 fila tanto si inserta como si actualiza: el
        // pre-check decide `created` (y asi el re-enroll solo toca last_seen).
        let created = !self.card_exists(&card_id)?;
        let conn = self.lock()?;
        // U-RT-ALTA: si la card ya es de otro dueño, no se reutiliza (403).
        let existing: Option<String> = conn
            .query_row(
                "SELECT owner_agent_id FROM agent_cards WHERE card_id = ?1",
                [&card_id],
                |row| row.get(0),
            )
            .ok();
        if let Some(existing_owner) = existing
            && !is_operator
        {
            // Modelo TL T7216: el operador gestiona TODO; un AGENTE solo toca cards
            // de las que es duenio. Owner vacio o "operator" => no la toca (es del operador).
            let forbidden = existing_owner.is_empty()
                || existing_owner == "operator"
                || existing_owner != owner_agent_id;
            if forbidden {
                return Err(EnrollError::Forbidden);
            }
        }
        conn.execute(
            "INSERT INTO agent_cards (card_id, harness, name, born_at_unix, last_seen_unix, context_where, context_intent, owner_agent_id)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)
             ON CONFLICT(card_id) DO UPDATE SET last_seen_unix = excluded.last_seen_unix",
            rusqlite::params![card_id, harness_n, name_n, now_unix as i64, context_where, context_intent, owner_agent_id],
        )?;
        Ok(EnrollOutcome { card_id, created })
    }

    fn card_exists(&self, card_id: &str) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn
            .query_row("SELECT 1 FROM agent_cards WHERE card_id = ?1", [card_id], |_| Ok(()))
            .is_ok())
    }

    /// Listado (contrato). sessions_count por subconsulta, post_id por LEFT JOIN:
    /// nunca se exponen context_where/context_intent (sin secretos).
    pub fn list(&self) -> Result<Vec<CardSummary>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT c.card_id, c.harness, c.name, c.born_at_unix, c.last_seen_unix,
                    (SELECT COUNT(*) FROM agent_card_sessions s WHERE s.card_id = c.card_id),
                    (SELECT MIN(post_id) FROM runtime_posts p WHERE p.card_id = c.card_id),
                    c.birth_node_id, c.owner_agent_id
             FROM agent_cards c
             ORDER BY c.born_at_unix, c.card_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(CardSummary {
                card_id: row.get(0)?,
                harness: row.get(1)?,
                name: row.get(2)?,
                born_at: row.get::<_, i64>(3)? as u64,
                last_seen: row.get::<_, i64>(4)? as u64,
                sessions_count: row.get::<_, i64>(5)? as u64,
                post_id: row.get(6)?,
                birth_node_id: row.get(7)?,
                // TL T7216: las huerfanas llevan owner reservado VISIBLE en la respuesta.
                owner_agent_id: {
                    let o: String = row.get(8)?;
                    if o.is_empty() { "unassigned".to_string() } else { o }
                },
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Detalle con sesiones acumuladas (abiertas ended_at NULL y cerradas).
    pub fn get(&self, card_id: &str) -> Result<Option<CardDetail>> {
        // self.list() lockea y suelta el mutex: tomarlo ANTES seria deadlock.
        let Some(summary) = self.list()?.into_iter().find(|c| c.card_id == card_id) else {
            return Ok(None);
        };
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT session_id, started_at_unix, ended_at_unix, harness_version, model, summary
             FROM agent_card_sessions WHERE card_id = ?1 ORDER BY started_at_unix",
        )?;
        let sessions = stmt
            .query_map([card_id], |row| {
                Ok(CardSession {
                    session_id: row.get(0)?,
                    started_at: row.get::<_, i64>(1)? as u64,
                    ended_at: row.get::<_, Option<i64>>(2)?.map(|v| v as u64),
                    harness_version: row.get(3)?,
                    model: row.get(4)?,
                    summary: row.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some(CardDetail { summary, sessions }))
    }

    /// Renombrado explicito del operador: cambia `name` y CONSERVA card_id.
    /// Rechaza colision con otra card del mismo arnes y nombres vacios.
    pub fn rename(&self, card_id: &str, new_name: &str, requester: &str, is_operator: bool, now_unix: u64) -> std::result::Result<(), RenameError> {
        let conn = self.conn.lock().map_err(|_| RenameError::NotFound)?;
        // U-RT-ALTA: solo el dueño renombra (403 si la card es de otro).
        let current_owner: Option<String> = conn
            .query_row(
                "SELECT owner_agent_id FROM agent_cards WHERE card_id = ?1",
                [card_id],
                |row| row.get(0),
            )
            .ok();
        if let Some(o) = current_owner
            && !is_operator
        {
            // Mismo modelo: operador gestiona todo; agente solo lo suyo.
            let forbidden = o.is_empty() || o == "operator" || o != requester;
            if forbidden {
                return Err(RenameError::Forbidden);
            }
        }
        let name_n = normalized(new_name);
        if name_n.is_empty() {
            return Err(RenameError::BadName);
        }
        let harness = conn
            .query_row(
                "SELECT harness FROM agent_cards WHERE card_id = ?1",
                [card_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|_| RenameError::NotFound)?;
        let clash = card_id_for(&harness, &name_n);
        if clash != card_id {
            // Inline: self.card_exists volveria a lockear el mismo mutex (deadlock).
            let occupied = conn.query_row("SELECT 1 FROM agent_cards WHERE card_id = ?1", [&clash], |_| Ok(())).is_ok();
            if occupied {
                return Err(RenameError::Collision);
            }
        }
        conn
            .execute(
                "UPDATE agent_cards SET name = ?2, last_seen_unix = ?3 WHERE card_id = ?1",
                rusqlite::params![card_id, name_n, now_unix as i64],
            )
            .map_err(|_| RenameError::NotFound)?;
        Ok(())
    }

    /// Dueño de la card (U-RT-ALTA). None si no existe.
    pub fn owner_of(&self, card_id: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        let owner: Option<String> = conn
            .query_row(
                "SELECT owner_agent_id FROM agent_cards WHERE card_id = ?1",
                [card_id],
                |row| row.get(0),
            )
            .ok();
        Ok(owner)
    }

    /// Enlace agente->card (opcional en el enroll): permite que el kernel apunte
    /// automaticamente las sesiones de ese agent_id en la card.
    pub fn attach_agent(&self, card_id: &str, agent_id: &str, now_unix: u64) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO agent_card_agents (agent_id, card_id, attached_at_unix)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(agent_id) DO UPDATE SET card_id = excluded.card_id",
            rusqlite::params![agent_id, card_id, now_unix as i64],
        )?;
        Ok(())
    }

    pub fn card_for_agent(&self, agent_id: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT card_id FROM agent_card_agents WHERE agent_id = ?1",
        )?;
        let mut rows = stmt.query([agent_id])?;
        let found: Option<String> = rows.next()?.map(|r| r.get(0)).transpose()?;
        Ok(found)
    }

    /// Una vuelta de sesion real se APUNTA en la card (idempotente por session_id).
    pub fn open_session(
        &self,
        card_id: &str,
        session_id: &str,
        agent_id: &str,
        started_at_unix: u64,
        harness_version: Option<&str>,
        model: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO agent_card_sessions
                (session_id, card_id, agent_id, started_at_unix, harness_version, model)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id) DO NOTHING",
            rusqlite::params![session_id, card_id, agent_id, started_at_unix as i64, harness_version, model],
        )?;
        conn.execute(
            "UPDATE agent_cards SET last_seen_unix = MAX(last_seen_unix, ?2) WHERE card_id = ?1",
            rusqlite::params![card_id, started_at_unix as i64],
        )?;
        Ok(())
    }

    /// Al desconectar: cierra ended_at (solo si estaba abierta).
    pub fn close_session(&self, card_id: &str, session_id: &str, ended_at_unix: u64) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE agent_card_sessions
             SET ended_at_unix = ?3
             WHERE card_id = ?1 AND session_id = ?2 AND ended_at_unix IS NULL",
            rusqlite::params![card_id, session_id, ended_at_unix as i64],
        )?;
        Ok(())
    }

    /// E2.1: la siembra/migracion corre al abrir el store; esto queda como
    /// red idempotente para el handler (0 cambios si ya migro).
    pub fn seed_posts_if_empty(&self, now_unix: u64) -> Result<usize> {
        let mut conn = self.lock()?;
        let report = crate::runtime_workflows::store::migrate_and_seed(&mut conn, now_unix, true)?;
        Ok(report.posts_seeded)
    }

    /// GET /api/v1/runtime/posts
    pub fn list_posts(&self) -> Result<Vec<RuntimePost>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT post_id, kind, label, card_id, profile_id, enabled, limit_always, sort_order, version
             FROM runtime_posts ORDER BY sort_order, post_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(RuntimePost {
                post_id: row.get(0)?, kind: row.get(1)?, label: row.get(2)?,
                card_id: row.get(3)?, profile_id: row.get(4)?,
                enabled: row.get::<_, i64>(5)? != 0, limit_always: row.get::<_, i64>(6)? != 0,
                sort_order: row.get(7)?, version: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Conteos E2.1 para verificacion: (perfiles, puestos, workflows activos).
    pub fn runtime_counts(&self) -> Result<(i64, i64, i64)> {
        let conn = self.lock()?;
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok((count("SELECT COUNT(*) FROM runtime_profiles")?,
            count("SELECT COUNT(*) FROM runtime_posts")?,
            count("SELECT COUNT(*) FROM runtime_workflows WHERE active_version IS NOT NULL")?))
    }

    /// PUT /api/v1/runtime/posts/{post_id} {card_id|null} (E2.1):
    /// asignar NO mueve al agente de otros puestos (puede ocupar varios).
    /// J1: mismo agente en Ejecutor y Revisor de un workflow activo se
    /// bloquea por defecto; relajado por el operador, devuelve aviso.
    pub fn assign_post(&self, post_id: &str, card_id: Option<&str>) -> Result<Vec<String>> {
        self.assign_post_at(post_id, card_id, std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs())
    }

    pub fn assign_post_at(&self, post_id: &str, card_id: Option<&str>, now_unix: u64) -> Result<Vec<String>> {
        let mut conn = self.lock()?;
        let profile_of = |conn: &Connection, pid: &str| -> Option<String> {
            conn.query_row("SELECT profile_id FROM runtime_posts WHERE post_id=?1", [pid],
                |r| r.get::<_, Option<String>>(0)).ok().flatten()
        };
        let mut warnings = Vec::new();
        if let Some(cid) = card_id {
            let known = conn.query_row("SELECT 1 FROM agent_cards WHERE card_id = ?1", [cid], |_| Ok(())).is_ok();
            if !known { anyhow::bail!("unknown card_id: {cid}"); }
            if let Some(mine) = profile_of(&conn, post_id)
                && (mine == "ejecutor" || mine == "revisor")
            {
                let other = if mine == "ejecutor" { "revisor" } else { "ejecutor" };
                // ¿Ocupa ya el puesto contrario dentro de un workflow activo comun?
                let clash: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM runtime_posts p
                     JOIN runtime_workflow_nodes n ON n.post_id = p.post_id
                     JOIN runtime_workflows w ON w.workflow_id = n.workflow_id
                     WHERE p.card_id = ?1 AND p.profile_id = ?2 AND p.post_id <> ?3
                       AND w.active_version IS NOT NULL AND w.archived = 0
                       AND EXISTS (SELECT 1 FROM runtime_workflow_nodes n2
                                   WHERE n2.workflow_id = w.workflow_id AND n2.post_id = ?3)",
                    rusqlite::params![cid, other, post_id], |r| r.get(0))?;
                if clash > 0 {
                    if self.strict_separation_same_agent {
                        anyhow::bail!("same_agent_executor_reviewer: el mismo agente no puede trabajar y revisar en el mismo workflow (interruptor del operador para relajarlo)");
                    }
                    warnings.push("same_agent_executor_reviewer: la revision no sera independiente".into());
                }
            }
        }
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE runtime_post_assignments SET unassigned_at_unix=?2
             WHERE post_id=?1 AND unassigned_at_unix IS NULL",
            rusqlite::params![post_id, now_unix as i64])?;
        let changed = tx.execute(
            "UPDATE runtime_posts SET card_id=?2, version=version+1, updated_at_unix=?3 WHERE post_id=?1",
            rusqlite::params![post_id, card_id, now_unix as i64])?;
        if changed == 0 { anyhow::bail!("unknown post_id: {post_id}"); }
        if let Some(cid) = card_id {
            tx.execute(
                "INSERT INTO runtime_post_assignments (post_id,card_id,assigned_by,assigned_at_unix)
                 VALUES (?1,?2,'operator',?3)",
                rusqlite::params![post_id, cid, now_unix as i64])?;
        }
        tx.execute(
            "INSERT INTO runtime_audit_events (ts_unix,actor_kind,actor_id,action,object_type,object_id,detail_json)
             VALUES (?1,'operator','operator','post.assign','post',?2,?3)",
            rusqlite::params![now_unix as i64, post_id,
                serde_json::json!({"connected_agent_id": card_id, "warnings": warnings.clone()}).to_string()])?;
        tx.commit()?;
        Ok(warnings)
    }

    /// agent_ids attached a una card (para las consultas de nodos en SilvaDB).
    pub fn agents_for_card(&self, card_id: &str) -> Result<Vec<String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT agent_id FROM agent_card_sessions WHERE card_id = ?1
             UNION
             SELECT agent_id FROM agent_card_agents WHERE card_id = ?1
             ORDER BY agent_id",
        )?;
        let rows = stmt.query_map([card_id], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// E2.2: acceso al CRUD del Runtime con el mutex del store; los
    /// handlers solo-humano llaman aqui, nunca con la conexion suelta.
    pub fn with_runtime_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> crate::runtime_workflows::crud::CrudResult<T>,
    ) -> crate::runtime_workflows::crud::CrudResult<T> {
        let mut conn = self.lock()?;
        f(&mut conn)
    }

    /// Existe el puesto (404 limpio en el PUT).
    pub fn post_exists(&self, post_id: &str) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn
            .query_row("SELECT 1 FROM runtime_posts WHERE post_id = ?1", [post_id], |_| Ok(()))
            .is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep<'a>(h: &'a str, n: &'a str, w: &'a str, i: &'a str, owner: &'a str, op: bool, now: u64) -> EnrollParams<'a> {
        EnrollParams {
            harness: h,
            name: n,
            context_where: w,
            context_intent: i,
            owner_agent_id: owner,
            is_operator: op,
            now_unix: now,
        }
    }

    fn store_tmp(tag: &str) -> AgentCardStore {
        let dir = std::env::temp_dir().join(format!("u-cards-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        AgentCardStore::new(dir.join("agent_cards.db").to_str().unwrap()).unwrap()
    }

    #[test]
    fn enroll_es_idempotente_mismo_arnes_mismo_nombre() {
        let st = store_tmp("idem");
        let a = st.enroll(ep("opencode", "Deep", "worktree deep", "backend", "test-owner", true, 100)).unwrap();
        let b = st.enroll(ep("opencode", "deep ", "otra vez", "x", "test-owner", true, 200)).unwrap();
        assert!(a.created, "primera alta crea");
        assert!(!b.created, "segunda alta no crea");
        assert_eq!(a.card_id, b.card_id, "mismo arnes+nombre = misma card");
        assert_eq!(st.list().unwrap().len(), 1);
    }

    // MUTACION-TARGET: si card_id_for ignora el arnes (identidad solo por nombre),
    // este test falla: el mismo nombre en dos arneses debe dar cards distintas.
    #[test]
    fn mismo_nombre_en_distinto_arnes_da_distinta_card() {
        let st = store_tmp("crossharness");
        let a = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap();
        let b = st.enroll(ep("codex", "Deep", "", "", "test-owner", true, 100)).unwrap();
        assert_ne!(a.card_id, b.card_id, "el arnes forma parte de la identidad");
        assert_eq!(st.list().unwrap().len(), 2);
    }

    #[test]
    fn sesiones_se_acumulan_y_el_cierre_fija_ended_at() {
        let st = store_tmp("sessions");
        let card = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.open_session(&card, "s1", "agente-s1", 110, Some("1.0"), Some("glm")).unwrap();
        st.open_session(&card, "s2", "agente-s2", 120, None, None).unwrap();
        st.open_session(&card, "s1", "agente-s1", 130, None, None).unwrap(); // idempotente
        let d = st.get(&card).unwrap().unwrap();
        assert_eq!(d.sessions.len(), 2, "s1 repetido no duplica");
        assert!(d.sessions.iter().all(|s| s.ended_at.is_none()));
        st.close_session(&card, "s1", 140).unwrap();
        st.close_session(&card, "s1", 999).unwrap(); // ya cerrada: no toca
        let d = st.get(&card).unwrap().unwrap();
        assert_eq!(d.sessions.iter().find(|s| s.session_id == "s1").unwrap().ended_at, Some(140));
        assert_eq!(d.sessions.iter().find(|s| s.session_id == "s2").unwrap().ended_at, None);
    }

    #[test]
    fn renombrado_conserva_card_id_y_rechaza_colision_y_vacio() {
        let st = store_tmp("rename");
        let deep = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        let _otro = st.enroll(ep("opencode", "Buffy", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.rename(&deep, "Deep-Ops", "test-owner", true, 200).unwrap();
        let d = st.get(&deep).unwrap().unwrap();
        assert_eq!(d.summary.name, "deep-ops");
        assert_eq!(d.summary.card_id, deep, "el card_id NO cambia al renombrar");
        // El nombre nuevo choca con otra card del mismo arnes: rechazo, no mutacion.
        assert_eq!(st.rename(&deep, "buffy", "test-owner", true, 300), Err(RenameError::Collision));
        assert_eq!(st.get(&deep).unwrap().unwrap().summary.name, "deep-ops");
        assert_eq!(st.rename(&deep, "   ", "test-owner", true, 300), Err(RenameError::BadName));
        assert_eq!(st.rename("card-inexistente", "x", "test-owner", true, 300), Err(RenameError::NotFound));
    }

    // E2.1: instalacion limpia = 7 perfiles, 7 puestos sin asignar,
    // 4 workflows activos; un agente ocupa varios puestos sin moverse.
    #[test]
    fn e21_limpia_siete_puestos_y_agente_en_varios() {
        let st = store_tmp("posts");
        st.seed_posts_if_empty(100).unwrap();
        st.seed_posts_if_empty(100).unwrap(); // idempotente
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4));
        let posts = st.list_posts().unwrap();
        assert!(posts.iter().all(|p| p.card_id.is_none() && p.profile_id.is_some()));
        let card = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.assign_post("coordinador", Some(&card)).unwrap();
        st.assign_post("ejecutor", Some(&card)).unwrap(); // no mueve: suma
        let posts = st.list_posts().unwrap();
        assert_eq!(posts.iter().filter(|p| p.card_id.as_deref() == Some(card.as_str())).count(), 2);
        // La card no se duplica en el listado por ocupar dos puestos.
        assert_eq!(st.list().unwrap().iter().filter(|c| c.card_id == card).count(), 1);
        assert!(st.assign_post("coordinador", Some("card-inexistente")).is_err());
        st.assign_post("coordinador", None).unwrap();
        assert!(st.list_posts().unwrap().iter().find(|p| p.post_id == "coordinador").unwrap().card_id.is_none());
    }

    // J1: mismo agente Ejecutor+Revisor bloqueado por defecto; con el
    // interruptor del operador relajado, asigna y avisa.
    #[test]
    fn e21_j1_bloquea_por_defecto_y_relajado_avisa() {
        let st = store_tmp("j1-strict");
        let card = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.assign_post("ejecutor", Some(&card)).unwrap();
        let err = st.assign_post("revisor", Some(&card)).unwrap_err().to_string();
        assert!(err.contains("same_agent_executor_reviewer"), "{err}");
        assert!(st.list_posts().unwrap().iter().find(|p| p.post_id == "revisor").unwrap().card_id.is_none());

        let dir = std::env::temp_dir().join(format!("u-cards-test-j1-relaxed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = AgentCardStore::new_with_options(
            dir.join("agent_cards.db").to_str().unwrap(), true, false).unwrap();
        let card = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.assign_post("ejecutor", Some(&card)).unwrap();
        let warnings = st.assign_post("revisor", Some(&card)).unwrap();
        assert!(warnings.iter().any(|w| w.contains("same_agent_executor_reviewer")));
    }

    // Migracion sobre copia: base vieja con las 5 filas y 2 asignadas.
    #[test]
    fn e21_migracion_cinco_filas_conserva_ids_y_asignaciones() {
        let dir = std::env::temp_dir().join(format!("u-cards-test-migra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent_cards.db");
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE agent_cards (card_id TEXT PRIMARY KEY, harness TEXT NOT NULL,
                    name TEXT NOT NULL, born_at_unix INTEGER NOT NULL, last_seen_unix INTEGER NOT NULL,
                    birth_node_id TEXT, context_where TEXT NOT NULL DEFAULT '',
                    context_intent TEXT NOT NULL DEFAULT '', owner_agent_id TEXT NOT NULL DEFAULT '');
                 CREATE TABLE runtime_posts (post_id TEXT PRIMARY KEY, kind TEXT NOT NULL,
                    label TEXT NOT NULL, card_id TEXT);
                 CREATE UNIQUE INDEX idx_runtime_posts_card ON runtime_posts(card_id) WHERE card_id IS NOT NULL;
                 INSERT INTO agent_cards VALUES ('card-1','opencode','uno',1,1,NULL,'','','op');
                 INSERT INTO agent_cards VALUES ('card-2','opencode','dos',1,1,NULL,'','','op');
                 INSERT INTO runtime_posts VALUES ('tl','TL','Mesa del TL','card-1');
                 INSERT INTO runtime_posts VALUES ('operario','operario','Puesto de operario',NULL);
                 INSERT INTO runtime_posts VALUES ('worker','worker','Puesto de worker','card-2');
                 INSERT INTO runtime_posts VALUES ('barredor','barredor','Puesto del barredor',NULL);
                 INSERT INTO runtime_posts VALUES ('revisor','revisor','Puesto de revision',NULL);").unwrap();
        }
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        // 7 perfiles, 8 puestos (operario y worker comparten Ejecutor), 4 workflows.
        assert_eq!(st.runtime_counts().unwrap(), (7, 8, 4));
        let posts = st.list_posts().unwrap();
        let get = |id: &str| posts.iter().find(|p| p.post_id == id).unwrap();
        assert_eq!(get("tl").card_id.as_deref(), Some("card-1"));
        assert_eq!(get("tl").profile_id.as_deref(), Some("coordinador"));
        assert_eq!(get("worker").card_id.as_deref(), Some("card-2"));
        assert_eq!(get("worker").profile_id.as_deref(), Some("ejecutor"));
        assert_eq!(get("barredor").profile_id.as_deref(), Some("vigia"));
        assert!(get("auditor").card_id.is_none());
        // Copia previa creada junto a la base.
        assert!(std::fs::read_dir(&dir).unwrap().flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".pre-e21-")));
        // Reabrir: 0 cambios.
        drop(st);
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 8, 4));
        assert_eq!(st.list_posts().unwrap().iter().find(|p| p.post_id == "tl").unwrap().card_id.as_deref(), Some("card-1"));
    }

    // U-RT-SEED-LIMPIA + E2.1 (rebase sobre e0288904): instalacion limpia
    // trae la pila de serie (7 puestos) SIN asignaciones de flota; el
    // operador elige quien ocupa cada uno. Re-sembrar no pisa su eleccion.
    // MUTACION-TARGET: asignar una card por defecto en el seed, o que el
    // re-seed pise la asignacion, pone este test en rojo.
    #[test]
    fn seed_limpio_sin_flota_idempotente_no_pisa_al_operador() {
        let st = store_tmp("seed-limpia-e22");
        let posts = st.list_posts().unwrap();
        assert_eq!(posts.len(), 7, "pila de serie E2.1: 7 puestos");
        assert!(posts.iter().all(|p| p.card_id.is_none()),
            "sin flota preasignada: lo elige el operador");
        for p in &posts {
            let texto = format!("{} {} {}", p.post_id, p.kind, p.label).to_lowercase();
            for nombre in ["deep", "mimo", "buffy", "hermes", "antigravity", "claude", "qwen"] {
                assert!(!texto.contains(nombre), "sin nombres de flota en el seed: {texto}");
            }
        }
        let card = st.enroll(ep("harness-operador", "agente-operador", "", "", "test-owner", true, 100))
            .unwrap().card_id;
        st.assign_post("coordinador", Some(&card)).unwrap();
        assert_eq!(st.seed_posts_if_empty(200).unwrap(), 0, "idempotente: 0 nuevos");
        let posts = st.list_posts().unwrap();
        assert_eq!(posts.iter().find(|p| p.post_id == "coordinador").unwrap().card_id.as_deref(),
            Some(card.as_str()), "el re-seed no pisa la asignacion del operador");
        assert!(posts.iter().filter(|p| p.post_id != "coordinador").all(|p| p.card_id.is_none()));
    }

    // E2.2 migracion v2 sobre copia: base v1 con workflows, sin
    // cloned_from. Al abrir: copia pre-e22 junto a la base, columna
    // creada, datos intactos; reabrir no crea otra copia.
    // MUTACION: quitar la copia previa o el ALTER pone esto en rojo.
    #[test]
    fn e22_migracion_v2_sobre_copia_idempotente() {
        let dir = std::env::temp_dir().join(format!("u-cards-test-migra-v2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent_cards.db");
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4));
        drop(st);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE runtime_workflows DROP COLUMN cloned_from;
                 UPDATE runtime_schema_meta SET value='1' WHERE key='schema_version';").unwrap();
        }
        let backups = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pre-e22-")).count();
        assert_eq!(backups(&dir), 0);
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4), "datos intactos tras migrar");
        assert_eq!(backups(&dir), 1, "copia previa pre-e22 creada");
        let cloned: Option<String> = Connection::open(&path).unwrap().query_row(
            "SELECT cloned_from FROM runtime_workflows WHERE workflow_id='desarrollo'",
            [], |r| r.get(0)).unwrap();
        assert!(cloned.is_none());
        drop(st);
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4));
        assert_eq!(backups(&dir), 1, "reabrir es idempotente: sin copia nueva");
    }

    // Ronda6-11 migracion v3 sobre copia: base v2 sin archive_mode y un
    // workflow ya archivado. Al abrir: copia pre-ronda6-11, columna
    // creada y lo archivado queda en `drain` (defecto de Jose: no parar
    // nada por sorpresa al migrar); reabrir no crea otra copia.
    // MUTACION: quitar la copia, el ALTER o el relleno drain pone rojo.
    #[test]
    fn r611_migracion_v3_archive_mode_sobre_copia_idempotente() {
        let dir = std::env::temp_dir().join(format!("u-cards-test-migra-v3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent_cards.db");
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4));
        drop(st);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "UPDATE runtime_workflows SET archived=1 WHERE workflow_id='desarrollo';
                 ALTER TABLE runtime_workflows DROP COLUMN archive_mode;
                 UPDATE runtime_schema_meta SET value='2' WHERE key='schema_version';").unwrap();
        }
        let backups = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pre-ronda6-11-")).count();
        assert_eq!(backups(&dir), 0);
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4), "datos intactos tras migrar");
        assert_eq!(backups(&dir), 1, "copia previa pre-ronda6-11 creada");
        let mode: Option<String> = Connection::open(&path).unwrap().query_row(
            "SELECT archive_mode FROM runtime_workflows WHERE workflow_id='desarrollo'",
            [], |r| r.get(0)).unwrap();
        assert_eq!(mode.as_deref(), Some("drain"), "archivado previo = drain");
        let mode: Option<String> = Connection::open(&path).unwrap().query_row(
            "SELECT archive_mode FROM runtime_workflows WHERE workflow_id='investigacion'",
            [], |r| r.get(0)).unwrap();
        assert!(mode.is_none(), "no archivado = sin modo");
        drop(st);
        let st = AgentCardStore::new(path.to_str().unwrap()).unwrap();
        assert_eq!(st.runtime_counts().unwrap(), (7, 7, 4));
        assert_eq!(backups(&dir), 1, "reabrir es idempotente: sin copia nueva");
    }

    #[test]
    fn sesion_por_agent_id_y_sin_secretos_en_el_snapshot() {
        let st = store_tmp("agents");
        let card = st.enroll(ep("opencode", "Deep", "token-secreto-123", "", "test-owner", true, 100)).unwrap().card_id;
        st.attach_agent(&card, "deep-1", 100).unwrap();
        assert_eq!(st.card_for_agent("deep-1").unwrap().as_deref(), Some(card.as_str()));
        st.attach_agent(&card, "deep-1", 200).unwrap(); // re-attach idempotente
        assert_eq!(st.card_for_agent("deep-1").unwrap().as_deref(), Some(card.as_str()));
        // Sin secretos: ni el listado ni el detalle exponen el contexto de nacimiento.
        let full = serde_json::to_string(&st.get(&card).unwrap().unwrap()).unwrap();
        assert!(!full.contains("token-secreto-123"), "el contexto de birth no sale por la API");
        assert!(!full.contains("context"), "no hay campo context en el snapshot publico");
    }

    // ── U-RT-ALTA: dueño de la card (ACL por token) ───────────────────────

    #[test]
    fn otro_owner_no_reutiliza_ni_renombra_la_card() {
        let st = store_tmp("owner-acl");
        let card = st.enroll(ep("opencode", "Deep", "", "", "alice", false, 100)).unwrap().card_id;
        // Suplantacion: mismo arnes+nombre con OTRO token => 403, no se reutiliza.
        assert!(matches!(
            st.enroll(ep("opencode", "Deep", "", "", "bob", false, 200)),
            Err(EnrollError::Forbidden)
        ));
        // El mismo duenio si re-enrola (idempotente).
        let again = st.enroll(ep("opencode", "Deep", "", "", "alice", false, 300)).unwrap();
        assert!(!again.created);
        assert_eq!(again.card_id, card);
        // Renombrar: solo el duenio.
        assert_eq!(st.rename(&card, "Deep2", "bob", false, 400), Err(RenameError::Forbidden));
        st.rename(&card, "Deep2", "alice", false, 400).unwrap();
        assert_eq!(st.get(&card).unwrap().unwrap().summary.name, "deep2");
    }

    #[test]
    fn owner_queda_en_el_snapshot_y_owner_of() {
        let st = store_tmp("owner-snap");
        let card = st.enroll(ep("opencode", "Deep", "", "", "alice", true, 100)).unwrap().card_id;
        assert_eq!(st.owner_of(&card).unwrap().as_deref(), Some("alice"));
        let summary = st.list().unwrap().into_iter().find(|c| c.card_id == card).unwrap();
        assert_eq!(summary.owner_agent_id, "alice");
        assert_eq!(st.owner_of("card-inexistente").unwrap(), None);
    }

    #[test]
    fn owner_vacio_solo_operador() {
        let st = store_tmp("owner-vacio");
        // El operador crea una card SIN duenio (owner="").
        let card = st.enroll(ep("opencode", "Deep", "", "", "", true, 100)).unwrap().card_id;
        // Un agente con binding distinto NO puede adoptarla (F1 TL/deep2).
        assert!(matches!(
            st.enroll(ep("opencode", "Deep", "", "", "alice", false, 200)),
            Err(EnrollError::Forbidden)
        ));
        // Ni renombrarla.
        assert_eq!(st.rename(&card, "Deep2", "alice", false, 300), Err(RenameError::Forbidden));
        // El operador si: re-enroll idempotente y rename.
        let again = st.enroll(ep("opencode", "Deep", "", "", "", true, 400)).unwrap();
        assert!(!again.created);
        st.rename(&card, "Deep2", "", true, 400).unwrap();
        assert_eq!(st.get(&card).unwrap().unwrap().summary.name, "deep2");
    }
}
