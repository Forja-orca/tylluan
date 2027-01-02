use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::params;
use serde_json;
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{info, warn};

use super::{GraphNode, SilvaStats, DURABLE_SUMMARY_EXCLUSION};
use crate::transport::http::McpSession;

impl super::SilvaDB {
    /// Recuerdos devueltos a agentes desde `since_unix`, los mas nuevos primero:
    /// (nodo, agente, instante). El panel mueve a cada agente hacia el suyo.
    pub async fn recent_recalls(&self, since_unix: i64, limit: usize) -> Result<Vec<(String, String, i64)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT node_id, agent_id, MAX(touched_at) AS at FROM node_traces INDEXED BY idx_node_traces_time
                 WHERE touched_at >= ?1 AND trace_type = 'recall'
                 GROUP BY node_id, agent_id ORDER BY at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(rusqlite::params![since_unix, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Who did what since `since_unix`: (agent, trace type, times). Only traces
    /// left by an agent's own actions; never memory content.
    pub async fn recent_agent_activity(&self, since_unix: i64) -> Result<Vec<(String, String, i64)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT agent_id, trace_type, COUNT(*) FROM node_traces
                 WHERE touched_at >= ?1 AND (trace_type = 'recall' OR trace_type LIKE 'tool_call:%')
                 GROUP BY agent_id, trace_type
                 ORDER BY MAX(touched_at) DESC LIMIT 50",
            )?;
            let rows = stmt.query_map(params![since_unix], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    pub async fn record_tool_call(
        &self,
        agent_id: &str,
        tool_name: &str,
        guild_name: &str,
        success: bool,
        latency_ms: u64,
    ) -> Result<()> {
        let agent_id = agent_id.to_string();
        let tool_name = tool_name.to_string();
        let guild_name = guild_name.to_string();
        let silva_conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let conn = silva_conn.blocking_lock();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;

            conn.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                params![format!("agent:{}", agent_id), agent_id, now, format!("tool_call:{}", tool_name)],
            ).ok();

            conn.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                params![format!("guild:{}", guild_name), agent_id, now, "guild_call"],
            ).ok();

            conn.execute(
                "INSERT INTO guild_call_stats (guild_name, total_calls, successful_calls, total_latency_ms, last_call_unix)
                 VALUES (?1, 1, ?2, ?3, ?4)
                 ON CONFLICT(guild_name) DO UPDATE SET
                   total_calls = total_calls + 1,
                   successful_calls = successful_calls + ?2,
                   total_latency_ms = total_latency_ms + ?3,
                   last_call_unix = ?4",
                params![guild_name, if success { 1i64 } else { 0i64 }, latency_ms as i64, now],
            ).ok();

            Ok::<(), anyhow::Error>(())
        }).await.context("record_tool_call spawn_blocking failed")??;
        Ok(())
    }

    /// Consolidate similar episode nodes into concept nodes (R15-2).
    ///
    /// Loads up to `max_batch` episode nodes, computes pairwise token Jaccard similarity,
    /// and merges pairs above `similarity_threshold` into a single "concept" node.
    /// Original episodes are soft-deprecated to weight 0.02.
    pub async fn consolidate_episodes(
        &self,
        similarity_threshold: f64,
        max_batch: usize,
    ) -> Result<usize> {
        if max_batch == 0 {
            return Ok(0);
        }

        let episodes: Vec<(String, String, f64)> = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, content, weight FROM nodes WHERE type = 'episode' ORDER BY weight DESC LIMIT ?1"
            )?;
            let rows = stmt.query_map(
                rusqlite::params![max_batch as i64],
                |row| {
                    let id: String = row.get(0)?;
                    let content: String = row.get(1)?;
                    let weight: f64 = row.get(2)?;
                    Ok((id, content, weight))
                },
            )?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok::<_, anyhow::Error>(results)
        })?;

        if episodes.len() < 2 {
            return Ok(0);
        }

        let mut merges = 0usize;
        let n = episodes.len();

        for i in 0..n {
            for j in (i + 1)..n {
                let sim = super::jaccard_similarity(&episodes[i].1, &episodes[j].1);
                if sim > similarity_threshold {
                    let id_a = &episodes[i].0;
                    let id_b = &episodes[j].0;
                    let weight_a = episodes[i].2;
                    let weight_b = episodes[j].2;

                    let combined = format!("{id_a}:{id_b}");
                    let hash: u64 = combined.bytes().fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
                    let concept_id = format!("concept:merged:{hash:x}");

                    let content = if episodes[i].1.len() >= episodes[j].1.len() {
                        episodes[i].1.clone()
                    } else {
                        episodes[j].1.clone()
                    };

                    let merged_weight = ((weight_a + weight_b) / 2.0) * 1.15;
                    let meta = serde_json::json!({
                        "source": "consolidation",
                        "merged_from": [id_a, id_b],
                        "similarity": sim
                    }).to_string();

                    self.upsert_node(&concept_id, "concept", &content, &meta).await?;
                    self.set_weight(&concept_id, merged_weight).await?;

                    self.set_weight(id_a, 0.02).await?;
                    self.set_weight(id_b, 0.02).await?;

                    merges += 1;
                }
            }
        }

        Ok(merges)
    }

    /// Meta-Cognitive Pruning (GC cognitivo) for peripheral/isolated low-weight old nodes (R17-3).
    pub fn meta_cognitive_prune(
        &self,
        weight_threshold: f32,
        age_hours: u64,
        neighbor_activity_window_hours: u64,
    ) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            use std::time::{SystemTime, UNIX_EPOCH};
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            let age_cutoff = now_secs - (age_hours as i64 * 3600);
            let activity_cutoff = now_secs - (neighbor_activity_window_hours as i64 * 3600);

            let candidates: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT id FROM nodes
                     WHERE weight < ?1 AND (
                         CASE
                             WHEN typeof(created_at) = 'integer' THEN created_at
                             WHEN typeof(created_at) = 'real' THEN created_at
                             ELSE CAST(strftime('%s', created_at) AS INTEGER)
                         END
                     ) < ?2
                       AND protected = 0
                       AND lifecycle_state != 'archived'
                       AND type NOT IN ('concept', 'lesson', 'identity', 'agent_summary', 'session_digest', 'consolidated_summary')
                       AND weight > 0.005
                     LIMIT 100"
                )?;
                stmt.query_map(params![weight_threshold, age_cutoff], |row| row.get(0))?
                    .filter_map(|r| r.ok()).collect()
            };

            let mut archived = 0;
            for node_id in candidates {
                let active_neighbor: bool = conn.query_row(
                    "SELECT COUNT(*) > 0 FROM edges e
                     JOIN nodes n ON (n.id = e.target OR n.id = e.source)
                     WHERE (e.source = ?1 OR e.target = ?1)
                       AND n.last_accessed > ?2",
                    params![node_id, activity_cutoff],
                    |row| row.get(0),
                ).unwrap_or(false);

                if !active_neighbor {
                    // Paso 1.1: archivar es lifecycle_state='archived'
                    // (reversible, con transición), no reescribir el type.
                    conn.execute(
                        "UPDATE nodes SET weight = weight * 0.01 WHERE id = ?1",
                        params![node_id],
                    )?;
                    archived += super::archive_nodes_where(
                        &conn, "id = ?1", &[&node_id], "meta_cognitive_prune",
                    )?;
                }
            }
            Ok(archived)
        })
    }

    /// Truth Maintenance System — deprecate contradicting nodes on remember (R17-1).
    /// High-similarity (>0.80 cosine) nodes with different content and same prefix → deprecated.
    pub async fn deprecate_contradictions(&self, node_id: &str, embedding: &[f32], content: &str) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let prefix = node_id.splitn(4, ':').take(3).collect::<Vec<_>>().join(":");
            let candidates: Vec<(String, Vec<u8>, String)> = {
                let mut stmt = conn.prepare(
                    "SELECT n.id, ne.embedding, n.content FROM nodes n
                     JOIN node_embeddings ne ON ne.node_id = n.id
                     WHERE n.id LIKE ?1 AND n.weight > 0.05 AND n.id != ?2
                     LIMIT 20"
                )?;
                stmt.query_map(params![format!("{}%", prefix), node_id], |row| {
                    Ok((row.get::<_,String>(0)?, row.get::<_,Vec<u8>>(1)?, row.get::<_,String>(2)?))
                })?.filter_map(|r| r.ok()).collect()
            };
            let mut deprecated = 0;
            for (cid, cemb_bytes, ccontent) in candidates {
                if ccontent == content { continue; }
                let cemb_f: Vec<f32> = cemb_bytes.chunks_exact(4)
                    .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap_or([0u8;4])))
                    .collect();
                let a_bytes: Vec<u8> = embedding.iter().flat_map(|f| f.to_le_bytes()).collect();
                let b_bytes: Vec<u8> = cemb_f.iter().flat_map(|f| f.to_le_bytes()).collect();
                let sim = super::cosine_similarity(&a_bytes, &b_bytes);
                if sim > 0.80 {
                    conn.execute(
                        "UPDATE nodes SET weight = weight * 0.1,
                         content = '[DEPRECATED by ' || ?2 || '] ' || content
                         WHERE id = ?1 AND weight > 0.05",
                        params![cid, node_id],
                    )?;
                    deprecated += 1;
                }
            }
            Ok::<usize, anyhow::Error>(deprecated)
        })
    }

    /// Get deprecated nodes (whose content starts with "[DEPRECATED by") ordered by weight ASC up to a limit (R18-3).
    pub async fn get_deprecated_nodes(&self, limit: usize) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance \
                 FROM nodes WHERE content LIKE '[DEPRECATED by%' ORDER BY weight ASC LIMIT ?1"
            )?;
            let rows = stmt.query_map(
                rusqlite::params![limit as i64],
                |row| Ok(GraphNode {
                    id: row.get(0)?,
                    node_type: row.get(1)?,
                    content: row.get(2)?,
                    metadata: row.get(3)?,
                    weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?,
                    created_at: row.get(8)?,
                    updated_at: row.get(9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                }),
            )?;

            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok(results)
        })
    }

    pub async fn save_sessions(&self, sessions: &HashMap<String, McpSession>) -> Result<()> {
        let sessions: HashMap<String, McpSession> = sessions.clone();
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            for session in sessions.values() {
                let _ = conn.execute(
                    "INSERT INTO mcp_sessions (id, agent_id, client_name, last_active_unix, tool_count, last_intent, last_guild, created_unix)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(agent_id) DO UPDATE SET
                         client_name = ?3, last_active_unix = ?4, tool_count = ?5, last_intent = ?6, last_guild = ?7, id = ?1",
                    rusqlite::params![
                        session.id, session.agent_id.as_deref().unwrap_or("anonymous"),
                        // D-164: u64 ya no implementa ToSql en rusqlite 0.41.
                        session.client_name, session.last_active_unix as i64, session.tool_count as i64,
                        session.last_intent, session.last_guild, session.created_unix as i64
                    ],
                );
            }
        }).await.ok();
        Ok(())
    }
    pub async fn load_sessions(&self) -> Result<HashMap<String, McpSession>> {
        info!("🌲 SilvaDB: Loading persistent sessions...");
        let conn = Arc::clone(&self.conn);
        let result = tokio::task::spawn_blocking(move || -> Result<HashMap<String, McpSession>> {
            let conn = conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, client_name, last_active_unix, tool_count, last_intent, last_guild, created_unix FROM mcp_sessions"
            )?;
            let rows: Vec<McpSession> = stmt.query_map([], |row: &rusqlite::Row| {
                Ok(McpSession {
                    id: row.get(0)?,
                    agent_id: row.get::<_, Option<String>>(1)?,
                    client_name: row.get(2)?,
                    last_active_unix: row.get::<_, i64>(3)? as u64,
                    tool_count: row.get::<_, i64>(4)? as u64,
                    last_intent: row.get(5)?,
                    last_guild: row.get(6)?,
                    mcp_apps: false,
                    created_unix: row.get::<_, i64>(7)? as u64,
                    created_at: std::time::Instant::now(),
                    last_active: std::time::Instant::now(),
                })
            })?.filter_map(|r: Result<McpSession, rusqlite::Error>| r.ok()).collect();
            let mut sessions = HashMap::new();
            for s in rows { sessions.insert(s.id.clone(), s); }
            Ok(sessions)
        }).await.context("Failed to spawn blocking task for sessions")??;
        info!("🌲 SilvaDB: Loaded {} persistent sessions.", result.len());
        Ok(result)
    }

    /// D5009b (H-HER-H-01): variante de [`Self::load_sessions`] que **no espera nunca**.
    ///
    /// `load_sessions` hace `blocking_lock()` sobre la conexión SQLite **compartida**: si otro
    /// task del arranque la tiene tomada, el arranque se queda ahí (el hueco de 88-95 s medido).
    /// Envolverla en `tokio::time::timeout` **no** lo arregla: `spawn_blocking` no es cancelable,
    /// así que al vencer el plazo la tarea sigue viva esperando el candado y compitiendo por la
    /// conexión con los demás consumidores (H-HER-H-01). Esta variante intenta el candado **una
    /// vez**; si está ocupado devuelve error al instante y **no deja ninguna tarea detrás**.
    pub async fn load_sessions_if_free(&self) -> Result<HashMap<String, McpSession>> {
        let conn = self.conn.try_lock().map_err(|_| {
            anyhow::anyhow!("conexión SQLite ocupada: arranco sin las sesiones persistidas")
        })?;
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, client_name, last_active_unix, tool_count, last_intent, last_guild, created_unix FROM mcp_sessions"
        )?;
        let rows: Vec<McpSession> = stmt
            .query_map([], |row: &rusqlite::Row| {
                Ok(McpSession {
                    id: row.get(0)?,
                    agent_id: row.get::<_, Option<String>>(1)?,
                    client_name: row.get(2)?,
                    last_active_unix: row.get::<_, i64>(3)? as u64,
                    tool_count: row.get::<_, i64>(4)? as u64,
                    last_intent: row.get(5)?,
                    last_guild: row.get(6)?,
                    mcp_apps: false,
                    created_unix: row.get::<_, i64>(7)? as u64,
                    created_at: std::time::Instant::now(),
                    last_active: std::time::Instant::now(),
                })
            })?
            .filter_map(|r: Result<McpSession, rusqlite::Error>| r.ok())
            .collect();
        let mut sessions = HashMap::new();
        for s in rows {
            sessions.insert(s.id.clone(), s);
        }
        info!("🌲 SilvaDB: Loaded {} persistent sessions (sin espera).", sessions.len());
        Ok(sessions)
    }

    /// U-KERNEL-COLGADO-R2 (deep2, 14-dic): reintento ACOTADO de la restauracion
    /// de sesiones. En produccion la variante sin espera perdio la carrera contra
    /// el primer ciclo de NightConsolidation 12 ms tras el boot (log 15:26:10):
    /// Sessions restored: 0. Esta variante reintenta `retries` veces con `delay`
    /// usando SIEMPRE load_sessions_if_free: nunca queda una tarea bloqueada
    /// sosteniendo el candado (invariante D5009b intacta).
    pub async fn load_sessions_if_free_with_retry(
        &self,
        retries: u32,
        delay: std::time::Duration,
    ) -> Result<HashMap<String, McpSession>> {
        let mut intento = 0u32;
        loop {
            match self.load_sessions_if_free().await {
                Ok(s) => return Ok(s),
                Err(e) if intento < retries => {
                    intento += 1;
                    warn!("🌲 SilvaDB: {e}; reintento {intento}/{retries} en {delay:?}");
                    tokio::time::sleep(delay).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
    pub async fn get_detailed_stats(&self) -> Result<serde_json::Value> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let node_count: i64 = conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))?;
            let edge_count: i64 = conn.query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))?;
            let protected_count: i64 = conn.query_row("SELECT COUNT(*) FROM nodes WHERE protected = 1", [], |r| r.get(0))?;
            let conflicted_count: i64 = conn.query_row("SELECT COUNT(*) FROM nodes WHERE conflicted = 1", [], |r| r.get(0))?;
            let identity_count: i64 = conn.query_row("SELECT COUNT(*) FROM nodes WHERE type = 'identity'", [], |r| r.get(0))?;

            let mut by_type = serde_json::Map::new();
            {
                let mut stmt = conn.prepare("SELECT type, COUNT(*) as count FROM nodes GROUP BY type ORDER BY count DESC")?;
                let rows = stmt.query_map([], |r| {
                    let node_type: String = r.get(0)?;
                    let count: i64 = r.get(1)?;
                    Ok((node_type, count))
                })?;
                for (t, c) in rows.flatten() {
                    by_type.insert(t, serde_json::json!(c));
                }
            }

            // by_type_active: excludes nodes with metadata.superseded_by set,
            // so synthetic/factual ratios in dashboards reflect reality,
            // not stale superseded nodes inflating the count (drift_guard fix).
            let mut by_type_active = serde_json::Map::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT type, COUNT(*) as count FROM nodes \
                     WHERE json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NULL \
                     GROUP BY type ORDER BY count DESC"
                )?;
                let rows = stmt.query_map([], |r| {
                    let node_type: String = r.get(0)?;
                    let count: i64 = r.get(1)?;
                    Ok((node_type, count))
                })?;
                for (t, c) in rows.flatten() {
                    by_type_active.insert(t, serde_json::json!(c));
                }
            }

            // IVF Index stats: count centroids and check readiness
            let n_centroids: i64 = conn.query_row(
                "SELECT COUNT(*) FROM cluster_centroids",
                [],
                |r| r.get(0),
            ).unwrap_or(0);
            let ivf_ready = n_centroids > 0;

            // Dirección #5 (memoria explicable): frescura explícita por índice.
            // Una respuesta puede decir "estos índices, esta antigüedad" en vez
            // de fingir que la memoria no existe cuando un índice va retrasado.
            let dense_count: i64 =
                conn.query_row("SELECT COUNT(*) FROM node_embeddings", [], |r| r.get(0)).unwrap_or(0);
            let sparse_count: i64 =
                conn.query_row("SELECT COUNT(*) FROM node_sparse_embeddings", [], |r| r.get(0)).unwrap_or(0);
            // D-23: `SELECT COUNT(*) FROM nodes_fts` sobre una tabla de contenido
            // externo lee `nodes`, así que siempre "cuadraba" aunque el índice
            // tuviera un 55 % de docids huérfanos. El número real de documentos
            // indexados está en `nodes_fts_docsize` (una fila por docid).
            let fts_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM nodes_fts_docsize", [], |r| r.get(0))
                .unwrap_or(0);
            let fts_desync = super::fts::fts_desync_counts(&conn).unwrap_or_default();

            // last_build: most recent centroid creation time (SQLite rowid as proxy, or created_at if available)
            let last_build: Option<i64> = conn.query_row(
                "SELECT MAX(rowid) FROM cluster_centroids",
                [],
                |r| r.get(0),
            ).ok().flatten();

            Ok(serde_json::json!({
                "node_count": node_count,
                "edge_count": edge_count,
                "protected_count": protected_count,
                "conflicted_count": conflicted_count,
                "identity_count": identity_count,
                "by_type": by_type,
                "by_type_active": by_type_active,
                "ivf_ready": ivf_ready,
                "n_centroids": n_centroids,
                "last_build": last_build,
                "index_freshness": {
                    "dense_rows": dense_count,
                    "sparse_rows": sparse_count,
                    "fts_rows": fts_count,
                    // D-23: desajuste real del índice FTS (docids huérfanos +
                    // nodos sin indexar). 0 = índice al día.
                    "fts_desync": fts_desync.total(),
                    "fts_orphans": fts_desync.orphan,
                    "fts_missing": fts_desync.missing
                }
            }))

        })
    }
    pub async fn apply_cleanup(&self, threshold: f32) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // Paso 1.1: nada se borra solo. Los nodos bajo el umbral (no
            // protegidos, no durables) se ARCHIVAN con transición; el id y
            // el contenido se conservan y un archivado no vuelve a podarse.
            let deleted = super::archive_nodes_where(
                &conn,
                &format!("weight < ?1
                   AND protected = 0
                   AND type NOT IN {DURABLE_SUMMARY_EXCLUSION}"),
                &[&threshold],
                "apply_cleanup",
            )?;
            
            // Cleanup orphan edges that point to non-existent nodes
            let _ = conn.execute(
                "DELETE FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
                []
            )?;
            
            // Cleanup orphan embeddings — BOTH satellite tables must be swept.
            // Only node_sparse_embeddings lacks a FOREIGN KEY (schema v24), so its
            // orphans always need a manual sweep. node_embeddings declares
            // ON DELETE CASCADE, and the vendored libsqlite3-sys build compiles
            // SQLite with SQLITE_DEFAULT_FOREIGN_KEYS=1 (libsqlite3-sys 0.31.0
            // build.rs), so node deletes DO cascade in current dev and production
            // builds — but that enforcement is an artifact of the vendored build
            // flags, not of any explicit PRAGMA in this codebase (none exists;
            // several doc-comments here even claim the opposite). A system-sqlite
            // build, a future toolchain change, or rows orphaned under a relaxed
            // regime would silently reintroduce accumulation — the dense rows then
            // feed the HNSW/IVF rebuild at boot as ghost vectors. Sweep both,
            // matching prune_dead_nodes / purge_deprecated_lessons /
            // cleanup_orphan_nodes, which already do.
            let _ = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                []
            )?;
            let _ = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                []
            )?;
            
            Ok(deleted)
        })
    }
    pub async fn prune_dead_nodes(&self, min_weight: f32) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let deleted = super::archive_nodes_where(
                &conn,
                &format!("weight < ?1
                   AND protected = 0
                   AND type NOT IN {DURABLE_SUMMARY_EXCLUSION}"),
                &[&min_weight],
                "prune_dead_nodes",
            )?;
            let _ = conn.execute(
                "DELETE FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            // U-SINTESIS-HUERFANA: pruned sources must not stay cited by protected syntheses.
            crate::memory::silva::SilvaDB::sweep_orphan_syntheses_tx(&conn)?;
            if deleted > 0 {
                info!("🌲 prune_dead_nodes: archived {} nodes below weight {} (paso 1.1: nada se borra solo)", deleted, min_weight);
            }
            Ok(deleted)
        })
    }
    pub async fn purge_deprecated_lessons(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let deleted = super::archive_nodes_where(
                &conn,
                "type = ?1
                   AND id LIKE ?2
                   AND weight < ?3
                   AND protected = 0
                   AND type NOT IN ('agent_summary', 'session_digest', 'consolidated_summary')",
                &[&"lesson", &"lesson:intent:%", &0.15f32],
                "purge_deprecated_lessons",
            )?;
            let _ = conn.execute(
                "DELETE FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            // U-SINTESIS-HUERFANA: same invariant for the lesson purge.
            crate::memory::silva::SilvaDB::sweep_orphan_syntheses_tx(&conn)?;
            if deleted > 0 {
                info!("🧹 Archived {} contaminated lesson nodes (paso 1.1)", deleted);
            }
            Ok(deleted)
        })
    }
    /// H-51 (T2099, propuesta C de H-49): retencion acotada de `coloquio_memory`
    /// por canal. `keep_turns == 0` es un no-op deliberado (config
    /// `silva.coloquio_retention_turns`, default 0 = APAGADO): con 0 nunca se
    /// borra, ni siquiera el nodo mas viejo del canal mas activo. Con N>0: para
    /// cada canal presente en la metadata del flywheel se borran los
    /// `coloquio_memory` cuyo `turn` queda a mas de N turnos del turno maximo
    /// de ese canal (se conservan los N turnos mas recientes por canal). Los
    /// nodos clasificados como `coloquio_memory` sin `turn`/`channel_id` en
    /// metadata (legacy de hybrid_migration) no se ven afectados: no hay forma
    /// honesta de acotarlos por turno. Cascada manual de
    /// edges/node_embeddings/node_sparse_embeddings: el FK de node_embeddings
    /// SI hace cascade bajo el build vendored (SQLITE_DEFAULT_FOREIGN_KEYS=1,
    /// libsqlite3-sys build.rs:201; ver tests.rs:1320-1324), pero edge y sparse
    /// no tienen FK utilizable, asi que la cascada manual sigue siendo
    /// necesaria, mismo patron que `prune_dead_nodes`.
    pub async fn prune_coloquio_retention(&self, keep_turns: u64) -> Result<usize> {
        if keep_turns == 0 {
            return Ok(0);
        }
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let deleted = super::archive_nodes_where(
                &conn,
                "type = 'coloquio_memory'
                   AND protected = 0
                   AND json_extract(metadata, '$.channel_id') IS NOT NULL
                   AND json_extract(metadata, '$.turn') IS NOT NULL
                   AND json_extract(metadata, '$.turn') <= (
                        SELECT MAX(json_extract(m2.metadata, '$.turn'))
                        FROM nodes m2
                        WHERE m2.type = 'coloquio_memory'
                          AND json_extract(m2.metadata, '$.channel_id') =
                              json_extract(nodes.metadata, '$.channel_id')
                    ) - ?1",
                &[&(keep_turns as i64)],
                "prune_coloquio_retention",
            )?;
            let _ = conn.execute(
                "DELETE FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            if deleted > 0 {
                info!(
                    "🧹 coloquio_retention: archivados {} nodos coloquio_memory con mas de {} turnos por canal (paso 1.1: nada se borra solo)",
                    deleted, keep_turns
                );
            }
            Ok(deleted)
        })
    }
    /// ADR-012 lifecycle state machine — Fase 2/3 transitions, run by
    /// `LifecyclePhase` in NightConsolidation.
    ///
    /// Chain: active → quiet (30d) → consolidated (60d) → archived (90d).
    ///   - Age is measured against `last_agent_access` (real agent recall/ingest
    ///     only, never internal touch_node/decay — ADR-012 §8.2). Nodes never
    ///     accessed by an agent (last_agent_access = 0) age from `created_at`.
    ///   - `protected`, `identity`, and `quarantined` nodes never advance
    ///     (ADR-012 Decision 4: quarantine is an orthogonal axis).
    ///   - Durable summaries keep their lifecycle like any node; the
    ///     DURABLE_SUMMARY_EXCLUSION protects them from *deletion*, not from
    ///     lifecycle degradation.
    ///
    /// Vector tiering: transitioning to `archived` purges the node's embedding
    /// row (preserving node + FTS5 + edges) and invalidates the in-memory
    /// IVF/HNSW indexes so no ghost vector is served. IVF-REHACER: the purge
    /// triggers an immediate rebuild (one `consolidate_ivf_index`), so the
    /// index is only missing while it is being rebuilt, not until the next
    /// consolidate; the 6 h pass and the next startup remain fallbacks —
    /// `consolidate_ivf_index` also treats a >1/3 shrink as stale.
    ///
    /// Returns (active→quiet, quiet→consolidated, consolidated→archived,
    /// embeddings_purged).
    pub async fn apply_lifecycle_transitions(&self) -> Result<(usize, usize, usize, usize)> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let day = 86_400i64;
        let quiet_cutoff = now - 30 * day;
        let consolidated_cutoff = now - 60 * day;
        let archived_cutoff = now - 90 * day;

        let (a2q, q2c, c2a) = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // Effective age: last_agent_access when > 0, else created_at.
            let age_expr = "CASE WHEN last_agent_access > 0 THEN last_agent_access
                             ELSE CAST(strftime('%s', created_at) AS INTEGER) END";
            // SQL interpolation whitelist: lifecycle states are compiled-in
            // constants, but they are interpolated into SQL strings (SQLite
            // cannot parameterize values inside string literals here without
            // losing index usage), so validate against the known set to keep
            // this injection-proof even if callers change later.
            const KNOWN_LIFECYCLE_STATES: &[&str] =
                &["active", "quiet", "consolidated", "archived"];
            // A plain `debug_assert!` here compiles to a no-op in release
            // builds -- exactly the builds Tylluan actually ships -- so it
            // would guard nothing in production. This must be a real
            // runtime check.
            fn assert_known_lifecycle_state(state: &str) -> Result<&str> {
                if !KNOWN_LIFECYCLE_STATES.contains(&state) {
                    anyhow::bail!("unknown lifecycle state interpolated into SQL: {state}");
                }
                Ok(state)
            }
            // Memoria explicable: capture the ids BEFORE each bulk transition so
            // every state change carries its own justification (kind=system,
            // reason=age threshold). Bounded at 1000/tick — NightConsolidation
            // converges over ticks; no unbounded write bursts on Pi4.
            let log_transition = |from: &str, to: &str, cutoff: i64, reason: &str| -> Result<usize> {
                let from = assert_known_lifecycle_state(from)?;
                let ids: Vec<String> = {
                    let mut stmt = conn.prepare(&format!(
                        "SELECT id FROM nodes WHERE lifecycle_state = '{from}' \
                         AND protected = 0 AND type != 'identity' AND quarantined = 0 \
                         AND ({age_expr}) < ?1 LIMIT 1000"
                    ))?;
                    let rows = stmt.query_map(params![cutoff], |r| r.get::<_, String>(0))?;
                    rows.filter_map(|r| r.ok()).collect()
                };
                let n = ids.len();
                if n > 0 {
                    let now_ts = chrono::Utc::now().timestamp();
                    for id in &ids {
                        conn.execute(
                            "INSERT INTO node_transitions (node_id, ts, kind, from_state, to_state, reason) \
                             VALUES (?1, ?2, 'system', ?3, ?4, ?5)",
                            params![id, now_ts, from, to, reason],
                        )?;
                    }
                }
                Ok(n)
            };

            let a2q = log_transition("active", "quiet", quiet_cutoff, "age>30d_since_agent_access")?;
            conn.execute(
                "UPDATE nodes SET lifecycle_state = 'quiet'
                 WHERE lifecycle_state = 'active'
                   AND protected = 0 AND type != 'identity' AND quarantined = 0
                   AND (CASE WHEN last_agent_access > 0 THEN last_agent_access
                             ELSE CAST(strftime('%s', created_at) AS INTEGER) END) < ?1",
                params![quiet_cutoff],
            )?;
            let q2c = log_transition("quiet", "consolidated", consolidated_cutoff, "age>60d_since_agent_access")?;
            conn.execute(
                "UPDATE nodes SET lifecycle_state = 'consolidated'
                 WHERE lifecycle_state = 'quiet'
                   AND protected = 0 AND type != 'identity' AND quarantined = 0
                   AND (CASE WHEN last_agent_access > 0 THEN last_agent_access
                             ELSE CAST(strftime('%s', created_at) AS INTEGER) END) < ?1",
                params![consolidated_cutoff],
            )?;
            let c2a = log_transition("consolidated", "archived", archived_cutoff, "age>90d_since_agent_access")?;
            conn.execute(
                "UPDATE nodes SET lifecycle_state = 'archived'
                 WHERE lifecycle_state = 'consolidated'
                   AND protected = 0 AND type != 'identity' AND quarantined = 0
                   AND (CASE WHEN last_agent_access > 0 THEN last_agent_access
                             ELSE CAST(strftime('%s', created_at) AS INTEGER) END) < ?1",
                params![archived_cutoff],
            )?;
            Ok::<_, anyhow::Error>((a2q, q2c, c2a))
        })?;

        // Vector tiering: drop embeddings of archived nodes, keep node+FTS5+edges.
        // Sparse signatures (v24) follow the same policy — an archived node must
        // not surface through the sparse RRF source either.
        let purged = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let dense = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id IN
                 (SELECT id FROM nodes WHERE lifecycle_state = 'archived')",
                [],
            );
            let sparse = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id IN
                 (SELECT id FROM nodes WHERE lifecycle_state = 'archived')",
                [],
            );
            dense.map(|d| d + sparse.unwrap_or(0))
        })?;

        if purged > 0 {
            self.invalidate_vector_indexes().await;
            // IVF-REHACER (TL 29-dic): invalidate_vector_indexes borra el .fjv1
            // y los indices en memoria (IVF/HNSW) para no servir vectores
            // fantasma; sin reconstruccion inmediata el kernel sirve SIN indice
            // hasta la pasada de 6 h o el siguiente arranque (medido en
            // produccion: mediana 7,0 s contra 4,4 y maximo 52 s contra 6).
            // Reconstruir aqui UNA vez, tras la purga que lo invalido: el
            // k-means corre sin el candado de la conexion (arreglo del 15-dic),
            // asi que el recuerdo no se bloquea; esta pasada corre en el bucle
            // de NightConsolidation (fondo, primer ciclo a los 600 s del boot),
            // no en el arranque. Sin purga (guard de arriba) no se reconstruye.
            match self.consolidate_ivf_index().await {
                Ok(r) if !r.skipped => info!(
                    "🔬 IVF reconstruido tras la purga de vectores: {} centroides en {}ms",
                    r.n_centroids, r.elapsed_ms
                ),
                Ok(_) => {}
                Err(e) => warn!("🔬 La reconstruccion IVF tras la purga fallo: {e}"),
            }
        }

        Ok((a2q, q2c, c2a, purged as usize))
    }

    pub async fn edge_count(&self) -> Result<i64> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM edges", [], |row| row.get(0)
            )?;
            Ok(count)
        })
    }
    pub async fn stats(&self) -> Result<SilvaStats> {
        let (page_count, page_size) = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let page_count: i64 = conn.query_row(
                "PRAGMA page_count", [], |row| row.get(0)
            )?;
            let page_size: i64 = conn.query_row(
                "PRAGMA page_size", [], |row| row.get(0)
            )?;
            Ok::<(i64, i64), anyhow::Error>((page_count, page_size))
        })?;
        Ok(SilvaStats {
            page_count,
            page_size,
            total_bytes: page_count * page_size,
            node_count: self.node_count().await? as i64,
            edge_count: self.edge_count().await?,
        })
    }
    pub async fn vacuum(&self) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute_batch("VACUUM")?;
            Ok::<(), anyhow::Error>(())
        })?;
        info!("🌲 SilvaDB vacuumed.");
        Ok(())
    }
    pub async fn top_hot_nodes(&self, limit: usize) -> Result<Vec<(String, u64)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT node_id, COUNT(*) as cnt FROM node_traces GROUP BY node_id ORDER BY cnt DESC LIMIT ?1"
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                ))
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })
    }

    pub async fn cleanup_orphan_nodes(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // Paso 1.1: ni siquiera la limpieza pedida por el operador
            // borra en duro; archiva (reversible). Borrar es forget_*.
            let deleted = super::archive_nodes_where(
                &conn,
                "id NOT IN (SELECT DISTINCT source FROM edges)
                   AND id NOT IN (SELECT DISTINCT target FROM edges)
                   AND protected = 0
                   AND type != 'identity'
                   AND type != 'agent_summary'",
                &[],
                "cleanup_orphan_nodes",
            )?;
            
            // Clean up their embeddings
            let _ = conn.execute(
                "DELETE FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            let _ = conn.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            
            if deleted > 0 {
                info!("🌲 cleanup_orphan_nodes: archived {} orphan nodes with no connections (paso 1.1)", deleted);
            }
            Ok(deleted)
        })
    }

    pub async fn orphan_node_count(&self) -> Result<i64> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes 
                 WHERE id NOT IN (SELECT DISTINCT source FROM edges) 
                   AND id NOT IN (SELECT DISTINCT target FROM edges)
                   AND protected = 0
                   AND lifecycle_state != 'archived'
                   AND type != 'identity' 
                   AND type != 'agent_summary'",
                [],
                |row| row.get(0),
            )?;
            Ok(count)
        })
    }
}

#[cfg(test)]
mod d5009b_tests {
    use crate::memory::silva::SilvaDB;
    use std::time::{Duration, Instant};

    /// D5009b / H-HER-H-01: con la conexión compartida tomada (como la tendría otro task del
    /// arranque), la variante "if_free" debe **contestar ya**, no esperar. Si alguien la
    /// "arregla" volviendo a `blocking_lock()`, este test se cae (timeout de 500 ms).
    // ── U-KERNEL-COLGADO-R2: reintento acotado de sesiones ──
    // MUTACION: forzar el guard del reintento a `false` deja este test en rojo
    // (no habria reintento y devolveria Err con el candado ocupado).
    #[tokio::test(flavor = "multi_thread")]
    async fn el_reintento_de_sesiones_recupera_el_candado_libre() {
        let db = std::sync::Arc::new(SilvaDB::open(":memory:").expect("db en memoria"));
        {
            let c = db.conn.lock().await;
            c.execute_batch(
                "CREATE TABLE mcp_sessions (id TEXT PRIMARY KEY, agent_id TEXT, client_name TEXT,                  last_active_unix INTEGER, tool_count INTEGER, last_intent TEXT, last_guild TEXT, created_unix INTEGER)",
            ).unwrap();
        }
        let candado = std::sync::Arc::clone(&db.conn).lock_owned().await; // lo tiene "otro task"
        let db2 = std::sync::Arc::clone(&db);
        let h = tokio::spawn(async move {
            db2.load_sessions_if_free_with_retry(2, std::time::Duration::from_millis(100)).await
        });
        // t≈120ms: los intentos 1 (t0) y 2 (t100) caen con el candado ocupado;
        // al soltarlo, el intento 3 (t≈200ms) prospera.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        drop(candado);
        let r = h.await.expect("la tarea de restauracion no debe paniquear");
        assert!(r.is_ok(), "el reintento debe prosperar al liberarse el candado: {:?}", r.err());
        assert!(r.unwrap().is_empty(), "base recien creada: sin sesiones");
    }

    #[tokio::test]
    async fn d5009b_no_espera_si_la_conexion_esta_ocupada() {
        let db = std::sync::Arc::new(SilvaDB::open(":memory:").expect("db en memoria"));
        let candado = std::sync::Arc::clone(&db.conn).lock_owned().await; // lo tiene "otro task"
        let t0 = Instant::now();
        let r = tokio::time::timeout(Duration::from_millis(500), db.load_sessions_if_free()).await;
        let ms = t0.elapsed().as_millis();
        drop(candado);
        assert!(
            r.is_ok(),
            "load_sessions_if_free esperó {ms} ms: no puede bloquearse (H-HER-H-01)"
        );
        assert!(
            r.expect("timeout").is_err(),
            "con la conexión ocupada debe devolver error, no una lista vacía silenciosa"
        );
        assert!(ms < 500, "tardó {ms} ms");
    }

    /// Y cuando está libre, carga (vacío en una base recién creada) sin error.
    #[tokio::test]
    async fn d5009b_carga_cuando_esta_libre() {
        let db = SilvaDB::open(":memory:").expect("db en memoria");
        {
            // `SilvaDB::open` no crea la tabla (la crea el inicializador de esquema del kernel),
            // así que la creo aquí con las columnas que lee el SELECT.
            let c = db.conn.lock().await;
            c.execute_batch(
                "CREATE TABLE mcp_sessions (id TEXT PRIMARY KEY, agent_id TEXT, client_name TEXT, \
                 last_active_unix INTEGER, tool_count INTEGER, last_intent TEXT, last_guild TEXT, created_unix INTEGER)",
            )
            .expect("crear mcp_sessions");
        }
        let r = db.load_sessions_if_free().await;
        match r {
            Ok(s) => assert!(s.is_empty(), "una base nueva no tiene sesiones"),
            Err(e) => panic!("con la conexión libre no debe fallar: {e}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recent_activity_lists_agent_actions_and_no_internal_traces() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.record_tool_call("ana", "git_status", "git", true, 1).await.unwrap();
        db.conn_lock()
            .lock()
            .await
            .execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type)
                 VALUES ('n', 'interno', strftime('%s','now'), 'diffuse_heat'),
                        ('n', 'viejo', strftime('%s','now') - 10000, 'recall')",
                [],
            )
            .unwrap();
        // record_tool_call writes on a blocking task and does not wait for it.
        let since = chrono::Utc::now().timestamp() - 7200;
        let mut activity = Vec::new();
        for _ in 0..100 {
            activity = db.recent_agent_activity(since).await.unwrap();
            if !activity.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(activity, vec![("ana".to_string(), "tool_call:git_status".to_string(), 1)]);
    }
}
