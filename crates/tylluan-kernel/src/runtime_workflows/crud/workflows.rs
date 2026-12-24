//! E2.2 workflows: borrador/publicado/archivado, validate en seco,
//! export/import sin asignaciones ni prompts (cap. D s11/s14).

use super::super::store::post_infos;
use super::super::*;
use super::{audit, CrudError, CrudResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

// ── Workflows ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct WorkflowRecord {
    #[serde(flatten)] pub def: WorkflowDef,
    pub draft_version: i64,
    pub active_version: Option<i64>,
    pub archived: bool,
    /// Modo de archivado (ronda6-11): `drain` defecto / `stop_now`
    /// explicito; `None` si no esta archivado.
    pub archive_mode: Option<ArchiveMode>,
    /// Guarda de aceptacion para E4, derivada y visible en pantalla.
    pub accepts_new_tasks: bool,
    pub running_tasks_may_finish: bool,
    pub is_builtin: bool,
    pub cloned_from: Option<String>,
    pub content_hash: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowSummary {
    pub workflow_id: String, pub name: String, pub description: String,
    pub draft_version: i64, pub active_version: Option<i64>,
    pub archived: bool, pub archive_mode: Option<ArchiveMode>,
    pub accepts_new_tasks: bool, pub running_tasks_may_finish: bool,
    pub is_builtin: bool, pub cloned_from: Option<String>,
    pub node_count: i64, pub edge_count: i64,
}

fn workflow_def(conn: &Connection, id: &str) -> CrudResult<Option<WorkflowDef>> {
    let head: Option<(String, String, i64)> = conn.query_row(
        "SELECT name,description,limit_to_step FROM runtime_workflows WHERE workflow_id=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((name, description, limit_to_step)) = head else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT node_id,kind,post_id,gate_kind,label,is_entry,is_terminal,pos_x,pos_y
         FROM runtime_workflow_nodes WHERE workflow_id=?1 ORDER BY node_id")?;
    let nodes = stmt.query_map([id], |r| {
        let kind: String = r.get(1)?;
        let gate: Option<String> = r.get(3)?;
        Ok(WorkflowNode {
            node_id: r.get(0)?,
            kind: match kind.as_str() {
                "human_gate" => NodeKind::HumanGate,
                "subworkflow" => NodeKind::Subworkflow,
                _ => NodeKind::Post,
            },
            post_id: r.get(2)?,
            gate_kind: gate.map(|g| if g == "entrega" { GateKind::Entrega } else { GateKind::Efecto }),
            label: r.get(4)?, is_entry: r.get::<_, i64>(5)? != 0,
            is_terminal: r.get::<_, i64>(6)? != 0, pos_x: r.get(7)?, pos_y: r.get(8)?,
        })
    })?.collect::<Result<Vec<_>, _>>()?;
    let mut stmt = conn.prepare(
        "SELECT edge_id,from_node,to_node,kind,condition,priority,max_traversals
         FROM runtime_workflow_edges WHERE workflow_id=?1 ORDER BY edge_id")?;
    let edges = stmt.query_map([id], |r| {
        let cond: String = r.get(4)?;
        Ok(WorkflowEdge {
            edge_id: r.get(0)?, from_node: r.get(1)?, to_node: r.get(2)?,
            kind: r.get(3)?,
            condition: serde_json::from_value(serde_json::Value::String(cond))
                .unwrap_or(EdgeCondition::Always),
            priority: r.get(5)?, max_traversals: r.get(6)?,
        })
    })?.collect::<Result<Vec<_>, _>>()?;
    Ok(Some(WorkflowDef { workflow_id: id.to_string(), name, description,
        limit_to_step: limit_to_step != 0, nodes, edges }))
}

pub fn get_workflow(conn: &Connection, id: &str) -> CrudResult<Option<WorkflowRecord>> {
    type Meta = (i64, Option<i64>, i64, i64, Option<String>, String, Option<String>);
    let meta: Option<Meta> = conn.query_row(
        "SELECT draft_version,active_version,archived,is_builtin,cloned_from,content_hash,archive_mode
         FROM runtime_workflows WHERE workflow_id=?1", [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))).optional()?;
    let Some((draft_version, active_version, archived, is_builtin, cloned_from, hash, mode)) = meta
        else { return Ok(None) };
    let def = workflow_def(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    let archived = archived != 0;
    // Invariante: archivado => modo presente (migracion v3 rellena
    // `drain`); si una fila vieja lo rompe, se lee como `drain`, el
    // defecto que no para nada por sorpresa.
    let archive_mode = if archived {
        Some(ArchiveMode::from_db(mode.as_deref()).unwrap_or_default())
    } else { None };
    Ok(Some(WorkflowRecord { def, draft_version, active_version, archived, archive_mode,
        accepts_new_tasks: accepts_new_tasks(archived, active_version),
        running_tasks_may_finish: running_tasks_may_finish(archive_mode),
        is_builtin: is_builtin != 0, cloned_from, content_hash: hash }))
}

pub fn list_workflows(conn: &Connection) -> CrudResult<Vec<WorkflowSummary>> {
    let mut stmt = conn.prepare(
        "SELECT w.workflow_id,w.name,w.description,w.draft_version,w.active_version,w.archived,
                w.is_builtin,w.cloned_from,w.archive_mode,
                (SELECT COUNT(*) FROM runtime_workflow_nodes n WHERE n.workflow_id=w.workflow_id),
                (SELECT COUNT(*) FROM runtime_workflow_edges e WHERE e.workflow_id=w.workflow_id)
         FROM runtime_workflows w ORDER BY w.workflow_id")?;
    let rows = stmt.query_map([], |r| {
        let archived = r.get::<_, i64>(5)? != 0;
        let active_version: Option<i64> = r.get(4)?;
        let archive_mode = if archived {
            Some(ArchiveMode::from_db(r.get::<_, Option<String>>(8)?.as_deref())
                .unwrap_or_default())
        } else { None };
        Ok(WorkflowSummary {
            workflow_id: r.get(0)?, name: r.get(1)?, description: r.get(2)?,
            draft_version: r.get(3)?, active_version, archived, archive_mode,
            accepts_new_tasks: accepts_new_tasks(archived, active_version),
            running_tasks_may_finish: running_tasks_may_finish(archive_mode),
            is_builtin: r.get::<_, i64>(6)? != 0,
            cloned_from: r.get(7)?, node_count: r.get(9)?, edge_count: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Validar sin guardar (dry-run): puestos reales de la base, opciones del
/// operador. No escribe nada.
pub fn validate_dry_run(conn: &Connection, def: &WorkflowDef, opts: ValidationOptions)
    -> CrudResult<ValidationReport> {
    Ok(validate_workflow(def, &post_infos(conn)?, opts))
}

fn write_graph(conn: &Connection, def: &WorkflowDef) -> CrudResult<()> {
    conn.execute("DELETE FROM runtime_workflow_nodes WHERE workflow_id=?1", [&def.workflow_id])?;
    conn.execute("DELETE FROM runtime_workflow_edges WHERE workflow_id=?1", [&def.workflow_id])?;
    for node in &def.nodes {
        conn.execute(
            "INSERT INTO runtime_workflow_nodes (workflow_id,node_id,kind,post_id,gate_kind,label,is_entry,is_terminal,pos_x,pos_y)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![def.workflow_id, node.node_id,
                match node.kind { NodeKind::Post => "post", NodeKind::HumanGate => "human_gate", NodeKind::Subworkflow => "subworkflow" },
                node.post_id, node.gate_kind.map(|g| match g { GateKind::Efecto => "efecto", GateKind::Entrega => "entrega" }),
                node.label, node.is_entry as i64, node.is_terminal as i64, node.pos_x, node.pos_y])?;
    }
    for edge in &def.edges {
        conn.execute(
            "INSERT INTO runtime_workflow_edges (workflow_id,edge_id,from_node,to_node,kind,condition,priority,max_traversals)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![def.workflow_id, edge.edge_id, edge.from_node, edge.to_node, edge.kind,
                serde_json::to_string(&edge.condition)?.trim_matches('"'),
                edge.priority, edge.max_traversals])?;
    }
    Ok(())
}

fn check_def_shape(def: &WorkflowDef, opts: ValidationOptions) -> CrudResult<()> {
    if !is_slug(&def.workflow_id) {
        return Err(CrudError::Invalid("workflow_id no es slug".into()));
    }
    if def.name.is_empty() || def.name.chars().count() > 80 {
        return Err(CrudError::Invalid("name obligatorio y corto".into()));
    }
    if def.nodes.len() > opts.max_nodes || def.edges.len() > opts.max_edges {
        return Err(CrudError::Invalid("workflow demasiado grande".into()));
    }
    // Nodos/aristas duplicados romperian la PK: invalid claro, no 500.
    let mut seen = std::collections::BTreeSet::new();
    if def.nodes.iter().any(|n| !seen.insert(&n.node_id)) {
        return Err(CrudError::Invalid("node_id repetido".into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    if def.edges.iter().any(|e| !seen.insert(&e.edge_id)) {
        return Err(CrudError::Invalid("edge_id repetido".into()));
    }
    Ok(())
}

/// Crear borrador: puede ser invalido mientras el operador edita (D
/// s11.1); la respuesta lleva la validacion recalculada. Nunca activa.
pub fn create_workflow(conn: &mut Connection, def: &WorkflowDef, cloned_from: Option<&str>,
                       opts: ValidationOptions, actor: &str, now: i64)
    -> CrudResult<(WorkflowRecord, ValidationReport)> {
    check_def_shape(def, opts)?;
    if get_workflow(conn, &def.workflow_id)?.is_some() {
        return Err(CrudError::AlreadyExists(def.workflow_id.clone()));
    }
    let report = validate_dry_run(conn, def, opts)?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO runtime_workflows (workflow_id,name,description,draft_version,active_version,
            archived,is_builtin,limit_to_step,content_hash,created_by,cloned_from,created_at_unix,updated_at_unix)
         VALUES (?1,?2,?3,1,NULL,0,0,?4,?5,?6,?7,?8,?8)",
        params![def.workflow_id, def.name, def.description, def.limit_to_step as i64,
            content_hash(def), actor, cloned_from, now])?;
    write_graph(&tx, def)?;
    audit(&tx, now, actor, "workflow.create", "workflow", &def.workflow_id,
          &serde_json::json!({"valid": report.valid, "cloned_from": cloned_from}).to_string())?;
    let rec = get_workflow(&tx, &def.workflow_id)?.ok_or(CrudError::NotFound("workflow"))?;
    tx.commit()?;
    Ok((rec, report))
}

/// Guardar borrador con version optimista; no desactiva lo publicado.
pub fn update_workflow(conn: &mut Connection, def: &WorkflowDef, expected_draft_version: i64,
                       opts: ValidationOptions, actor: &str, now: i64)
    -> CrudResult<(WorkflowRecord, ValidationReport)> {
    check_def_shape(def, opts)?;
    let cur = get_workflow(conn, &def.workflow_id)?.ok_or(CrudError::NotFound("workflow"))?;
    if cur.draft_version != expected_draft_version {
        return Err(CrudError::VersionConflict(cur.draft_version));
    }
    let report = validate_dry_run(conn, def, opts)?;
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE runtime_workflows SET name=?2,description=?3,limit_to_step=?4,
            draft_version=draft_version+1,content_hash=?5,updated_at_unix=?6
         WHERE workflow_id=?1 AND draft_version=?7",
        params![def.workflow_id, def.name, def.description, def.limit_to_step as i64,
            content_hash(def), now, expected_draft_version])?;
    if changed == 0 { return Err(CrudError::VersionConflict(cur.draft_version)); }
    write_graph(&tx, def)?;
    audit(&tx, now, actor, "workflow.update", "workflow", &def.workflow_id,
          &serde_json::json!({"draft_version": cur.draft_version + 1, "valid": report.valid}).to_string())?;
    let rec = get_workflow(&tx, &def.workflow_id)?.ok_or(CrudError::NotFound("workflow"))?;
    tx.commit()?;
    Ok((rec, report))
}

/// Publicar el borrador: valida con las reglas vigentes (J1 incluido,
/// bloqueo por defecto). Sobre archivado: desarchiva y publica (D s14).
pub fn activate_workflow(conn: &mut Connection, id: &str, opts: ValidationOptions,
                         actor: &str, now: i64) -> CrudResult<WorkflowRecord> {
    let cur = get_workflow(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    let report = validate_dry_run(conn, &cur.def, opts)?;
    if !report.valid { return Err(CrudError::Validation(report)); }
    let next: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version),0)+1 FROM runtime_workflow_versions WHERE workflow_id=?1",
        [id], |r| r.get(0))?;
    let hash = content_hash(&cur.def);
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO runtime_workflow_versions (workflow_id,version,definition_json,content_hash,activated_by,activated_at_unix)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![id, next, serde_json::to_string(&cur.def)?, hash, actor, now])?;
    tx.execute(
        "UPDATE runtime_workflows SET active_version=?2,archived=0,archive_mode=NULL,content_hash=?3,updated_at_unix=?4
         WHERE workflow_id=?1", params![id, next, hash, now])?;
    audit(&tx, now, actor, "workflow.activate", "workflow", id,
          &serde_json::json!({"active_version": next}).to_string())?;
    let rec = get_workflow(&tx, id)?.ok_or(CrudError::NotFound("workflow"))?;
    tx.commit()?;
    Ok(rec)
}

pub fn deactivate_workflow(conn: &mut Connection, id: &str, actor: &str, now: i64)
    -> CrudResult<WorkflowRecord> {
    if get_workflow(conn, id)?.is_none() { return Err(CrudError::NotFound("workflow")); }
    let tx = conn.transaction()?;
    tx.execute("UPDATE runtime_workflows SET active_version=NULL,updated_at_unix=?2 WHERE workflow_id=?1",
        params![id, now])?;
    audit(&tx, now, actor, "workflow.deactivate", "workflow", id, "{}")?;
    let rec = get_workflow(&tx, id)?.ok_or(CrudError::NotFound("workflow"))?;
    tx.commit()?;
    Ok(rec)
}

/// Archivar en el modo elegido por el operador humano (ronda6-11).
/// `drain` es el defecto del handler sin modo: no acepta tareas nuevas
/// y deja terminar las vivas. `stop_now` solo llega explicito: no
/// acepta nuevas y las vivas no deben avanzar (E4 las cierra; hoy no
/// hay tareas que parar y no se finge). Re-archivar cambia el modo
/// (p. ej. escalar de `drain` a `stop_now`) y queda auditado.
pub fn archive_workflow(conn: &mut Connection, id: &str, mode: ArchiveMode,
                        actor: &str, now: i64) -> CrudResult<WorkflowRecord> {
    if get_workflow(conn, id)?.is_none() { return Err(CrudError::NotFound("workflow")); }
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE runtime_workflows SET archived=1,archive_mode=?2,updated_at_unix=?3
         WHERE workflow_id=?1",
        params![id, mode.as_str(), now])?;
    audit(&tx, now, actor, "workflow.archive", "workflow", id,
          &serde_json::json!({"mode": mode.as_str()}).to_string())?;
    let rec = get_workflow(&tx, id)?.ok_or(CrudError::NotFound("workflow"))?;
    tx.commit()?;
    Ok(rec)
}

/// Guarda de aceptacion para E4 (crear tarea): falso si archivado en
/// cualquier modo o sin version publicada. Error si no existe: E4 no
/// debe crear tareas de un workflow fantasma por un `false` ambiguo.
pub fn workflow_accepts_new_tasks(conn: &Connection, id: &str) -> CrudResult<bool> {
    let rec = get_workflow(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    Ok(rec.accepts_new_tasks)
}
/// Guarda para tareas vivas (E4): falso solo en `stop_now` explicito.
pub fn workflow_running_tasks_may_finish(conn: &Connection, id: &str) -> CrudResult<bool> {
    let rec = get_workflow(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    Ok(rec.running_tasks_may_finish)
}

pub fn clone_workflow(conn: &mut Connection, src: &str, new_id: &str,
                      opts: ValidationOptions, actor: &str, now: i64)
    -> CrudResult<(WorkflowRecord, ValidationReport)> {
    let cur = get_workflow(conn, src)?.ok_or(CrudError::NotFound("workflow"))?;
    let mut def = cur.def.clone();
    def.workflow_id = new_id.to_string();
    create_workflow(conn, &def, Some(src), opts, actor, now)
}

/// Borrar solo sin version activa (las tareas vivas llegan en E4: aun no
/// hay tabla de tareas, declarado). Archivar es la via reversible.
pub fn delete_workflow(conn: &mut Connection, id: &str, actor: &str, now: i64) -> CrudResult<()> {
    let cur = get_workflow(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    if let Some(active) = cur.active_version {
        return Err(CrudError::InUse(vec![format!("{id} activo v{active}")]));
    }
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM runtime_workflow_nodes WHERE workflow_id=?1", [id])?;
    tx.execute("DELETE FROM runtime_workflow_edges WHERE workflow_id=?1", [id])?;
    tx.execute("DELETE FROM runtime_workflow_versions WHERE workflow_id=?1", [id])?;
    tx.execute("DELETE FROM runtime_workflows WHERE workflow_id=?1", [id])?;
    audit(&tx, now, actor, "workflow.delete", "workflow", id, "{}")?;
    tx.commit()?;
    Ok(())
}

/// Export portable: definicion sin asignaciones ni prompts (los nodos
/// referencian puestos por id; ningun prompt viaja, D s5.3/s14).
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExport {
    pub format: String,
    pub definition: WorkflowDef,
    pub content_hash: String,
}
pub fn export_workflow(conn: &Connection, id: &str) -> CrudResult<WorkflowExport> {
    let rec = get_workflow(conn, id)?.ok_or(CrudError::NotFound("workflow"))?;
    Ok(WorkflowExport { format: "tylluan-workflow-v1".into(),
        content_hash: content_hash(&rec.def), definition: rec.def })
}

/// Importar como borrador validado: conflicto de id 409 con lista, nunca
/// sobrescribe ni activa solo. Invalido: 422 con detalles, no se guarda.
pub fn import_workflow(conn: &mut Connection, export: &WorkflowExport,
                       opts: ValidationOptions, actor: &str, now: i64)
    -> CrudResult<(WorkflowRecord, ValidationReport)> {
    if export.format != "tylluan-workflow-v1" {
        return Err(CrudError::Invalid(format!("format desconocido: {}", export.format)));
    }
    if content_hash(&export.definition) != export.content_hash {
        return Err(CrudError::Invalid("content_hash no casa con la definicion".into()));
    }
    check_def_shape(&export.definition, opts)?;
    if get_workflow(conn, &export.definition.workflow_id)?.is_some() {
        return Err(CrudError::InUse(vec![export.definition.workflow_id.clone()]));
    }
    let report = validate_dry_run(conn, &export.definition, opts)?;
    if !report.valid { return Err(CrudError::Validation(report)); }
    create_workflow(conn, &export.definition, None, opts, actor, now)
}

#[cfg(test)]
mod workflow_tests {
    use super::super::tests::test_conn;
    use super::*;

    fn opts() -> ValidationOptions { ValidationOptions::default() }

    #[test]
    fn e22_workflow_ciclo_borrador_publicar_archivar_borrar() {
        let mut conn = test_conn();
        let (clon, report) = clone_workflow(&mut conn, "desarrollo", "mi-flujo", opts(), "op", 200).unwrap();
        assert!(report.valid, "{:?}", report.errors);
        assert_eq!(clon.active_version, None, "clonar no activa");
        assert_eq!(clon.cloned_from.as_deref(), Some("desarrollo"));
        // Editar borrador invalido se guarda y se dice; activar no.
        let mut def = clon.def.clone();
        def.nodes.iter_mut().for_each(|n| n.is_terminal = false);
        let (rec, report) = update_workflow(&mut conn, &def, 1, opts(), "op", 300).unwrap();
        assert_eq!(rec.draft_version, 2);
        assert!(!report.valid);
        assert!(matches!(activate_workflow(&mut conn, "mi-flujo", opts(), "op", 300),
            Err(CrudError::Validation(_))));
        // Restaurar y publicar: v1, editar no desactiva, publicar v2.
        let (_rec, _) = update_workflow(&mut conn, &clon.def, 2, opts(), "op", 400).unwrap();
        let rec = activate_workflow(&mut conn, "mi-flujo", opts(), "op", 400).unwrap();
        assert_eq!(rec.active_version, Some(1));
        let mut def2 = rec.def.clone(); def2.description = "v2".into();
        let (rec, _) = update_workflow(&mut conn, &def2, rec.draft_version, opts(), "op", 500).unwrap();
        assert_eq!(rec.active_version, Some(1), "editar borrador no desactiva lo publicado");
        assert!(matches!(delete_workflow(&mut conn, "mi-flujo", "op", 500),
            Err(CrudError::InUse(_))), "activo no se borra");
        let rec = activate_workflow(&mut conn, "mi-flujo", opts(), "op", 600).unwrap();
        assert_eq!(rec.active_version, Some(2));
        let rec = archive_workflow(&mut conn, "mi-flujo", ArchiveMode::default(), "op", 700).unwrap();
        assert!(rec.archived && rec.archive_mode == Some(ArchiveMode::Drain),
            "archivar sin modo es drain, el defecto de Jose");
        let rec = activate_workflow(&mut conn, "mi-flujo", opts(), "op", 800).unwrap();
        assert!(!rec.archived && rec.archive_mode.is_none() && rec.active_version == Some(3),
            "activate desarchiva, limpia el modo y publica");
        deactivate_workflow(&mut conn, "mi-flujo", "op", 900).unwrap();
        delete_workflow(&mut conn, "mi-flujo", "op", 900).unwrap();
        assert!(get_workflow(&conn, "mi-flujo").unwrap().is_none());
    }

    #[test]
    fn e22_j1_activar_bloquea_mismo_agente_y_relajado_avisa() {
        let mut conn = test_conn();
        conn.execute("INSERT INTO agent_cards (card_id) VALUES ('card-1')", []).unwrap();
        conn.execute("UPDATE runtime_posts SET card_id='card-1' WHERE post_id IN ('ejecutor','revisor')",
            []).unwrap();
        clone_workflow(&mut conn, "desarrollo", "flujo-j1", opts(), "op", 200).unwrap();
        // J1 defecto: activar bloquea (nadie firma su propio trabajo).
        match activate_workflow(&mut conn, "flujo-j1", opts(), "op", 300) {
            Err(CrudError::Validation(r)) => assert!(r.errors.iter()
                .any(|e| e.code == "same_agent_executor_reviewer"), "{:?}", r.errors),
            other => panic!("esperaba bloqueo J1, {other:?}"),
        }
        assert_eq!(get_workflow(&conn, "flujo-j1").unwrap().unwrap().active_version, None);
        // Interruptor del operador relajado: activa con aviso visible.
        let relaxed = ValidationOptions { strict_separation_same_agent: false, ..opts() };
        let def = get_workflow(&conn, "flujo-j1").unwrap().unwrap().def;
        let report = validate_dry_run(&conn, &def, relaxed).unwrap();
        assert!(report.valid && report.warnings.iter()
            .any(|w| w.code == "same_agent_executor_reviewer"));
        activate_workflow(&mut conn, "flujo-j1", relaxed, "op", 400).unwrap();
    }

    #[test]
    fn e22_export_import_sin_prompts_ni_asignaciones() {
        let mut conn = test_conn();
        conn.execute("INSERT INTO agent_cards (card_id) VALUES ('card-9')", []).unwrap();
        conn.execute("UPDATE runtime_posts SET card_id='card-9' WHERE post_id='ejecutor'", []).unwrap();
        let export = export_workflow(&conn, "desarrollo").unwrap();
        let json = serde_json::to_string(&export).unwrap();
        assert!(!json.contains("card-9"), "export no lleva asignaciones");
        assert!(!json.contains("prompt"), "export no lleva prompts");
        // Importar con id en conflicto: 409 in_use, no sobrescribe.
        assert!(matches!(import_workflow(&mut conn, &export, opts(), "op", 200),
            Err(CrudError::InUse(_))));
        // Hash manipulado: invalid.
        let mut tampered = export.clone();
        tampered.definition.name = "Otro".into();
        tampered.definition.workflow_id = "importado".into();
        assert!(matches!(import_workflow(&mut conn, &tampered, opts(), "op", 200),
            Err(CrudError::Invalid(_))));
        // Import valido: borrador, nunca activo solo.
        let mut ok = export.clone();
        ok.definition.workflow_id = "importado".into();
        ok.content_hash = content_hash(&ok.definition);
        let (rec, report) = import_workflow(&mut conn, &ok, opts(), "op", 200).unwrap();
        assert!(report.valid && rec.active_version.is_none());
        // Import invalido (sin terminal): 422 y no se guarda.
        let mut bad = ok.clone();
        bad.definition.workflow_id = "importado-mal".into();
        bad.definition.nodes.iter_mut().for_each(|n| n.is_terminal = false);
        bad.content_hash = content_hash(&bad.definition);
        assert!(matches!(import_workflow(&mut conn, &bad, opts(), "op", 200),
            Err(CrudError::Validation(_))));
        assert!(get_workflow(&conn, "importado-mal").unwrap().is_none());
    }

    // Ronda6-11: dos modos de archivar (Jose via TL). MUTACION: si
    // `accepts_new_tasks` ignora `archived`, si el defecto deja de ser
    // `drain`, o si `stop_now` deja terminar lo vivo, esto se pone rojo.
    #[test]
    fn r611_archivar_drain_defecto_y_stop_now_explicito() {
        assert_eq!(ArchiveMode::default(), ArchiveMode::Drain);
        let mut conn = test_conn();
        clone_workflow(&mut conn, "desarrollo", "flujo-arch", opts(), "op", 200).unwrap();
        // Borrador sin publicar: no acepta tareas nuevas.
        assert!(!workflow_accepts_new_tasks(&conn, "flujo-arch").unwrap());
        assert!(workflow_running_tasks_may_finish(&conn, "flujo-arch").unwrap());
        activate_workflow(&mut conn, "flujo-arch", opts(), "op", 300).unwrap();
        assert!(workflow_accepts_new_tasks(&conn, "flujo-arch").unwrap());
        // Archivar por defecto (drain): no acepta nuevas, lo vivo termina.
        let rec = archive_workflow(&mut conn, "flujo-arch", ArchiveMode::default(), "op", 400).unwrap();
        assert!(rec.archived && rec.archive_mode == Some(ArchiveMode::Drain));
        assert!(!rec.accepts_new_tasks && rec.running_tasks_may_finish);
        assert!(!workflow_accepts_new_tasks(&conn, "flujo-arch").unwrap());
        assert!(workflow_running_tasks_may_finish(&conn, "flujo-arch").unwrap());
        let sum = list_workflows(&conn).unwrap().into_iter()
            .find(|w| w.workflow_id == "flujo-arch").unwrap();
        assert_eq!(sum.archive_mode, Some(ArchiveMode::Drain));
        assert!(!sum.accepts_new_tasks && sum.running_tasks_may_finish);
        // Escalar a stop_now explicito: lo vivo ya no debe avanzar.
        let rec = archive_workflow(&mut conn, "flujo-arch", ArchiveMode::StopNow, "op", 500).unwrap();
        assert_eq!(rec.archive_mode, Some(ArchiveMode::StopNow));
        assert!(!rec.accepts_new_tasks && !rec.running_tasks_may_finish);
        assert!(!workflow_running_tasks_may_finish(&conn, "flujo-arch").unwrap());
        // Auditoria con el modo de cada acto.
        let modes: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT detail_json FROM runtime_audit_events
                 WHERE action='workflow.archive' AND object_id='flujo-arch' ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0)).unwrap()
                .collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(modes.len(), 2);
        assert!(modes[0].contains("\"drain\""), "{modes:?}");
        assert!(modes[1].contains("\"stop_now\""), "{modes:?}");
        // Reactivar limpia modo y vuelve a aceptar.
        let rec = activate_workflow(&mut conn, "flujo-arch", opts(), "op", 600).unwrap();
        assert!(!rec.archived && rec.archive_mode.is_none() && rec.accepts_new_tasks);
        // Guarda sobre workflow fantasma: error, no false ambiguo.
        assert!(matches!(workflow_accepts_new_tasks(&conn, "no-existe"),
            Err(CrudError::NotFound(_))));
        assert!(matches!(archive_workflow(&mut conn, "no-existe", ArchiveMode::StopNow, "op", 700),
            Err(CrudError::NotFound(_))));
    }
}
