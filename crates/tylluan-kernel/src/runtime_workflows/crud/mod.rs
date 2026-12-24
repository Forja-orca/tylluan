//! E2.2 CRUD del Runtime (perfiles, puestos, workflows) sobre las tablas
//! E2.1. Solo lo invocan handlers solo-humano (cap. D s5.2/s14); aqui se
//! imponen validacion, versiones optimistas, builtin de solo lectura,
//! J1 al activar y auditoria en la misma transaccion que el cambio.

use super::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

#[derive(Debug)]
pub enum CrudError {
    NotFound(&'static str),
    AlreadyExists(String),
    VersionConflict(i64),
    InUse(Vec<String>),
    BuiltinReadonly,
    Validation(ValidationReport),
    Invalid(String),
    Db(anyhow::Error),
}
impl CrudError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::AlreadyExists(_) => "already_exists",
            Self::VersionConflict(_) => "version_conflict",
            Self::InUse(_) => "in_use",
            Self::BuiltinReadonly => "builtin_readonly",
            Self::Validation(_) => "validation_failed",
            Self::Invalid(_) => "invalid_field",
            Self::Db(_) => "internal",
        }
    }
}
impl std::fmt::Display for CrudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(what) => write!(f, "not_found: {what}"),
            Self::AlreadyExists(id) => write!(f, "already_exists: {id}"),
            Self::VersionConflict(v) => write!(f, "version_conflict: vigente {v}"),
            Self::InUse(list) => write!(f, "in_use: {}", list.join(",")),
            Self::BuiltinReadonly => write!(f, "builtin_readonly: clonalo para editarlo"),
            Self::Validation(r) => write!(f, "validation_failed: {} errores", r.errors.len()),
            Self::Invalid(m) => write!(f, "invalid_field: {m}"),
            Self::Db(e) => write!(f, "internal: {e}"),
        }
    }
}
impl From<rusqlite::Error> for CrudError {
    fn from(e: rusqlite::Error) -> Self { Self::Db(e.into()) }
}
impl From<anyhow::Error> for CrudError {
    fn from(e: anyhow::Error) -> Self { Self::Db(e) }
}
impl From<serde_json::Error> for CrudError {
    fn from(e: serde_json::Error) -> Self { Self::Db(e.into()) }
}
pub type CrudResult<T> = Result<T, CrudError>;

pub(crate) fn audit(conn: &Connection, now: i64, actor: &str, action: &str,
         object_type: &str, object_id: &str, detail: &str) -> CrudResult<()> {
    conn.execute(
        "INSERT INTO runtime_audit_events (ts_unix,actor_kind,actor_id,action,object_type,object_id,detail_json)
         VALUES (?1,'operator',?2,?3,?4,?5,?6)",
        params![now, actor, action, object_type, object_id, detail])?;
    Ok(())
}

// ── Perfiles ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ProfileRecord {
    #[serde(flatten)] pub def: ProfileDef,
    pub is_builtin: bool,
    pub enabled: bool,
    pub version: i64,
    pub cloned_from: Option<String>,
    pub content_hash: String,
}

fn profile_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileRecord> {
    let parse = |s: String| serde_json::from_str::<serde_json::Value>(&s)
        .unwrap_or(serde_json::Value::Null);
    let opt_parse = |s: Option<String>| s.map(parse).unwrap_or(serde_json::Value::Null);
    let def_json = serde_json::json!({
        "profile_id": row.get::<_, String>(0)?, "name": row.get::<_, String>(1)?,
        "description": row.get::<_, String>(2)?, "prompt": row.get::<_, String>(3)?,
        "norms": row.get::<_, String>(4)?, "skills": parse(row.get::<_, String>(5)?),
        "role_tier": row.get::<_, String>(6)?,
        "guilds_allow": opt_parse(row.get::<_, Option<String>>(7)?),
        "memory_scope": row.get::<_, String>(8)?, "scope_kind": row.get::<_, String>(9)?,
        "tool_classes_allow": opt_parse(row.get::<_, Option<String>>(10)?),
        "tool_classes_deny": parse(row.get::<_, String>(11)?),
        "tools_allow": parse(row.get::<_, String>(12)?),
        "tools_deny": parse(row.get::<_, String>(13)?),
        "effect_ceiling": row.get::<_, String>(14)?,
    });
    let def: ProfileDef = serde_json::from_value(def_json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(ProfileRecord {
        def,
        is_builtin: row.get::<_, i64>(15)? != 0,
        enabled: row.get::<_, i64>(16)? != 0,
        version: row.get(17)?,
        cloned_from: row.get(18)?,
        content_hash: row.get(19)?,
    })
}
const PROFILE_COLS: &str = "profile_id,name,description,prompt,norms,skills,role_tier,\
    guilds_allow,memory_scope,scope_kind,tool_classes_allow,tool_classes_deny,\
    tools_allow,tools_deny,effect_ceiling,is_builtin,enabled,version,cloned_from,content_hash";

pub fn list_profiles(conn: &Connection) -> CrudResult<Vec<ProfileRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PROFILE_COLS} FROM runtime_profiles ORDER BY profile_id"))?;
    let rows = stmt.query_map([], profile_from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}
pub fn get_profile(conn: &Connection, id: &str) -> CrudResult<Option<ProfileRecord>> {
    Ok(conn.query_row(&format!(
        "SELECT {PROFILE_COLS} FROM runtime_profiles WHERE profile_id=?1"),
        [id], profile_from_row).optional()?)
}

fn insert_profile(conn: &Connection, def: &ProfileDef, cloned_from: Option<&str>,
                  actor: &str, now: i64) -> CrudResult<ProfileRecord> {
    let hash = content_hash(def);
    let json_list = |v: &Option<Vec<String>>| v.as_ref().map(|i| serde_json::to_string(i).unwrap_or_default());
    let tc_list = |v: &Option<Vec<ToolClass>>| v.as_ref().map(|i| serde_json::to_string(i).unwrap_or_default());
    conn.execute(
        "INSERT INTO runtime_profiles (profile_id,name,description,prompt,norms,skills,role_tier,
            guilds_allow,memory_scope,scope_kind,tool_classes_allow,tool_classes_deny,tools_allow,
            tools_deny,effect_ceiling,is_builtin,cloned_from,content_hash,created_by,created_at_unix,updated_at_unix)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,0,?16,?17,?18,?19,?19)",
        params![def.profile_id, def.name, def.description, def.prompt, def.norms,
            serde_json::to_string(&def.skills)?, def.role_tier.as_str(), json_list(&def.guilds_allow),
            def.memory_scope.as_str(), def.scope_kind.as_str(), tc_list(&def.tool_classes_allow),
            serde_json::to_string(&def.tool_classes_deny)?, serde_json::to_string(&def.tools_allow)?,
            serde_json::to_string(&def.tools_deny)?, def.effect_ceiling.as_str(),
            cloned_from, hash, actor, now])?;
    conn.execute(
        "INSERT INTO runtime_profile_versions (profile_id,version,snapshot_json,content_hash,created_by,created_at_unix)
         VALUES (?1,1,?2,?3,?4,?5)",
        params![def.profile_id, serde_json::to_string(def)?, hash, actor, now])?;
    get_profile(conn, &def.profile_id)?.ok_or(CrudError::NotFound("profile"))
}

pub fn create_profile(conn: &mut Connection, def: &ProfileDef, confirm_admin: bool,
                      actor: &str, now: i64) -> CrudResult<ProfileRecord> {
    let report = validate_profile(def, confirm_admin);
    if !report.valid { return Err(CrudError::Validation(report)); }
    if get_profile(conn, &def.profile_id)?.is_some() {
        return Err(CrudError::AlreadyExists(def.profile_id.clone()));
    }
    let tx = conn.transaction()?;
    let rec = insert_profile(&tx, def, None, actor, now)?;
    audit(&tx, now, actor, "profile.create", "profile", &def.profile_id, "{}")?;
    tx.commit()?;
    Ok(rec)
}

pub fn update_profile(conn: &mut Connection, def: &ProfileDef, expected_version: i64,
                      enabled: Option<bool>, confirm_admin: bool,
                      actor: &str, now: i64) -> CrudResult<ProfileRecord> {
    let cur = get_profile(conn, &def.profile_id)?.ok_or(CrudError::NotFound("profile"))?;
    if cur.is_builtin { return Err(CrudError::BuiltinReadonly); }
    if cur.version != expected_version { return Err(CrudError::VersionConflict(cur.version)); }
    let report = validate_profile(def, confirm_admin);
    if !report.valid { return Err(CrudError::Validation(report)); }
    let hash = content_hash(def);
    let json_list = |v: &Option<Vec<String>>| v.as_ref().map(|i| serde_json::to_string(i).unwrap_or_default());
    let tc_list = |v: &Option<Vec<ToolClass>>| v.as_ref().map(|i| serde_json::to_string(i).unwrap_or_default());
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE runtime_profiles SET name=?2,description=?3,prompt=?4,norms=?5,skills=?6,role_tier=?7,
            guilds_allow=?8,memory_scope=?9,scope_kind=?10,tool_classes_allow=?11,tool_classes_deny=?12,
            tools_allow=?13,tools_deny=?14,effect_ceiling=?15,enabled=?16,version=version+1,
            content_hash=?17,updated_at_unix=?18 WHERE profile_id=?1 AND version=?19",
        params![def.profile_id, def.name, def.description, def.prompt, def.norms,
            serde_json::to_string(&def.skills)?, def.role_tier.as_str(), json_list(&def.guilds_allow),
            def.memory_scope.as_str(), def.scope_kind.as_str(), tc_list(&def.tool_classes_allow),
            serde_json::to_string(&def.tool_classes_deny)?, serde_json::to_string(&def.tools_allow)?,
            serde_json::to_string(&def.tools_deny)?, def.effect_ceiling.as_str(),
            enabled.unwrap_or(cur.enabled) as i64, hash, now, expected_version])?;
    if changed == 0 { return Err(CrudError::VersionConflict(cur.version)); }
    tx.execute(
        "INSERT INTO runtime_profile_versions (profile_id,version,snapshot_json,content_hash,created_by,created_at_unix)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![def.profile_id, cur.version + 1, serde_json::to_string(def)?, hash, actor, now])?;
    audit(&tx, now, actor, "profile.update", "profile", &def.profile_id,
          &serde_json::json!({"version": cur.version + 1}).to_string())?;
    let rec = get_profile(&tx, &def.profile_id)?.ok_or(CrudError::NotFound("profile"))?;
    tx.commit()?;
    Ok(rec)
}

pub fn clone_profile(conn: &mut Connection, src: &str, new_id: &str,
                     actor: &str, now: i64) -> CrudResult<ProfileRecord> {
    if !is_slug(new_id) { return Err(CrudError::Invalid("new profile_id no es slug".into())); }
    let cur = get_profile(conn, src)?.ok_or(CrudError::NotFound("profile"))?;
    if get_profile(conn, new_id)?.is_some() {
        return Err(CrudError::AlreadyExists(new_id.to_string()));
    }
    // Clonar copia el prompt que un humano escribio/aprobo en el origen;
    // el clon nace editable y su procedencia queda en cloned_from.
    let mut def = cur.def.clone();
    def.profile_id = new_id.to_string();
    let tx = conn.transaction()?;
    let rec = insert_profile(&tx, &def, Some(src), actor, now)?;
    audit(&tx, now, actor, "profile.clone", "profile", new_id,
          &serde_json::json!({"cloned_from": src}).to_string())?;
    tx.commit()?;
    Ok(rec)
}

pub fn delete_profile(conn: &mut Connection, id: &str, actor: &str, now: i64) -> CrudResult<()> {
    let cur = get_profile(conn, id)?.ok_or(CrudError::NotFound("profile"))?;
    if cur.is_builtin { return Err(CrudError::BuiltinReadonly); }
    let used: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT post_id FROM runtime_posts WHERE profile_id=?1 ORDER BY post_id")?;
        stmt.query_map([id], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?
    };
    if !used.is_empty() { return Err(CrudError::InUse(used)); }
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM runtime_profile_versions WHERE profile_id=?1", [id])?;
    tx.execute("DELETE FROM runtime_profiles WHERE profile_id=?1", [id])?;
    audit(&tx, now, actor, "profile.delete", "profile", id, "{}")?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ProfileVersion {
    pub version: i64, pub content_hash: String,
    pub created_by: String, pub created_at_unix: i64,
    pub snapshot: ProfileDef,
}
pub fn profile_versions(conn: &Connection, id: &str) -> CrudResult<Vec<ProfileVersion>> {
    if get_profile(conn, id)?.is_none() { return Err(CrudError::NotFound("profile")); }
    let mut stmt = conn.prepare(
        "SELECT version,content_hash,created_by,created_at_unix,snapshot_json
         FROM runtime_profile_versions WHERE profile_id=?1 ORDER BY version")?;
    let rows = stmt.query_map([id], |r| Ok((
        r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
        r.get::<_, i64>(3)?, r.get::<_, String>(4)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (version, content_hash, created_by, created_at_unix, snap) = row?;
        out.push(ProfileVersion { version, content_hash, created_by, created_at_unix,
            snapshot: serde_json::from_str(&snap)? });
    }
    Ok(out)
}

// ── Puestos ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct PostRecord {
    pub post_id: String, pub kind: String, pub label: String,
    pub description: String, pub profile_id: Option<String>,
    pub connected_agent_id: Option<String>, pub card_id: Option<String>,
    pub enabled: bool, pub limit_always: bool,
    pub sort_order: i64, pub version: i64,
}
fn post_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PostRecord> {
    let card: Option<String> = row.get(5)?;
    Ok(PostRecord {
        post_id: row.get(0)?, kind: row.get(1)?, label: row.get(2)?,
        description: row.get(3)?, profile_id: row.get(4)?,
        connected_agent_id: card.clone(), card_id: card,
        enabled: row.get::<_, i64>(6)? != 0, limit_always: row.get::<_, i64>(7)? != 0,
        sort_order: row.get(8)?, version: row.get(9)?,
    })
}
const POST_COLS: &str = "post_id,kind,label,description,profile_id,card_id,enabled,limit_always,sort_order,version";
pub fn get_post(conn: &Connection, id: &str) -> CrudResult<Option<PostRecord>> {
    Ok(conn.query_row(&format!("SELECT {POST_COLS} FROM runtime_posts WHERE post_id=?1"),
        [id], post_from_row).optional()?)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostWrite {
    pub post_id: String,
    pub label: String,
    #[serde(default)] pub description: String,
    #[serde(default)] pub profile_id: Option<String>,
    #[serde(default = "default_true")] pub enabled: bool,
    #[serde(default)] pub limit_always: bool,
    #[serde(default)] pub sort_order: i64,
}
fn default_true() -> bool { true }

fn check_post_write(conn: &Connection, w: &PostWrite) -> CrudResult<()> {
    if !is_slug(&w.post_id) { return Err(CrudError::Invalid("post_id no es slug".into())); }
    if w.label.is_empty() || w.label.chars().count() > 80 {
        return Err(CrudError::Invalid("label obligatorio y corto".into()));
    }
    if let Some(pid) = &w.profile_id && get_profile(conn, pid)?.is_none() {
        return Err(CrudError::Invalid(format!("profile_id desconocido: {pid}")));
    }
    Ok(())
}

pub fn create_post(conn: &mut Connection, w: &PostWrite, actor: &str, now: i64)
    -> CrudResult<PostRecord> {
    check_post_write(conn, w)?;
    if get_post(conn, &w.post_id)?.is_some() {
        return Err(CrudError::AlreadyExists(w.post_id.clone()));
    }
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO runtime_posts (post_id,kind,label,description,profile_id,card_id,enabled,
            limit_always,sort_order,created_at_unix,updated_at_unix)
         VALUES (?1,?1,?2,?3,?4,NULL,?5,?6,?7,?8,?8)",
        params![w.post_id, w.label, w.description, w.profile_id,
            w.enabled as i64, w.limit_always as i64, w.sort_order, now])?;
    audit(&tx, now, actor, "post.create", "post", &w.post_id, "{}")?;
    let rec = get_post(&tx, &w.post_id)?.ok_or(CrudError::NotFound("post"))?;
    tx.commit()?;
    Ok(rec)
}

pub fn update_post(conn: &mut Connection, w: &PostWrite, expected_version: i64,
                   actor: &str, now: i64) -> CrudResult<PostRecord> {
    check_post_write(conn, w)?;
    let cur = get_post(conn, &w.post_id)?.ok_or(CrudError::NotFound("post"))?;
    if cur.version != expected_version { return Err(CrudError::VersionConflict(cur.version)); }
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE runtime_posts SET label=?2,description=?3,profile_id=?4,enabled=?5,
            limit_always=?6,sort_order=?7,version=version+1,updated_at_unix=?8
         WHERE post_id=?1 AND version=?9",
        params![w.post_id, w.label, w.description, w.profile_id, w.enabled as i64,
            w.limit_always as i64, w.sort_order, now, expected_version])?;
    if changed == 0 { return Err(CrudError::VersionConflict(cur.version)); }
    audit(&tx, now, actor, "post.update", "post", &w.post_id, "{}")?;
    let rec = get_post(&tx, &w.post_id)?.ok_or(CrudError::NotFound("post"))?;
    tx.commit()?;
    Ok(rec)
}

pub fn delete_post(conn: &mut Connection, id: &str, actor: &str, now: i64) -> CrudResult<()> {
    if get_post(conn, id)?.is_none() { return Err(CrudError::NotFound("post")); }
    // En uso por workflow ACTIVO: 409 con la lista (D s11.1). Solo en
    // borradores: se borra y el borrador valida con unknown_post visible.
    let used: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT w.workflow_id FROM runtime_workflow_nodes n
             JOIN runtime_workflows w ON w.workflow_id=n.workflow_id
             WHERE n.post_id=?1 AND w.active_version IS NOT NULL AND w.archived=0
             ORDER BY w.workflow_id")?;
        stmt.query_map([id], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?
    };
    if !used.is_empty() { return Err(CrudError::InUse(used)); }
    let tx = conn.transaction()?;
    tx.execute("UPDATE runtime_post_assignments SET unassigned_at_unix=?2
                WHERE post_id=?1 AND unassigned_at_unix IS NULL", params![id, now])?;
    tx.execute("DELETE FROM runtime_posts WHERE post_id=?1", [id])?;
    audit(&tx, now, actor, "post.delete", "post", id, "{}")?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn test_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE agent_cards (card_id TEXT PRIMARY KEY, harness TEXT NOT NULL DEFAULT '',
                name TEXT NOT NULL DEFAULT '', born_at_unix INTEGER NOT NULL DEFAULT 0,
                last_seen_unix INTEGER NOT NULL DEFAULT 0, birth_node_id TEXT,
                context_where TEXT NOT NULL DEFAULT '', context_intent TEXT NOT NULL DEFAULT '',
                owner_agent_id TEXT NOT NULL DEFAULT '');
             CREATE TABLE runtime_posts (post_id TEXT PRIMARY KEY, kind TEXT NOT NULL,
                label TEXT NOT NULL, card_id TEXT);
             CREATE UNIQUE INDEX idx_runtime_posts_card ON runtime_posts(card_id)
                WHERE card_id IS NOT NULL;").unwrap();
        crate::runtime_workflows::store::migrate_and_seed(&mut conn, 100, true).unwrap();
        conn
    }
    fn profile(id: &str) -> ProfileDef {
        ProfileDef { profile_id: id.into(), name: "Mio".into(), description: String::new(),
            prompt: "prompt humano".into(), norms: String::new(), skills: vec![],
            role_tier: RoleTier::Reader, guilds_allow: None,
            memory_scope: MemoryScope::Profile, scope_kind: ScopeKind::Libre,
            tool_classes_allow: None, tool_classes_deny: vec![], tools_allow: vec![],
            tools_deny: vec![], effect_ceiling: EffectCeiling::Puerta }
    }

    #[test]
    fn e22_perfil_crud_builtin_readonly_y_versiones() {
        let mut conn = test_conn();
        // De serie: no se edita ni se borra; se clona.
        let builtin = get_profile(&conn, "ejecutor").unwrap().unwrap();
        assert!(builtin.is_builtin && builtin.def.prompt.is_empty());
        assert!(matches!(update_profile(&mut conn, &builtin.def, 1, None, false, "op", 200),
            Err(CrudError::BuiltinReadonly)));
        assert!(matches!(delete_profile(&mut conn, "ejecutor", "op", 200),
            Err(CrudError::BuiltinReadonly)));
        let clon = clone_profile(&mut conn, "ejecutor", "ejecutor-mio", "op", 200).unwrap();
        assert!(!clon.is_builtin && clon.cloned_from.as_deref() == Some("ejecutor"));
        // Crear + duplicado + version optimista + foto de version.
        create_profile(&mut conn, &profile("mio"), false, "op", 200).unwrap();
        assert!(matches!(create_profile(&mut conn, &profile("mio"), false, "op", 200),
            Err(CrudError::AlreadyExists(_))));
        let mut v2 = profile("mio"); v2.prompt = "segundo prompt humano".into();
        assert!(matches!(update_profile(&mut conn, &v2, 99, None, false, "op", 300),
            Err(CrudError::VersionConflict(1))));
        let rec = update_profile(&mut conn, &v2, 1, Some(false), false, "op", 300).unwrap();
        assert_eq!((rec.version, rec.enabled), (2, false));
        let versions = profile_versions(&conn, "mio").unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].snapshot.prompt, "prompt humano");
        assert_eq!(versions[1].snapshot.prompt, "segundo prompt humano");
        // Admin sin confirmacion no entra; con confirmacion si.
        let mut admin = profile("admin-mio"); admin.role_tier = RoleTier::Admin;
        assert!(matches!(create_profile(&mut conn, &admin, false, "op", 200),
            Err(CrudError::Validation(_))));
        create_profile(&mut conn, &admin, true, "op", 200).unwrap();
        delete_profile(&mut conn, "mio", "op", 400).unwrap();
        assert!(get_profile(&conn, "mio").unwrap().is_none());
    }

    #[test]
    fn e22_puesto_crud_y_borrado_en_uso() {
        let mut conn = test_conn();
        let w = PostWrite { post_id: "ejecutor-2".into(), label: "Ejecutor 2".into(),
            description: String::new(), profile_id: Some("ejecutor".into()),
            enabled: true, limit_always: false, sort_order: 99 };
        let rec = create_post(&mut conn, &w, "op", 200).unwrap();
        assert!(rec.connected_agent_id.is_none(), "nace sin asignar: elige el operador");
        assert!(matches!(create_post(&mut conn, &w, "op", 200),
            Err(CrudError::AlreadyExists(_))));
        let mut w2 = w.clone(); w2.label = "Ejecutor dos".into(); w2.limit_always = true;
        assert!(matches!(update_post(&mut conn, &w2, 7, "op", 300),
            Err(CrudError::VersionConflict(1))));
        let rec = update_post(&mut conn, &w2, 1, "op", 300).unwrap();
        assert_eq!((rec.version, rec.limit_always), (2, true));
        // Perfil en uso por este puesto: no se borra (es clon? no: ejecutor
        // es builtin, uso un perfil propio para el in_use de perfil).
        create_profile(&mut conn, &profile("propio"), false, "op", 200).unwrap();
        let w3 = PostWrite { profile_id: Some("propio".into()), ..w.clone() };
        update_post(&mut conn, &w3, 2, "op", 300).unwrap();
        match delete_profile(&mut conn, "propio", "op", 400) {
            Err(CrudError::InUse(list)) => assert_eq!(list, vec!["ejecutor-2"]),
            other => panic!("esperaba in_use, {other:?}"),
        }
        // Puesto usado por workflow activo de serie: 409 con lista.
        match delete_post(&mut conn, "ejecutor", "op", 400) {
            Err(CrudError::InUse(list)) => assert!(list.contains(&"desarrollo".to_string()), "{list:?}"),
            other => panic!("esperaba in_use, {other:?}"),
        }
        delete_post(&mut conn, "ejecutor-2", "op", 400).unwrap();
        delete_profile(&mut conn, "propio", "op", 400).unwrap();
        // Perfil desconocido al crear puesto: invalid, no fila huerfana.
        let bad = PostWrite { post_id: "x1".into(), profile_id: Some("no-existe".into()), ..w };
        assert!(matches!(create_post(&mut conn, &bad, "op", 200), Err(CrudError::Invalid(_))));
    }
}


pub mod workflows;
pub use workflows::*;
