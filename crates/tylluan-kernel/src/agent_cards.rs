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

/// Fila de puesto del flujo: (post_id, kind, label, card_id|null).
/// (clippy::type_complexity: el alias evita la tupla desnuda en la firma.)
pub type RuntimePost = (String, String, String, Option<String>);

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
}

impl AgentCardStore {
    pub fn new(db_path: &str) -> Result<Self> {
        let conn = crate::config::open_db(std::path::Path::new(db_path))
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
        Ok(Self { conn: std::sync::Mutex::new(conn) })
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
                    p.post_id, c.birth_node_id, c.owner_agent_id
             FROM agent_cards c
             LEFT JOIN runtime_posts p ON p.card_id = c.card_id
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

    /// Puestos del flujo: seed idempotente de los 5 base genericos (TL incluido).
    /// Instalacion limpia: sin asignaciones de flota (card_id NULL en todos);
    /// quien ocupa cada puesto lo elige el operador. ON CONFLICT DO NOTHING:
    /// re-sembrar no crea duplicados ni pisa una asignacion ya hecha.
    pub fn seed_posts_if_empty(&self, now_unix: u64) -> Result<usize> {
        let conn = self.lock()?;
        let base: [(&str, &str, &str); 5] = [
            ("tl", "TL", "Mesa del TL"),
            ("operario", "operario", "Puesto de operario"),
            ("worker", "worker", "Puesto de worker"),
            ("barredor", "barredor", "Puesto del barredor"),
            ("revisor", "revisor", "Puesto de revision"),
        ];
        let mut seeded = 0;
        for (post_id, kind, label) in base {
            seeded += conn.execute(
                "INSERT INTO runtime_posts (post_id, kind, label, card_id)
                 VALUES (?1, ?2, ?3, NULL)
                 ON CONFLICT(post_id) DO NOTHING",
                rusqlite::params![post_id, kind, label],
            )?;
        }
        let _ = now_unix;
        Ok(seeded)
    }

    /// GET /api/v1/runtime/posts
    pub fn list_posts(&self) -> Result<Vec<RuntimePost>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT post_id, kind, label, card_id FROM runtime_posts ORDER BY post_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// PUT /api/v1/runtime/posts/{post_id} {card_id|null}:
    /// 1 card por puesto y card en 1 puesto; asignar la mueve (quita del anterior).
    pub fn assign_post(&self, post_id: &str, card_id: Option<&str>) -> Result<()> {
        let conn = self.lock()?;
        if let Some(cid) = card_id {
            // Inline: self.card_exists volveria a lockear el mismo mutex (deadlock).
            let known = conn.query_row("SELECT 1 FROM agent_cards WHERE card_id = ?1", [cid], |_| Ok(())).is_ok();
            if !known {
                anyhow::bail!("unknown card_id: {cid}");
            }
        }
        let clear = conn.execute(
            "UPDATE runtime_posts SET card_id = NULL WHERE card_id = ?1",
            rusqlite::params![card_id],
        )?;
        let _ = clear;
        conn.execute(
            "UPDATE runtime_posts SET card_id = ?2 WHERE post_id = ?1",
            rusqlite::params![post_id, card_id],
        )?;
        Ok(())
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

    #[test]
    fn puestos_1_card_por_puesto_y_asignar_mueve() {
        let st = store_tmp("posts");
        st.seed_posts_if_empty(100).unwrap();
        st.seed_posts_if_empty(100).unwrap(); // idempotente
        assert_eq!(st.list_posts().unwrap().len(), 5);
        let card = st.enroll(ep("opencode", "Deep", "", "", "test-owner", true, 100)).unwrap().card_id;
        st.assign_post("tl", Some(&card)).unwrap();
        st.assign_post("worker", Some(&card)).unwrap(); // mover: tl queda libre
        let posts = st.list_posts().unwrap();
        let tl = posts.iter().find(|p| p.0 == "tl").unwrap();
        let worker = posts.iter().find(|p| p.0 == "worker").unwrap();
        assert!(tl.3.is_none(), "la card se muevo, no se duplica");
        assert_eq!(worker.3.as_deref(), Some(card.as_str()));
        let summary = st.list().unwrap().into_iter().find(|c| c.card_id == card).unwrap();
        assert_eq!(summary.post_id.as_deref(), Some("worker"));
        assert!(st.assign_post("tl", Some("card-inexistente")).is_err(), "card desconocida rechazada");
        st.assign_post("tl", None).unwrap(); // vaciar puesto es valido
        assert!(st.list_posts().unwrap().iter().find(|p| p.0 == "tl").unwrap().3.is_none());
    }

    // U-RT-SEED-LIMPIA (decision Jose/TL): instalacion limpia trae los 5
    // puestos base genericos, TL incluido, SIN asignaciones de flota
    // (card_id NULL); el operador elige quien ocupa cada uno.
    // MUTACION-TARGET: quitar el puesto tl del seed (o asignar una card por
    // defecto) pone este test en rojo.
    #[test]
    fn seed_limpio_cinco_puestos_base_sin_flota_idempotente() {
        // Store limpio de verdad: directorio nuevo, borrado si existiera.
        let dir = std::env::temp_dir().join(format!(
            "u-cards-test-seed-limpia-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = AgentCardStore::new(dir.join("agent_cards.db").to_str().unwrap()).unwrap();
        assert!(st.list_posts().unwrap().is_empty(), "store limpio: sin puestos");
        assert!(st.list().unwrap().is_empty(), "store limpio: sin cards de flota");

        assert_eq!(st.seed_posts_if_empty(100).unwrap(), 5, "seed crea los 5 base");
        // list_posts ordena por post_id. Igualdad exacta: ni un puesto mas,
        // labels genericos y card_id None en todos (sin flota preasignada).
        let esperado: Vec<RuntimePost> = [
            ("barredor", "barredor", "Puesto del barredor"),
            ("operario", "operario", "Puesto de operario"),
            ("revisor", "revisor", "Puesto de revision"),
            ("tl", "TL", "Mesa del TL"),
            ("worker", "worker", "Puesto de worker"),
        ]
        .iter()
        .map(|(id, kind, label)| (id.to_string(), kind.to_string(), label.to_string(), None))
        .collect();
        let posts = st.list_posts().unwrap();
        assert_eq!(posts, esperado, "exactamente los 5 base, todos card_id None");
        for (post_id, kind, label, _) in &posts {
            let texto = format!("{post_id} {kind} {label}").to_lowercase();
            for nombre_flota in ["deep", "mimo", "buffy", "hermes", "antigravity", "claude", "qwen"] {
                assert!(!texto.contains(nombre_flota), "sin nombres de flota en el seed: {texto}");
            }
        }

        // El operador elige: asigna su card al puesto tl entre medias.
        let card = st
            .enroll(ep("harness-operador", "agente-operador", "", "", "test-owner", true, 100))
            .unwrap()
            .card_id;
        st.assign_post("tl", Some(&card)).unwrap();

        // Segunda llamada: 0 nuevos y no pisa la asignacion del operador.
        assert_eq!(st.seed_posts_if_empty(200).unwrap(), 0, "idempotente: 0 nuevos");
        let posts = st.list_posts().unwrap();
        assert_eq!(posts.len(), 5);
        assert_eq!(
            posts.iter().find(|p| p.0 == "tl").unwrap().3.as_deref(),
            Some(card.as_str()),
            "el re-seed no pisa la asignacion del operador"
        );
        assert!(
            posts.iter().filter(|p| p.0 != "tl").all(|p| p.3.is_none()),
            "el resto sigue sin asignar: lo elige el operador"
        );
        let _ = std::fs::remove_dir_all(&dir);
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
