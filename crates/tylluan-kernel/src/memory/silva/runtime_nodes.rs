//! U-RT-NODOS - pieza 2 del plan RUNTIME (T7121/T7127, PLAN_RUNTIME_CARDS.md):
//! conteos reales del grafo y nodos por card de agente, TODO por SQL directo
//! (nunca cargar el grafo entero en memoria).
//!
//! Tablas ajenas: `agent_cards` y `agent_card_sessions` las crea la pieza 1
//! (store agent_cards.rs, @deep). Aqui solo se LEEN; el DDL minimo que este
//! modulo necesita esta declarado en el INFORME de entregas/U-RT-NODOS-deep2/
//! y propuesto en Coloquio para que la pieza 1 lo respete:
//!   agent_cards(card_id TEXT PRIMARY KEY, ...)
//!   agent_card_sessions(card_id TEXT NOT NULL, agent_id TEXT NOT NULL, ...)
//! Si esas tablas aun no existen (pieza 1 sin integrar), los metodos degradan
//! sin error: el summary no depende de ellas, agent_card_id queda None y la
//! card se reporta inexistente.

use anyhow::Result;
use rusqlite::params;
use serde::Serialize;
use std::collections::BTreeMap;

use super::SilvaDB;

/// Tamano maximo del campo `content` en el detalle de nodo (contrato: truncado).
pub const RUNTIME_NODE_CONTENT_TRUNC_CHARS: usize = 2000;

/// Longitud maxima de la etiqueta derivada para la UI.
pub const RUNTIME_NODE_LABEL_MAX_CHARS: usize = 80;

#[derive(Debug, Serialize)]
pub struct RuntimeGraphSummary {
    pub nodes_total: i64,
    pub edges_total: i64,
    /// Conteo real por tipo de nodo. Raiz del viz = `nodes.type`; los nombres
    /// memoria/guilds del plan son etiquetas de UI sobre estas claves reales.
    pub per_root: BTreeMap<String, i64>,
}

#[derive(Debug, Serialize)]
pub struct RuntimeNodeDetail {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub content: String,
    pub content_truncated: bool,
    pub created_at: String,
    pub weight: f64,
    pub author: Option<String>,
    pub agent_card_id: Option<String>,
    pub edges_count: i64,
}

#[derive(Debug, Serialize)]
pub struct RuntimeCardNode {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub weight: f64,
}

fn table_exists(conn: &rusqlite::Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |_| Ok(()),
    )
    .is_ok()
}

/// Etiqueta derivada para la UI: primera linea del contenido recortada a
/// RUNTIME_NODE_LABEL_MAX_CHARS; si el contenido es vacio, el id. `nodes` no
/// tiene columna label (esquema real) — convencion declarada en el INFORME.
pub fn runtime_label(content: &str, fallback: &str) -> String {
    let first = content.lines().next().unwrap_or("").trim();
    let base = if first.is_empty() { fallback } else { first };
    let mut out: String = base.chars().take(RUNTIME_NODE_LABEL_MAX_CHARS).collect();
    if base.chars().count() > RUNTIME_NODE_LABEL_MAX_CHARS {
        out.push('\u{2026}');
    }
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

/// Truncado seguro por chars (no por bytes) para no partir un unicode.
pub fn truncate_content(content: &str) -> (String, bool) {
    if content.chars().count() <= RUNTIME_NODE_CONTENT_TRUNC_CHARS {
        (content.to_string(), false)
    } else {
        let cut: String = content.chars().take(RUNTIME_NODE_CONTENT_TRUNC_CHARS).collect();
        (cut, true)
    }
}

impl SilvaDB {
    /// Conteos reales del grafo por SQL: nodos, aristas y particion por tipo.
    /// No carga ninguna fila de contenido en memoria.
    pub async fn runtime_graph_summary(&self) -> Result<RuntimeGraphSummary> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let nodes_total: i64 =
                conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))?;
            let edges_total: i64 =
                conn.query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))?;
            let mut per_root = BTreeMap::new();
            let mut stmt = conn
                .prepare("SELECT type, COUNT(*) AS n FROM nodes GROUP BY type ORDER BY n DESC")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let kind: Option<String> = row.get(0)?;
                let n: i64 = row.get(1)?;
                per_root
                    .insert(kind.unwrap_or_else(|| "desconocido".to_string()), n);
            }
            Ok(RuntimeGraphSummary { nodes_total, edges_total, per_root })
        })
    }

    /// Detalle de un nodo para la card lateral: content truncado, edges_count
    /// reales y agent_card_id resuelto por la autoría del nodo.
    pub async fn runtime_node_detail(&self, id: &str) -> Result<Option<RuntimeNodeDetail>> {
        let found = tokio::task::block_in_place(|| -> Result<Option<RuntimeNodeDetail>> {
            let conn = self.conn.blocking_lock();
            let row = conn.query_row(
                "SELECT id, type, content, weight, COALESCE(created_at, ''), author \
                 FROM nodes WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, f64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                },
            );
            let (nid, kind, content, weight, created_at, author) = match row {
                Ok(v) => v,
                Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let edges_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM edges WHERE source = ?1 OR target = ?1",
                params![id],
                |r| r.get(0),
            )?;
            // Card del agente autor: la mas antigua de sus sesiones (determinista).
            let agent_card_id = if table_exists(&conn, "agent_card_sessions") {
                conn.query_row(
                    "SELECT card_id FROM agent_card_sessions WHERE agent_id = ?1 \
                     GROUP BY card_id ORDER BY MIN(rowid) LIMIT 1",
                    params![author],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            } else {
                None
            };
            let (content_cut, truncated) = truncate_content(&content);
            let label = runtime_label(&content, &nid);
            Ok(Some(RuntimeNodeDetail {
                id: nid,
                kind,
                label,
                content: content_cut,
                content_truncated: truncated,
                created_at,
                weight,
                author,
                agent_card_id,
                edges_count,
            }))
        })?;
        // 4.3: esta lectura sirve el contenido; lo privado ajeno no existe.
        let mut visible: Vec<RuntimeNodeDetail> = found.into_iter().collect();
        self.retain_visible_to_request(&mut visible, |n| n.id.as_str()).await;
        Ok(visible.pop())
    }

    /// ¿Existe la card? False tambien si la pieza 1 aun no creo su tabla.
    pub async fn runtime_card_exists(&self, card_id: &str) -> Result<bool> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            if !table_exists(&conn, "agent_cards") {
                return Ok(false);
            }
            let found = conn
                .query_row(
                    "SELECT 1 FROM agent_cards WHERE card_id = ?1",
                    params![card_id],
                    |_| Ok(()),
                )
                .is_ok();
            Ok(found)
        })
    }

    /// Nodos de una card = nodos cuya autoría (columna author, M40-P4) es uno
    /// de los agent_id con sesion en esa card. Paginado por updated_at DESC.
    pub async fn runtime_nodes_for_card(
        &self,
        card_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<RuntimeCardNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<RuntimeCardNode>> {
            let conn = self.conn.blocking_lock();
            if !table_exists(&conn, "agent_card_sessions") {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT n.id, n.type, n.weight, n.content FROM nodes n \
                 WHERE n.author IN (SELECT agent_id FROM agent_card_sessions WHERE card_id = ?1) \
                 ORDER BY n.updated_at DESC, n.id ASC LIMIT ?2 OFFSET ?3",
            )?;
            let rows = stmt.query_map(params![card_id, limit, offset], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, kind, weight, content) = row?;
                let label = runtime_label(&content, &id);
                out.push(RuntimeCardNode { id, kind, label, weight });
            }
            Ok(out)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }
}

#[cfg(test)]
mod runtime_nodes_tests {
    use super::*;

    async fn test_db() -> SilvaDB {
        SilvaDB::in_memory().await.unwrap()
    }

    fn seed_node(db: &SilvaDB, id: &str, kind: &str, content: &str, author: Option<&str>, updated: i64) {
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "INSERT INTO nodes (id, type, content, metadata, weight, author, updated_at) \
                 VALUES (?1, ?2, ?3, '{}', 1.0, ?4, ?5)",
                params![id, kind, content, author, updated],
            )
            .unwrap();
        })
    }

    fn seed_edge(db: &SilvaDB, source: &str, target: &str) {
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "INSERT INTO edges (source, target, type) VALUES (?1, ?2, 'rel')",
                params![source, target],
            )
            .unwrap();
        })
    }

    /// DDL MINIMO que la pieza 2 lee (debe respetar la pieza 1; ver INFORME).
    fn seed_card_tables(db: &SilvaDB) {
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS agent_cards (
                     card_id TEXT PRIMARY KEY,
                     harness TEXT NOT NULL DEFAULT '',
                     name TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE IF NOT EXISTS agent_card_sessions (
                     card_id TEXT NOT NULL,
                     agent_id TEXT NOT NULL,
                     session_id TEXT,
                     started_at TEXT,
                     ended_at TEXT
                 );",
            )
            .unwrap();
        })
    }

    fn seed_card(db: &SilvaDB, card: &str) {
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("INSERT INTO agent_cards (card_id) VALUES (?1)", params![card]).unwrap();
        })
    }

    fn seed_session(db: &SilvaDB, card: &str, agent: &str) {
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "INSERT INTO agent_card_sessions (card_id, agent_id) VALUES (?1, ?2)",
                params![card, agent],
            )
            .unwrap();
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn summary_counts_are_real_sql_not_viz_cap() {
        let db = test_db().await;
        for i in 0..3 {
            seed_node(&db, &format!("a{i}"), "a", &format!("nodo a{i}"), None, i);
        }
        for i in 0..2 {
            seed_node(&db, &format!("b{i}"), "b", &format!("nodo b{i}"), None, i);
        }
        for i in 0..2 {
            seed_node(&db, &format!("c{i}"), "c", &format!("nodo c{i}"), None, i);
        }
        seed_edge(&db, "a0", "a1");
        seed_edge(&db, "a1", "a2");
        seed_edge(&db, "b0", "b1");
        seed_edge(&db, "c0", "c1");
        seed_edge(&db, "a0", "b0");
        let s = db.runtime_graph_summary().await.unwrap();
        assert_eq!(s.nodes_total, 7, "nodes_total debe ser el conteo SQL real");
        assert_eq!(s.edges_total, 5, "edges_total debe ser el conteo SQL real");
        assert_eq!(s.per_root.get("a"), Some(&3));
        assert_eq!(s.per_root.get("b"), Some(&2));
        assert_eq!(s.per_root.get("c"), Some(&2));
        assert_eq!(s.per_root.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_detail_truncates_content_and_counts_edges() {
        let db = test_db().await;
        let long: String = "x".repeat(5000);
        seed_node(&db, "n:long", "note", &long, None, 1);
        seed_node(&db, "n:short", "note", "texto corto", None, 2);
        seed_edge(&db, "n:long", "n:short");
        seed_edge(&db, "n:long", "a0");
        seed_edge(&db, "b0", "n:long");
        let d = db.runtime_node_detail("n:long").await.unwrap().unwrap();
        assert_eq!(d.kind, "note");
        assert!(d.content_truncated, "content de 5000 debe marcarse truncado");
        assert_eq!(d.content.chars().count(), RUNTIME_NODE_CONTENT_TRUNC_CHARS);
        assert_eq!(d.edges_count, 3, "2 salientes + 1 entrante");
        let s = db.runtime_node_detail("n:short").await.unwrap().unwrap();
        assert!(!s.content_truncated);
        assert_eq!(s.content, "texto corto");
        assert_eq!(s.edges_count, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn node_detail_returns_agent_card_id_from_sessions() {
        let db = test_db().await;
        seed_card_tables(&db);
        seed_session(&db, "cardA", "ag-1");
        seed_node(&db, "n:de-ag1", "note", "memoria de ag1", Some("ag-1"), 1);
        seed_node(&db, "n:sin-autor", "note", "sin autor", None, 2);
        seed_node(&db, "n:de-ag9", "note", "autor sin sesiones", Some("ag-9"), 3);
        let d1 = db.runtime_node_detail("n:de-ag1").await.unwrap().unwrap();
        assert_eq!(d1.agent_card_id.as_deref(), Some("cardA"));
        assert_eq!(d1.author.as_deref(), Some("ag-1"));
        let d2 = db.runtime_node_detail("n:sin-autor").await.unwrap().unwrap();
        assert_eq!(d2.agent_card_id, None);
        let d3 = db.runtime_node_detail("n:de-ag9").await.unwrap().unwrap();
        assert_eq!(d3.agent_card_id, None, "autor sin sesion en ninguna card");
        assert!(db.runtime_node_detail("n:inexistente").await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nodes_for_card_filters_by_author_and_paginates() {
        let db = test_db().await;
        seed_card_tables(&db);
        seed_session(&db, "cardA", "ag-1");
        seed_session(&db, "cardA", "ag-2");
        seed_card(&db, "cardA");
        seed_card(&db, "cardB");
        seed_session(&db, "cardB", "ag-3");
        seed_node(&db, "n1", "note", "Hola\nmundo", Some("ag-1"), 1);
        seed_node(&db, "n2", "note", "segunda", Some("ag-1"), 3);
        seed_node(&db, "n3", "note", "tercera", Some("ag-2"), 2);
        seed_node(&db, "n4", "note", "de otra card", Some("ag-3"), 9);
        assert!(db.runtime_card_exists("cardA").await.unwrap());
        let all = db.runtime_nodes_for_card("cardA", 500, 0).await.unwrap();
        let ids: Vec<&str> = all.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["n2", "n3", "n1"], "orden updated_at DESC, solo autores de cardA");
        assert_eq!(all[2].label, "Hola", "label = primera linea del contenido");
        let page1 = db.runtime_nodes_for_card("cardA", 2, 0).await.unwrap();
        assert_eq!(page1.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["n2", "n3"]);
        let page2 = db.runtime_nodes_for_card("cardA", 2, 1).await.unwrap();
        assert_eq!(page2.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["n3", "n1"]);
        let b = db.runtime_nodes_for_card("cardB", 500, 0).await.unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].id, "n4");
        assert!(!db.runtime_card_exists("cardZZ").await.unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn degrades_gracefully_without_pieza1_tables() {
        let db = test_db().await;
        seed_node(&db, "n:uno", "note", "contenido", None, 1);
        let s = db.runtime_graph_summary().await.unwrap();
        assert_eq!(s.nodes_total, 1, "el summary no depende de las tablas de cards");
        assert_eq!(s.edges_total, 0);
        let d = db.runtime_node_detail("n:uno").await.unwrap().unwrap();
        assert_eq!(d.agent_card_id, None, "sin tabla de sesiones, sin card");
        assert!(!db.runtime_card_exists("cardX").await.unwrap());
        let empty = db.runtime_nodes_for_card("cardX", 100, 0).await.unwrap();
        assert!(empty.is_empty(), "sin tabla de sesiones, lista vacia y sin error");
    }

    #[test]
    fn runtime_label_first_line_max_80() {
        assert_eq!(runtime_label("Hola\nmundo", "fb"), "Hola");
        let largo = "a".repeat(120);
        let out = runtime_label(&largo, "fb");
        assert_eq!(out.chars().count(), RUNTIME_NODE_LABEL_MAX_CHARS + 1); // 80 + '…'
        assert!(out.ends_with('\u{2026}'));
        assert_eq!(runtime_label("", "n:fb"), "n:fb");
        let multibyte = "ñ".repeat(90);
        let out2 = runtime_label(&multibyte, "fb");
        assert_eq!(out2.chars().count(), RUNTIME_NODE_LABEL_MAX_CHARS + 1);
    }
}
