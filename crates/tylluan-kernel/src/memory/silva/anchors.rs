use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use tracing::warn;

use super::GraphNode;

impl super::SilvaDB {
    /// Set the shareable flag on a node (used by federation sync).
    pub async fn set_shareable(&self, node_id: &str, shareable: bool) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "UPDATE nodes SET shareable = ?1 WHERE id = ?2",
                params![shareable as i32, node_id],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    // ── Routing Anchors ───────────────────────────────────────────────────────

    /// Store a routing anchor (curated or learned example intent) for a guild.
    /// Anchors live in `router_anchors`, never in memory `nodes`.
    /// ID is deterministic: same guild+intent always maps to the same row.
    ///
    /// `embedding` carries BOTH the vector and the id of the engine that
    /// produced it, so a model change can be detected and re-embedded.
    pub async fn upsert_routing_anchor(
        &self,
        guild: &str,
        intent: &str,
        source: &str, // "seed" | "learned" | "agent"
        embedding: Option<(&[f32], &str)>,
    ) -> Result<()> {
        use sha2::{Sha256, Digest};
        let hash_bytes = Sha256::digest(intent.as_bytes());
        let hash_str: String = hash_bytes[..6].iter().map(|b| format!("{b:02x}")).collect();
        let id = format!("routing_anchor:{guild}:{hash_str}");
        let blob: Option<Vec<u8>> = embedding
            .map(|(emb, _)| emb.iter().flat_map(|v| v.to_le_bytes()).collect());
        let model = embedding.map(|(_, m)| m);
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "INSERT INTO router_anchors (id, guild, intent, source, embedding, model_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET source = excluded.source,
                     embedding = COALESCE(excluded.embedding, router_anchors.embedding),
                     model_id = COALESCE(excluded.model_id, router_anchors.model_id)",
                params![id, guild, intent, source, blob, model],
            )
        })?;
        Ok(())
    }

    /// Pure vector search over the router anchors only.
    /// Returns `(guild_name, best_cosine_score)` sorted descending.
    /// Aggregates by guild — the top score per guild wins.
    pub async fn match_by_anchors(
        &self,
        query_embedding: &[f32],
        top_k: usize,
    ) -> Result<Vec<(String, f32)>> {
        let q_emb = query_embedding.to_vec();
        let results = tokio::task::block_in_place(|| -> rusqlite::Result<Vec<(String, f32)>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT embedding, guild FROM router_anchors WHERE embedding IS NOT NULL"
            )?;
            let mut guild_best: std::collections::HashMap<String, f32> =
                std::collections::HashMap::new();
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
            })?;
            for (blob, guild) in rows.flatten() {
                if blob.is_empty() { continue; }
                let stored: Vec<f32> = blob.chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                if stored.len() != q_emb.len() { continue; }
                let sim = crate::memory::cosine::cosine_similarity(&q_emb, &stored);
                if sim < 0.35 { continue; }
                guild_best.entry(guild)
                    .and_modify(|s| if *s < sim { *s = sim })
                    .or_insert(sim);
            }
            let mut ranked: Vec<(String, f32)> = guild_best.into_iter().collect();
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            ranked.truncate(top_k);
            Ok(ranked)
        })?;
        Ok(results)
    }

    /// Get all routing anchors, optionally filtered by guild.
    pub async fn get_routing_anchors(&self, guild_filter: Option<&str>, limit: usize) -> Result<Vec<GraphNode>> {
        let filter = guild_filter.map(|s| s.to_string());
        tokio::task::block_in_place(move || {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, guild, intent, source, created_at FROM router_anchors
                 WHERE ?1 IS NULL OR guild = ?1 LIMIT ?2"
            )?;
            let nodes = stmt.query_map(params![filter, limit as i64], |row| {
                let guild: String = row.get(1)?;
                let source: String = row.get(3)?;
                let created: String = row.get(4)?;
                Ok(GraphNode {
                    id: row.get(0)?,
                    node_type: "routing_anchor".to_string(),
                    content: row.get(2)?,
                    metadata: serde_json::json!({"guild": guild, "source": source}).to_string(),
                    weight: 1.0,
                    protected: false,
                    conflicted: false,
                    topic_key: None,
                    created_at: Some(created.clone()),
                    updated_at: Some(created),
                    last_touched: Utc::now(),
                    valid_from: None,
                    valid_until: None,
                    shareable: false,
                    content_hash: String::new(),
                    provenance: String::new(),
                })
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(nodes)
        })
    }

    /// Get all shareable local nodes (excludes nodes received from federation to
    /// prevent echo loops, and ASI06-quarantined nodes -- a node the write-gate
    /// judge flagged as suspicious must never propagate to peers, even though it
    /// stays readable locally for manual review).
    pub async fn get_shareable_nodes(&self) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // 4.3: lo marcado privado no sale a ningun par, lo pida quien lo pida.
            Self::ensure_privacy_table(&conn)?;
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, provenance
                 FROM nodes
                 WHERE shareable = 1 AND federation_source IS NULL AND quarantined = 0
                   AND id NOT IN (SELECT node_id FROM node_privacy)"
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(GraphNode {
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
                    valid_from: row.get(10)?,
                    valid_until: row.get(11)?,
                    shareable: row.get::<_, i32>(12)? != 0,
                    content_hash: "".to_string(),
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for node in rows.flatten() {
                results.push(node);
            }
            Ok(results)
        })
    }

    /// Query nodes by federation provenance.
    /// - `source = Some("local")` or `source = None` → nodes with `federation_source IS NULL`
    /// - `source = Some("peer-name")` → nodes received from that specific peer
    pub async fn get_nodes_by_source(&self, source: Option<&str>, limit: usize) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let nodes: Vec<GraphNode> = if source.is_none() || source == Some("local") {
                let mut stmt = conn.prepare(
                    "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, provenance
                     FROM nodes WHERE federation_source IS NULL LIMIT ?1"
                )?;
                stmt.query_map(rusqlite::params![limit as i64], |row| {
                    Ok(GraphNode {
                        id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                        metadata: row.get(3)?, weight: row.get(4)?,
                        protected: row.get::<_, i32>(5)? != 0, conflicted: row.get::<_, i32>(6)? != 0,
                        topic_key: row.get(7)?, created_at: row.get(8)?, updated_at: row.get(9)?,
                        valid_from: row.get(10)?, valid_until: row.get(11)?,
                        shareable: row.get::<_, i32>(12)? != 0,
                        content_hash: "".to_string(),
                        provenance: row.get(13)?,
                        last_touched: Utc::now(),
                    })
                })?.flatten().collect()
            } else {
                // Reached only when source is Some(_) and not "local" (see the if-arm above).
                let peer = source.unwrap_or_default();
                let mut stmt = conn.prepare(
                    "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, provenance
                     FROM nodes WHERE federation_source = ?1 LIMIT ?2"
                )?;
                stmt.query_map(rusqlite::params![peer, limit as i64], |row| {
                    Ok(GraphNode {
                        id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                        metadata: row.get(3)?, weight: row.get(4)?,
                        protected: row.get::<_, i32>(5)? != 0, conflicted: row.get::<_, i32>(6)? != 0,
                        topic_key: row.get(7)?, created_at: row.get(8)?, updated_at: row.get(9)?,
                        valid_from: row.get(10)?, valid_until: row.get(11)?,
                        shareable: row.get::<_, i32>(12)? != 0,
                        content_hash: "".to_string(),
                        provenance: row.get(13)?,
                        last_touched: Utc::now(),
                    })
                })?.flatten().collect()
            };
            Ok(nodes)
        })
    }

    /// Embeds the router anchors that have no vector, or one from another
    /// model. Called at startup once the engine is ready. Returns the count.
    pub async fn reembed_anchors(
        &self,
        engine: &crate::router::embeddings::EmbeddingEngine,
    ) -> Result<usize> {
        let model_id = engine.engine_id();
        let missing: Vec<(String, String)> = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, intent FROM router_anchors
                 WHERE embedding IS NULL OR model_id IS NOT ?1"
            )?;
            let rows = stmt.query_map(params![model_id.as_str()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            Ok::<_, anyhow::Error>(rows.flatten().collect())
        })?;

        let total = missing.len();
        let mut done = 0usize;
        for (id, intent) in missing {
            if let Ok(emb) = tokio::task::block_in_place(|| engine.embed(&intent)) {
                let blob: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
                let saved = tokio::task::block_in_place(|| {
                    self.conn.blocking_lock().execute(
                        "UPDATE router_anchors SET embedding = ?2, model_id = ?3 WHERE id = ?1",
                        params![id, blob, model_id.as_str()],
                    )
                });
                match saved {
                    Ok(_) => done += 1,
                    Err(e) => warn!("Reembed save failed for anchor '{}': {}", id, e),
                }
            }
        }
        if total > 0 {
            tracing::info!("🌱 Anchor reembed: {}/{} embeddings generated", done, total);
        }
        Ok(done)
    }
}

#[cfg(test)]
mod asi06_shareable_tests {
    use super::super::SilvaDB;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_shareable_nodes_excludes_quarantined() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("shareable_ok", "note", "safe content", "{}").await.unwrap();
        db.upsert_node("shareable_quarantined", "note", "flagged content", "{}").await.unwrap();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET shareable = 1 WHERE id IN ('shareable_ok', 'shareable_quarantined')", []).unwrap();
            conn.execute("UPDATE nodes SET quarantined = 1 WHERE id = 'shareable_quarantined'", []).unwrap();
        });

        let shareable = db.get_shareable_nodes().await.unwrap();
        assert!(shareable.iter().any(|n| n.id == "shareable_ok"));
        assert!(
            !shareable.iter().any(|n| n.id == "shareable_quarantined"),
            "a quarantined node must never be shareable to federation peers"
        );
    }

    /// Regression (2026-09-28): anchor embeddings must record the model id
    /// of the engine that produced them — hardcoded names made them
    /// permanently stale to the Agnostic Reindexer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn anchor_embedding_records_caller_model_name() {
        let db = SilvaDB::in_memory().await.unwrap();
        let emb = vec![0.5f32; 1024];
        db.upsert_routing_anchor("bash", "listar archivos del directorio", "agent", Some((&emb, "mxbai-embed-large-v2-onnx")))
            .await
            .unwrap();
        let anchors = db.get_routing_anchors(None, 10).await.unwrap();
        assert!(anchors.iter().any(|a| a.content.contains("listar archivos")), "anchor stored");
        let model: String = tokio::task::block_in_place(|| {
            db.conn.blocking_lock()
                .query_row("SELECT model_id FROM router_anchors", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(model, "mxbai-embed-large-v2-onnx");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_anchor_nodes_are_copied_to_router_anchors() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("silva.db");
        let path = path.to_str().unwrap();
        let db = SilvaDB::open(path).unwrap();
        db.init().await.unwrap();
        db.upsert_node("viejo-1", "routing_anchor", "ver cambios", r#"{"guild":"git","source":"seed"}"#)
            .await
            .unwrap();
        drop(db);
        {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch("DROP TABLE router_anchors; PRAGMA user_version = 33;").unwrap();
        }
        let db = SilvaDB::open(path).unwrap();
        db.init().await.unwrap();
        let anchors = db.get_routing_anchors(Some("git"), 10).await.unwrap();
        assert_eq!(anchors.len(), 1, "the legacy anchor must be copied");
        assert_eq!(anchors[0].content, "ver cambios");
        assert_eq!(db.node_count().await.unwrap(), 1, "the migration deletes nothing");
    }

    /// A database from an earlier release has no `model_id` column (and the
    /// oldest ones no `model_name` either): upgrading must still start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn anchor_migration_runs_on_databases_from_earlier_releases() {
        for drop_columns in [&["model_id"][..], &["model_id", "model_name"][..]] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("silva.db");
            let path = path.to_str().unwrap();
            let db = SilvaDB::open(path).unwrap();
            db.init().await.unwrap();
            db.upsert_node("viejo-1", "routing_anchor", "ver cambios", r#"{"guild":"git"}"#)
                .await
                .unwrap();
            drop(db);
            {
                let conn = rusqlite::Connection::open(path).unwrap();
                conn.execute_batch("DROP TABLE router_anchors; PRAGMA user_version = 33;").unwrap();
                for column in drop_columns {
                    conn.execute_batch(&format!("ALTER TABLE node_embeddings DROP COLUMN {column};"))
                        .unwrap();
                }
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding) VALUES ('viejo-1', X'0000803F')",
                    [],
                )
                .unwrap();
            }
            let db = SilvaDB::open(path).unwrap();
            db.init().await.expect("an old database must upgrade");
            let anchors = db.get_routing_anchors(Some("git"), 10).await.unwrap();
            assert_eq!(anchors.len(), 1, "without {drop_columns:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn anchors_are_not_memory_nodes() {
        let db = SilvaDB::in_memory().await.unwrap();
        let emb = vec![0.5f32; 1024];
        db.upsert_routing_anchor("bash", "listar ficheros", "seed", Some((&emb, "m"))).await.unwrap();
        db.upsert_routing_anchor("git", "ver cambios", "seed", None).await.unwrap();

        assert_eq!(db.node_count().await.unwrap(), 0, "an anchor must not create memory nodes");
        assert_eq!(db.get_routing_anchors(Some("git"), 10).await.unwrap().len(), 1);
        assert_eq!(db.match_by_anchors(&emb, 3).await.unwrap()[0].0, "bash");
    }
}
