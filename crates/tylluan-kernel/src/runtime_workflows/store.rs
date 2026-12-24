//! E2.1 tablas + migracion idempotente + siembra, en `agent_cards.db`.
//! La copia previa la hace el llamante antes de migrar (cap. D s11.3);
//! aqui todo va en UNA transaccion: o queda todo o nada.

use super::seed::{builtin_profiles, builtin_workflows, POST_PROFILE_ALIASES};
use super::*;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: i64 = 3;
pub const SEED_VERSION: i64 = 1;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    pub profiles_seeded: usize,
    pub posts_seeded: usize,
    pub posts_linked: usize,
    pub workflows_seeded: usize,
    pub workflows_draft: usize,
    pub already_migrated: bool,
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", [name], |_| Ok(())).is_ok())
}
fn column_exists(conn: &Connection, table: &str, col: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for c in cols { if c? == col { return Ok(true); } }
    Ok(false)
}
fn meta_get(conn: &Connection, key: &str) -> Option<String> {
    if !table_exists(conn, "runtime_schema_meta").unwrap_or(false) { return None; }
    conn.query_row("SELECT value FROM runtime_schema_meta WHERE key=?1", [key],
        |r| r.get::<_, String>(0)).ok()
}
/// ¿Hace falta copia previa antes de migrar? E2.1: base vieja con datos
/// y sin esquema. E2.2: esquema v1 con workflows que aun no tienen
/// `cloned_from`. Ronda6-11: esquema v2 sin `archive_mode`. La copia la
/// hace el llamante con Path, nunca cadenas.
pub fn needs_backup(conn: &Connection) -> bool {
    backup_label(conn).is_some()
}
pub fn backup_label(conn: &Connection) -> Option<&'static str> {
    match meta_get(conn, "schema_version").and_then(|v| v.parse::<i64>().ok()) {
        None => {
            let has_data = ["agent_cards", "runtime_posts"].iter().any(|t| {
                table_exists(conn, t).unwrap_or(false)
                    && conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [],
                        |r| r.get::<_, i64>(0)).unwrap_or(0) > 0
            });
            has_data.then_some("pre-e21")
        }
        Some(v) if v < SCHEMA_VERSION => {
            let has_rows = table_exists(conn, "runtime_workflows").unwrap_or(false)
                && conn.query_row("SELECT COUNT(*) FROM runtime_workflows", [],
                    |r| r.get::<_, i64>(0)).unwrap_or(0) > 0;
            if !has_rows { return None; }
            if !column_exists(conn, "runtime_workflows", "cloned_from").unwrap_or(true) {
                return Some("pre-e22");
            }
            if !column_exists(conn, "runtime_workflows", "archive_mode").unwrap_or(true) {
                return Some("pre-ronda6-11");
            }
            None
        }
        _ => None,
    }
}

fn audit(conn: &Connection, now: i64, action: &str, object_type: &str, object_id: &str, detail: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO runtime_audit_events (ts_unix, actor_kind, actor_id, action, object_type, object_id, detail_json)
         VALUES (?1,'system','migration',?2,?3,?4,?5)",
        params![now, action, object_type, object_id, detail])?;
    Ok(())
}

const DDL: &str = "
CREATE TABLE IF NOT EXISTS runtime_profiles (
    profile_id TEXT PRIMARY KEY, name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '', prompt TEXT NOT NULL DEFAULT '',
    norms TEXT NOT NULL DEFAULT '', skills TEXT NOT NULL DEFAULT '[]',
    role_tier TEXT NOT NULL DEFAULT 'reader' CHECK (role_tier IN ('guest','reader','writer','admin')),
    guilds_allow TEXT, memory_scope TEXT NOT NULL DEFAULT 'profile'
        CHECK (memory_scope IN ('profile','none')),
    scope_kind TEXT NOT NULL DEFAULT 'libre', tool_classes_allow TEXT,
    tool_classes_deny TEXT NOT NULL DEFAULT '[]', tools_allow TEXT NOT NULL DEFAULT '[]',
    tools_deny TEXT NOT NULL DEFAULT '[]', effect_ceiling TEXT NOT NULL DEFAULT 'puerta'
        CHECK (effect_ceiling IN ('libre','registro','puerta')),
    is_builtin INTEGER NOT NULL DEFAULT 0 CHECK (is_builtin IN (0,1)),
    cloned_from TEXT, enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
    version INTEGER NOT NULL DEFAULT 1, content_hash TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL DEFAULT 'operator',
    created_at_unix INTEGER NOT NULL DEFAULT 0, updated_at_unix INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS runtime_profile_versions (
    profile_id TEXT NOT NULL, version INTEGER NOT NULL, snapshot_json TEXT NOT NULL,
    content_hash TEXT NOT NULL, created_by TEXT NOT NULL, created_at_unix INTEGER NOT NULL,
    PRIMARY KEY (profile_id, version));
CREATE TABLE IF NOT EXISTS runtime_workflows (
    workflow_id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
    draft_version INTEGER NOT NULL DEFAULT 1, active_version INTEGER,
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
    archive_mode TEXT CHECK (archive_mode IN ('drain','stop_now')),
    is_builtin INTEGER NOT NULL DEFAULT 0 CHECK (is_builtin IN (0,1)),
    limit_to_step INTEGER NOT NULL DEFAULT 0 CHECK (limit_to_step IN (0,1)),
    content_hash TEXT NOT NULL DEFAULT '', created_by TEXT NOT NULL DEFAULT 'operator',
    cloned_from TEXT,
    created_at_unix INTEGER NOT NULL DEFAULT 0, updated_at_unix INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS runtime_workflow_nodes (
    workflow_id TEXT NOT NULL, node_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('post','human_gate','subworkflow')),
    post_id TEXT, gate_kind TEXT CHECK (gate_kind IN ('efecto','entrega')),
    label TEXT NOT NULL DEFAULT '', is_entry INTEGER NOT NULL DEFAULT 0,
    is_terminal INTEGER NOT NULL DEFAULT 0, pos_x REAL, pos_y REAL,
    PRIMARY KEY (workflow_id, node_id));
CREATE TABLE IF NOT EXISTS runtime_workflow_edges (
    workflow_id TEXT NOT NULL, edge_id TEXT NOT NULL,
    from_node TEXT NOT NULL, to_node TEXT NOT NULL, kind TEXT NOT NULL,
    condition TEXT NOT NULL DEFAULT 'always', priority INTEGER NOT NULL DEFAULT 0,
    max_traversals INTEGER, PRIMARY KEY (workflow_id, edge_id));
CREATE INDEX IF NOT EXISTS idx_rt_edges_from ON runtime_workflow_edges(workflow_id, from_node);
CREATE TABLE IF NOT EXISTS runtime_workflow_versions (
    workflow_id TEXT NOT NULL, version INTEGER NOT NULL, definition_json TEXT NOT NULL,
    content_hash TEXT NOT NULL, activated_by TEXT NOT NULL, activated_at_unix INTEGER NOT NULL,
    PRIMARY KEY (workflow_id, version));
CREATE TABLE IF NOT EXISTS runtime_post_assignments (
    id INTEGER PRIMARY KEY AUTOINCREMENT, post_id TEXT NOT NULL, card_id TEXT NOT NULL,
    assigned_by TEXT NOT NULL, assigned_at_unix INTEGER NOT NULL, unassigned_at_unix INTEGER);
CREATE INDEX IF NOT EXISTS idx_rt_assign_post ON runtime_post_assignments(post_id, assigned_at_unix);
CREATE TABLE IF NOT EXISTS runtime_audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts_unix INTEGER NOT NULL,
    actor_kind TEXT NOT NULL, actor_id TEXT NOT NULL, action TEXT NOT NULL,
    object_type TEXT NOT NULL, object_id TEXT NOT NULL,
    before_hash TEXT, after_hash TEXT, detail_json TEXT NOT NULL DEFAULT '{}');
CREATE INDEX IF NOT EXISTS idx_rt_audit_object ON runtime_audit_events(object_type, object_id, ts_unix);
CREATE TABLE IF NOT EXISTS runtime_schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

fn json_list<T: serde::Serialize>(v: &Option<Vec<T>>) -> Option<String> {
    v.as_ref().map(|items| serde_json::to_string(items).unwrap_or_else(|_| "[]".into()))
}

pub fn migrate_and_seed(conn: &mut Connection, now_unix: u64, seed_builtins: bool) -> Result<MigrationReport> {
    let now = now_unix as i64;
    let seed_done = meta_get(conn, "seed_version")
        .and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) >= SEED_VERSION;
    let schema_done = meta_get(conn, "schema_version")
        .and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) >= SCHEMA_VERSION;
    if seed_done && schema_done {
        return Ok(MigrationReport { already_migrated: true, ..Default::default() });
    }
    let tx = conn.transaction()?;
    tx.execute_batch(DDL)?;
    // E2.2 (esquema v2): procedencia de clon de workflow, idempotente.
    if !column_exists(&tx, "runtime_workflows", "cloned_from")? {
        tx.execute_batch("ALTER TABLE runtime_workflows ADD COLUMN cloned_from TEXT")?;
    }
    // Ronda6-11 (esquema v3): modo de archivado. Lo archivado antes de
    // este contrato queda en `drain`, el defecto de Jose: deja terminar
    // lo que corre, nunca para nada por sorpresa al migrar.
    if !column_exists(&tx, "runtime_workflows", "archive_mode")? {
        tx.execute_batch(
            "ALTER TABLE runtime_workflows ADD COLUMN archive_mode TEXT
                 CHECK (archive_mode IN ('drain','stop_now'))")?;
    }
    tx.execute_batch(
        "UPDATE runtime_workflows SET archive_mode='drain'
         WHERE archived=1 AND archive_mode IS NULL")?;
    // Generalizar runtime_posts (comprobando columna a columna, sin .ok ciego).
    for (col, ddl) in [
        ("profile_id", "ALTER TABLE runtime_posts ADD COLUMN profile_id TEXT"),
        ("description", "ALTER TABLE runtime_posts ADD COLUMN description TEXT NOT NULL DEFAULT ''"),
        ("enabled", "ALTER TABLE runtime_posts ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1"),
        ("limit_always", "ALTER TABLE runtime_posts ADD COLUMN limit_always INTEGER NOT NULL DEFAULT 0"),
        ("sort_order", "ALTER TABLE runtime_posts ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0"),
        ("version", "ALTER TABLE runtime_posts ADD COLUMN version INTEGER NOT NULL DEFAULT 1"),
        ("created_at_unix", "ALTER TABLE runtime_posts ADD COLUMN created_at_unix INTEGER NOT NULL DEFAULT 0"),
        ("updated_at_unix", "ALTER TABLE runtime_posts ADD COLUMN updated_at_unix INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !column_exists(&tx, "runtime_posts", col)? { tx.execute_batch(ddl)?; }
    }
    // Un agente puede ocupar varios puestos: fuera el UNIQUE, indice normal.
    tx.execute_batch(
        "DROP INDEX IF EXISTS idx_runtime_posts_card;
         CREATE INDEX IF NOT EXISTS idx_runtime_posts_card ON runtime_posts(card_id);
         CREATE INDEX IF NOT EXISTS idx_runtime_posts_profile ON runtime_posts(profile_id);")?;
    let mut report = MigrationReport::default();
    if seed_builtins && !seed_done {
        for p in builtin_profiles() {
            let hash = content_hash(&p);
            let inserted = tx.execute(
                "INSERT INTO runtime_profiles (profile_id,name,description,prompt,norms,skills,role_tier,
                    guilds_allow,memory_scope,scope_kind,tool_classes_allow,tool_classes_deny,tools_allow,
                    tools_deny,effect_ceiling,is_builtin,content_hash,created_by,created_at_unix,updated_at_unix)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,1,?16,'seed',?17,?17)
                 ON CONFLICT(profile_id) DO NOTHING",
                params![p.profile_id, p.name, p.description, p.prompt, p.norms,
                    serde_json::to_string(&p.skills)?, p.role_tier.as_str(), json_list(&p.guilds_allow),
                    p.memory_scope.as_str(), p.scope_kind.as_str(), json_list(&p.tool_classes_allow),
                    serde_json::to_string(&p.tool_classes_deny)?, serde_json::to_string(&p.tools_allow)?,
                    serde_json::to_string(&p.tools_deny)?, p.effect_ceiling.as_str(), hash, now])?;
            if inserted == 1 {
                report.profiles_seeded += 1;
                tx.execute(
                    "INSERT INTO runtime_profile_versions (profile_id,version,snapshot_json,content_hash,created_by,created_at_unix)
                     VALUES (?1,1,?2,?3,'seed',?4)",
                    params![p.profile_id, serde_json::to_string(&p)?, hash, now])?;
            } else {
                audit(&tx, now, "seed.skipped", "profile", &p.profile_id, "{}")?;
            }
        }
        // Enlazar las 5 filas historicas por alias, sin pisar ediciones.
        for (post_id, profile_id) in POST_PROFILE_ALIASES {
            report.posts_linked += tx.execute(
                "UPDATE runtime_posts SET profile_id=?2 WHERE post_id=?1 AND profile_id IS NULL",
                params![post_id, profile_id])?;
        }
        for (i, (post_id, _)) in POST_PROFILE_ALIASES.iter().enumerate() {
            tx.execute("UPDATE runtime_posts SET sort_order=?2 WHERE post_id=?1 AND sort_order=0",
                params![post_id, (i as i64 + 1) * 10])?;
        }
        // Puesto para cada perfil de serie que aun no tenga ninguno.
        for (i, p) in builtin_profiles().iter().enumerate() {
            let has: i64 = tx.query_row(
                "SELECT COUNT(*) FROM runtime_posts WHERE profile_id=?1", [&p.profile_id], |r| r.get(0))?;
            if has == 0 {
                report.posts_seeded += tx.execute(
                    "INSERT INTO runtime_posts (post_id,kind,label,card_id,profile_id,sort_order,created_at_unix,updated_at_unix)
                     VALUES (?1,?1,?2,NULL,?1,?3,?4,?4) ON CONFLICT(post_id) DO NOTHING",
                    params![p.profile_id, format!("Puesto de {}", p.name), (i as i64 + 1) * 10, now])?;
            }
        }
        // Foto de puestos para validar la siembra con las reglas reales.
        let posts = post_infos(&tx)?;
        let post_for = |profile: &str| -> String {
            tx.query_row(
                "SELECT post_id FROM runtime_posts WHERE profile_id=?1 AND enabled=1
                 ORDER BY sort_order, post_id LIMIT 1", [profile], |r| r.get::<_, String>(0))
                .unwrap_or_else(|_| profile.to_string())
        };
        for def in builtin_workflows(&post_for) {
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM runtime_workflows WHERE workflow_id=?1", [&def.workflow_id], |r| r.get(0))?;
            if exists > 0 {
                audit(&tx, now, "seed.skipped", "workflow", &def.workflow_id, "{}")?;
                continue;
            }
            let report_v = validate_workflow(&def, &posts, ValidationOptions::default());
            let hash = content_hash(&def);
            let active = if report_v.valid { Some(1) } else { None };
            tx.execute(
                "INSERT INTO runtime_workflows (workflow_id,name,description,draft_version,active_version,
                    is_builtin,limit_to_step,content_hash,created_by,created_at_unix,updated_at_unix)
                 VALUES (?1,?2,?3,1,?4,1,?5,?6,'seed',?7,?7)",
                params![def.workflow_id, def.name, def.description, active,
                    def.limit_to_step as i64, hash, now])?;
            for node in &def.nodes {
                tx.execute(
                    "INSERT INTO runtime_workflow_nodes (workflow_id,node_id,kind,post_id,gate_kind,label,is_entry,is_terminal,pos_x,pos_y)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![def.workflow_id, node.node_id,
                        match node.kind { NodeKind::Post => "post", NodeKind::HumanGate => "human_gate", NodeKind::Subworkflow => "subworkflow" },
                        node.post_id, node.gate_kind.map(|g| match g { GateKind::Efecto => "efecto", GateKind::Entrega => "entrega" }),
                        node.label, node.is_entry as i64, node.is_terminal as i64, node.pos_x, node.pos_y])?;
            }
            for edge in &def.edges {
                tx.execute(
                    "INSERT INTO runtime_workflow_edges (workflow_id,edge_id,from_node,to_node,kind,condition,priority,max_traversals)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![def.workflow_id, edge.edge_id, edge.from_node, edge.to_node, edge.kind,
                        serde_json::to_string(&edge.condition)?.trim_matches('"'), edge.priority, edge.max_traversals])?;
            }
            if report_v.valid {
                tx.execute(
                    "INSERT INTO runtime_workflow_versions (workflow_id,version,definition_json,content_hash,activated_by,activated_at_unix)
                     VALUES (?1,1,?2,?3,'seed',?4)",
                    params![def.workflow_id, serde_json::to_string(&def)?, hash, now])?;
                report.workflows_seeded += 1;
            } else {
                report.workflows_draft += 1;
                audit(&tx, now, "seed.draft_invalid", "workflow", &def.workflow_id,
                    &serde_json::to_string(&report_v.errors)?)?;
            }
        }
    }
    // Historial de asignaciones vigentes que aun no lo tengan.
    tx.execute(
        "INSERT INTO runtime_post_assignments (post_id,card_id,assigned_by,assigned_at_unix)
         SELECT post_id,card_id,'migration',?1 FROM runtime_posts
         WHERE card_id IS NOT NULL AND post_id NOT IN
           (SELECT post_id FROM runtime_post_assignments WHERE unassigned_at_unix IS NULL)",
        params![now])?;
    tx.execute("INSERT INTO runtime_schema_meta (key,value) VALUES ('schema_version',?1)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![SCHEMA_VERSION.to_string()])?;
    tx.execute("INSERT INTO runtime_schema_meta (key,value) VALUES ('seed_version',?1)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![SEED_VERSION.to_string()])?;
    audit(&tx, now, "migration.applied", "runtime", "e2-1",
        &serde_json::json!({"profiles":report.profiles_seeded,"posts":report.posts_seeded,
            "linked":report.posts_linked,"workflows":report.workflows_seeded,
            "draft":report.workflows_draft,"seed_builtins":seed_builtins}).to_string())?;
    tx.commit()?;
    Ok(report)
}

pub fn post_infos(conn: &Connection) -> Result<BTreeMap<String, PostInfo>> {
    let mut stmt = conn.prepare(
        "SELECT p.post_id, p.profile_id, p.enabled, p.card_id,
                COALESCE(pr.enabled, 1) FROM runtime_posts p
         LEFT JOIN runtime_profiles pr ON pr.profile_id = p.profile_id")?;
    let rows = stmt.query_map([], |r| Ok((
        r.get::<_, String>(0)?,
        PostInfo { profile_id: r.get(1)?, enabled: r.get::<_, i64>(2)? != 0,
                   connected_agent_id: r.get(3)?, profile_enabled: r.get::<_, i64>(4)? != 0 },
    )))?;
    Ok(rows.collect::<std::result::Result<BTreeMap<_, _>, _>>()?)
}
