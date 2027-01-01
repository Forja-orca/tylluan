use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use std::collections::HashMap;

use super::{ExpectedEmbedding, GraphNode};

/// Peso de vectores y grafo frente al texto en la búsqueda directa. Medido en
/// los bancos de recuerdo: con 1.0 bajan los aciertos; quitándolos se pierden
/// preguntas que el texto solo no halla.
const DIRECT_DENSE_WEIGHT: f32 = 0.5;

/// T1277-D: per-candidate mirror of the `get_stale_embeddings` freshness
/// predicate. A stored row is compatible with THIS process's engine iff its
/// `model_name` matches and its `model_hash` is either unknown (NULL or the
/// `unknown-pre-hash` sentinel — pre-traceability rows, never invalidated just
/// for lacking a fingerprint) or equal to the expected fingerprint. An expected
/// `None` hash accepts any known stored hash (nothing to compare against).
pub(crate) fn embedding_row_matches_engine(
    model_name: &str,
    model_hash: Option<&str>,
    expected: &ExpectedEmbedding,
) -> bool {
    if model_name != expected.model_name {
        return false;
    }
    match model_hash {
        None => true,
        Some(h) if h == super::nodes::MODEL_HASH_UNKNOWN => true,
        Some(_) if expected.model_hash.is_none() => true,
        Some(h) => Some(h) == expected.model_hash.as_deref(),
    }
}

/// ADR-011 §Fase 3: per-recall retrieval-quality features, recorded alongside
/// `rank_position` in `recall_feedback` so the feedback log keeps real
/// signals instead of the constant proxies (0.0 / 0.5) that carried zero
/// variance. `None` = genuinely not computable (e.g. graph skip, or the
/// recall_cache path that never passes through `search_hybrid`) — never a
/// fabricated value.
#[derive(Debug, Clone, Default)]
pub struct SearchMeta {
    /// Raw RRF contribution of the LightRAG local graph traversal (Personalized
    /// PageRank) per node id, BEFORE the entity boost / temporal penalty.
    /// Empty map = graph step skipped (`skip_graph=true`) or no vector seeds.
    pub graph_contrib: HashMap<String, f32>,
}

/// U-KERNEL-COLGADO-R3 (c): contador acumulado de llamadas al LIKE de respaldo
/// truncadas por ventana (visible en el warn! y en metricas futuras).
static LIKE_TRUNCADAS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl super::SilvaDB {
    /// Pure Rust vector cosine similarity search on the graph.
    /// Fast path: HNSW → IVF → linear fallback.
    pub async fn search_vector(&self, query_embedding: &[f32], limit: usize) -> Result<Vec<(GraphNode, f32)>> {
        let mut results = self.search_vector_all(query_embedding, limit).await?;
        self.retain_visible(&mut results, |(n, _)| n.id.as_str()).await;
        Ok(results)
    }

    async fn search_vector_all(&self, query_embedding: &[f32], limit: usize) -> Result<Vec<(GraphNode, f32)>> {
        // Fast path: HNSW if index is built (approximate, best for large datasets)
        let hnsw_result = self.search_vector_hnsw(query_embedding, limit).await;
        if let Ok(ref results) = hnsw_result
            && !results.is_empty() {
                return hnsw_result;
            }
        // Try IVF next (optimized path)
        if let Ok(results) = self.search_vector_ivf(query_embedding, limit).await
            && !results.is_empty() {
                return Ok(results);
            }
        // Fallback to linear search
        self.search_vector_linear(query_embedding, limit).await
    }

    /// T1277-E: fingerprint gate for index-backed candidate sets (HNSW / IVF).
    ///
    /// Neither in-memory index stores engine metadata per node (HNSW keeps
    /// `node_ids + points`, IVF/mmap keeps ids + quantized vectors), so a
    /// candidate's provenance can only come from `node_embeddings`. This
    /// resolves it with ONE bounded query over the candidate ids (top-k, never
    /// a table scan) and returns the ids the gate DROPS, feeding the same three
    /// counters as the linear path.
    ///
    /// Inert (no expected fingerprint declared) => returns empty without
    /// touching the DB at all. Ids with no `node_embeddings` row are never
    /// judged (kept): absence is not evidence of a foreign engine.
    fn fingerprint_dropped_ids(
        &self,
        conn: &rusqlite::Connection,
        ids: &[String],
        expected_bytes: usize,
    ) -> Vec<String> {
        let Some(expected) = self.expected_embedding_snapshot() else {
            return Vec::new();
        };
        if ids.is_empty() {
            return Vec::new();
        }
        let filter = self.fingerprint_filter_enabled();

        // Bounded IN(...) lookup, chunked under SQLite's bound-parameter cap.
        const CHUNK: usize = 400;
        let mut verdicts: HashMap<String, (Option<String>, Option<String>, i64)> = HashMap::new();
        for chunk in ids.chunks(CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT node_id, model_name, model_hash, length(embedding) \
                 FROM node_embeddings WHERE node_id IN ({placeholders})"
            );
            let Ok(mut stmt) = conn.prepare(&sql) else { continue };
            let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1).unwrap_or(None),
                    r.get::<_, Option<String>>(2).unwrap_or(None),
                    r.get::<_, Option<i64>>(3).unwrap_or(None).unwrap_or(-1),
                ))
            }) else {
                continue;
            };
            for row in rows.flatten() {
                verdicts.insert(row.0, (row.1, row.2, row.3));
            }
        }

        let mut dropped = Vec::new();
        for id in ids {
            let Some((model_name, model_hash, bytes)) = verdicts.get(id) else {
                continue;
            };
            // Dimension precedence mirrors the linear path (dim check first).
            if *bytes != expected_bytes as i64 {
                self.fp_would_exclude_dim
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else if !embedding_row_matches_engine(
                model_name.as_deref().unwrap_or(""),
                model_hash.as_deref(),
                &expected,
            ) {
                self.fp_would_exclude_model
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                continue;
            }
            // Observation keeps the candidate; only the flag actually drops it.
            if filter {
                self.fp_excluded
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                dropped.push(id.clone());
            }
        }
        dropped
    }

    /// HNSW approximate nearest neighbor search via instant-distance.
    /// Returns empty results if no HNSW index is loaded or if it returns nothing.
    async fn search_vector_hnsw(&self, query_embedding: &[f32], limit: usize) -> Result<Vec<(GraphNode, f32)>> {
        let hnsw_results = {
            let guard = self.hnsw.read().await;
            let Some(ref state) = *guard else { return Ok(vec![]); };
            let results = crate::memory::silva::hnsw::search_hnsw(state, query_embedding, limit * 3);
            // Collect owned data before guard is dropped
            results.into_iter().map(|(id, dist)| (id.to_string(), dist)).collect::<Vec<_>>()
        };

        if hnsw_results.is_empty() {
            return Ok(vec![]);
        }

        let results: Vec<(GraphNode, f32)> = tokio::task::block_in_place(|| {
            let conn = self.conn_timed();
            // T1277-E: judge the index-backed candidates by provenance. Inert
            // (no declared fingerprint) => no extra query at all.
            let dropped: std::collections::HashSet<String> =
                if self.expected_embedding_snapshot().is_some() {
                    let ids: Vec<String> =
                        hnsw_results.iter().map(|(id, _)| id.clone()).collect();
                    self.fingerprint_dropped_ids(&conn, &ids, query_embedding.len() * 4)
                        .into_iter()
                        .collect()
                } else {
                    std::collections::HashSet::new()
                };
            let mut results = Vec::new();
            for (id, dist) in &hnsw_results {
                if dropped.contains(id) {
                    continue;
                }
                if let Ok(Some(node)) = self.get_node_sync(id, &conn) {
                    let score = 1.0 - dist;
                    results.push((node, score));
                }
            }
            results
        });
        let truncated = results.into_iter().take(limit).collect();
        Ok(truncated)
    }

    /// Linear vector search (fallback when IVF not available)
    /// Protected by circuit breaker — records success/failure for resilience.
    async fn search_vector_linear(&self, query_embedding: &[f32], limit: usize) -> Result<Vec<(GraphNode, f32)>> {
        if self.cb_vector.check("vector_search").open {
            return Err(anyhow::anyhow!("Vector search circuit breaker is open"));
        }

        let expected = self.expected_embedding_snapshot();
        let expected_bytes = query_embedding.len() * 4;
        let result = tokio::task::block_in_place(|| {
            let conn = self.conn_timed();
            // BUSQUEDA-FIX (TL 29-dic): las anclas se excluyen ANTES de la
            // ventana de 5000. node_embeddings no guarda el tipo, asi que se
            // une con nodes; en produccion 2000 routing_anchor_archived
            // re-embebidos ocupaban los 5000 vectores mas recientes (+71
            // routing_anchor activas) y consumian puestos del recall.
            // IVF-DIMS3 (MEDIO 3): el filtro de dimension va EN EL SQL (LENGTH), antes
            // del LIMIT 5000: con la ventana antes del filtro, los vectores del modelo
            // nuevo podian quedar fuera de los 5000 mas recientes.
            let mut stmt = conn.prepare(
                "SELECT ne.node_id, ne.embedding, ne.model_name, ne.model_hash FROM node_embeddings ne \
                 JOIN nodes n ON n.id = ne.node_id \
                 WHERE n.type NOT IN ('routing_anchor', 'routing_anchor_archived') \
                 AND LENGTH(ne.embedding) = ?1 \
                 ORDER BY ne.rowid DESC LIMIT 5000"
            )?;

            let q_norm_sq: f32 = query_embedding.iter().map(|&v| v * v).sum();
            if q_norm_sq == 0.0 {
                return Ok(vec![]);
            }
            let q_norm = q_norm_sq.sqrt();

            let mut scored: Vec<(String, f32)> = Vec::new();

            let mut rows = stmt.query(rusqlite::params![expected_bytes as i64])?;
            while let Some(row) = rows.next()? {
                let blob: &[u8] = match row.get_ref(1) {
                    Ok(rusqlite::types::ValueRef::Blob(b)) => b,
                    _ => continue,
                };
                if blob.len() != expected_bytes {
                    // T1277-D: this drop was silent until now — the only way
                    // to see how many rows carry a foreign dimension. Counted
                    // only when the gate is declared, so "no expected
                    // fingerprint" stays a fully inert no-op.
                    if expected.is_some() {
                        self.fp_would_exclude_dim
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    continue;
                }

                // T1277-D observation gate: a row embedded by a different
                // engine is not comparable with this query vector. Default
                // (flag OFF) counts it and lets it through — no ranking change.
                if let Some(expected) = &expected {
                    let row_model: Option<String> = row.get(2).ok().flatten();
                    let row_hash: Option<String> = row.get(3).ok().flatten();
                    if !embedding_row_matches_engine(
                        row_model.as_deref().unwrap_or(""),
                        row_hash.as_deref(),
                        expected,
                    ) {
                        self.fp_would_exclude_model
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if self.fingerprint_filter_enabled() {
                            self.fp_excluded
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            continue;
                        }
                    }
                }

                // Single-pass dot product + stored norm without allocating Vec<f32>
                let mut dot: f32 = 0.0;
                let mut stored_norm_sq: f32 = 0.0;
                for (chunk, &q) in blob.chunks_exact(4).zip(query_embedding.iter()) {
                    let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    dot += s * q;
                    stored_norm_sq += s * s;
                }

                if stored_norm_sq == 0.0 {
                    continue;
                }

                let sim = dot / (q_norm * stored_norm_sq.sqrt());
                if sim > 0.05 {
                    // Only allocate String if candidate exceeds threshold
                    let id: String = row.get(0)?;
                    scored.push((id, sim));
                }
            }

            // Sort by similarity descending
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            scored.truncate(limit);

            let mut results = Vec::new();
            for (id, score) in scored {
                if let Ok(Some(node)) = self.get_node_sync(&id, &conn) {
                    results.push((node, score));
                }
            }

            Ok(results)
        });

        match &result {
            Ok(_) => self.cb_vector.record_success("vector_search"),
            Err(_) => self.cb_vector.record_error("vector_search"),
        }
        result
    }

    /// Optimized IVF (Inverted File Index) search using the in-memory mmap store.
    /// Protected by circuit breaker — falls back to linear search on open, and
    /// records success/failure to prevent cascading ONNX/search failures.
    pub async fn search_vector_ivf(&self, query_embedding: &[f32], limit: usize) -> Result<Vec<(GraphNode, f32)>> {
        if self.cb_vector.check("vector_search").open {
            return Err(anyhow::anyhow!("Vector search circuit breaker is open"));
        }

        // Fast path: use in-memory mmap store + IVF searcher
        // Scoped block ensures RwLockReadGuards are dropped before any .await
        let scored_opt: Option<Vec<(String, f32)>> = {
            // Category (b): recover a poisoned read lock so one failed writer
            // does not turn every subsequent recall into a process panic.
            let ivf_searcher = self.ivf_searcher.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mmap_store = self.mmap_store.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            match (&*ivf_searcher, &*mmap_store) {
                // IVF-DIMS2 (ALTO 1): si la consulta trae otra dimension que el almacen
                // (modelo cambiado y aun sin rebuild), cosine_query devuelve None para todos
                // los candidatos, scored queda vacio y la funcion respondia Ok(vacio) sin
                // respaldo. Con dimension de consulta distinta, ni intentarlo: None -> cae
                // a la busqueda lineal (~194), que compara la dimension del blob y encuentra
                // los nodos ya re-embedidos al modelo nuevo.
                (Some(searcher), Some(store)) if store.dim() as usize == query_embedding.len() => {
                    let nprobe = 20.min(store.centroids().len());
                    let nearest = searcher.find_nearest_centroids(query_embedding, nprobe);

                    let mut candidate_idxs: Vec<u32> = Vec::new();
                    for centroid_idx in &nearest {
                        if let Some(list) = searcher.inverted_lists().get(*centroid_idx) {
                            candidate_idxs.extend(list);
                        }
                    }

                    // Query norm computed ONCE per query (Frente 2 P2 fix):
                    // the old path materialized a dequantized Vec per
                    // candidate AND recomputed both norms per candidate
                    // (3 ndarray passes) — the fused single-pass
                    // store.cosine_query keeps the exact ranking (measured
                    // 0/400 R@10 mismatches) at ~1.73x on the IVF path.
                    let query_norm = (query_embedding.iter().map(|v| v * v).sum::<f32>()).sqrt();
                    let mut scored_idxs: Vec<(u32, f32)> = Vec::with_capacity(candidate_idxs.len());
                    for &idx in &candidate_idxs {
                        if let Some(sim) = store.cosine_query(idx, query_embedding, query_norm) {
                            scored_idxs.push((idx, sim));
                        }
                    }
                    scored_idxs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                    scored_idxs.truncate(limit);

                    let scored: Vec<(String, f32)> = scored_idxs
                        .into_iter()
                        .filter_map(|(idx, sim)| {
                            store.index_to_node(idx).map(|nid| (nid.to_string(), sim))
                        })
                        .collect();
                    Some(scored)
                }
                (Some(_), Some(store)) => {
                    // IVF-DIMS2 (ALTO 1): almacen con dimension vieja -> respaldo lineal.
                    tracing::info!(
                        "IVF: consulta {}d != almacen {}d (modelo cambiado); respaldo lineal",
                        query_embedding.len(),
                        store.dim() as usize
                    );
                    None
                }
                _ => None,
            }
        };

        if let Some(scored) = scored_opt {
            let result: std::result::Result<Vec<(GraphNode, f32)>, anyhow::Error> = tokio::task::block_in_place(|| {
                let conn = self.conn_timed();
                // T1277-E: same provenance gate as HNSW — the IVF index stores
                // no engine metadata either. Inert => no extra query.
                let dropped: std::collections::HashSet<String> =
                    if self.expected_embedding_snapshot().is_some() {
                        let ids: Vec<String> = scored.iter().map(|(id, _)| id.clone()).collect();
                        self.fingerprint_dropped_ids(&conn, &ids, query_embedding.len() * 4)
                            .into_iter()
                            .collect()
                    } else {
                        std::collections::HashSet::new()
                    };

                let mut results = Vec::new();
                for (id, score) in scored {
                    if dropped.contains(&id) {
                        continue;
                    }
                    if let Ok(Some(node)) = self.get_node_sync(&id, &conn) {
                        results.push((node, score));
                    }
                }
                Ok(results)
            });

            match &result {
                Ok(_) => self.cb_vector.record_success("vector_search"),
                Err(_) => self.cb_vector.record_error("vector_search"),
            }
            return result;
        }

        // Fallback: linear search (no IVF store loaded)
        self.search_vector_linear(query_embedding, limit).await
    }

    /// Hybrid search for SilvaDB: Semantic (vector) + Weight-Ranked (topic/text) + Graph-Traversal (LightRAG).
    /// When `skip_graph` is true, the LightRAG local graph traversal (Personalized PageRank) is skipped entirely.
    pub async fn search_hybrid(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        type_filter: Option<&str>,
        skip_graph: bool,
    ) -> Result<Vec<(GraphNode, f32)>> {
        self.search_hybrid_detailed(query, query_embedding, limit, type_filter, skip_graph)
            .await
            .map(|(results, _meta)| results)
    }

    /// Same fusion as `search_hybrid` plus the [`SearchMeta`]
    /// telemetry (per-node graph contribution). Signature-stable variant: the
    /// ~14 existing `search_hybrid` call sites stay untouched; only the recall
    /// path consumes the extra features (ADR-011 §Fase 3).
    pub async fn search_hybrid_detailed(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        type_filter: Option<&str>,
        skip_graph: bool,
    ) -> Result<(Vec<(GraphNode, f32)>, SearchMeta)> {
        self.search_hybrid_weighted(query, query_embedding, limit, type_filter, skip_graph, 1.0).await
    }

    /// La fusión de `search_hybrid_detailed` con el peso de vectores y grafo
    /// frente al texto (1.0 = todos igual).
    #[allow(clippy::too_many_arguments)]
    async fn search_hybrid_weighted(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        type_filter: Option<&str>,
        skip_graph: bool,
        dense_weight: f32,
    ) -> Result<(Vec<(GraphNode, f32)>, SearchMeta)> {
        const K: f32 = 60.0;
        let mut rrf_scores: HashMap<String, (GraphNode, f32)> = HashMap::new();
        // Always-on in the detailed variant (its whole point is the telemetry);
        // the plain `search_hybrid` wrapper discards it. Inlining this fn for
        // the plain path would hard-code None here and keep the hot path at
        // zero allocation for the telemetry map.
        let mut graph_meta: Option<SearchMeta> = Some(SearchMeta::default());

        let mut vector_results = Vec::new();
        if let Some(emb) = query_embedding {
            // Embedding caching lives at the callers (api_memory, think,
            // autolink...) via query_embed_cache.get_or_embed BEFORE embed() —
            // a post-hoc cache here can't skip the ONNX cost (see ff205b1
            // history). search_hybrid just consumes the passed embedding.
            vector_results = self.search_vector_ivf(emb, limit).await.unwrap_or_default();
            for (rank, (node, _score)) in vector_results.iter().enumerate() {
                let rrf = dense_weight / (K + rank as f32 + 1.0);
                rrf_scores.entry(node.id.clone())
                    .and_modify(|e| e.1 += rrf)
                    .or_insert((node.clone(), rrf));
            }
        }

        // LightRAG local graph query: use vector search results as seeds for Personalized PageRank local traversal
        if !skip_graph && !vector_results.is_empty() {
            let seed_ids: Vec<String> = vector_results.iter().map(|(node, _)| node.id.clone()).collect();
            if let Ok(graph_results) = self.local_query_graph(&seed_ids, limit).await {
                for (rank, (node, _score)) in graph_results.into_iter().enumerate() {
                    let rrf = dense_weight / (K + rank as f32 + 1.0);
                    // ADR-011 §Fase 3: record the graph's own contribution so
                    // recall_feedback can store score_graph per row. Additive
                    // telemetry — the fusion below is untouched.
                    if let Some(meta) = graph_meta.as_mut() {
                        meta.graph_contrib.entry(node.id.clone())
                            .and_modify(|v| *v += rrf)
                            .or_insert(rrf);
                    }
                    rrf_scores.entry(node.id.clone())
                        .and_modify(|e| e.1 += rrf)
                        .or_insert((node, rrf));
                }
            }
        }

        let text_results = self.search(query, limit, None).await.unwrap_or_default();
        for (rank, node) in text_results.into_iter().enumerate() {
            let rrf = 1.0 / (K + rank as f32 + 1.0);
            rrf_scores.entry(node.id.clone())
                .and_modify(|e| e.1 += rrf)
                .or_insert((node, rrf));
        }

        // Learned-sparse source (BGE-M3 sparse head, opt-in via hybrid_sparse_enabled).
        // Works even without a query embedding (text-only mode) since it needs only
        // the raw query. Nodes with no stored sparse vector are simply absent —
        // graceful degradation to the pre-existing 3-source fusion.
        if let Some(sparse_engine) = self.sparse_engine_ref()
            && let Ok(qsv) = tokio::task::block_in_place(|| sparse_engine.embed(query))
            && let Ok(sparse_results) = self.search_sparse_candidates(&qsv, limit).await
        {
            for (rank, node) in sparse_results.into_iter().enumerate() {
                let rrf = 1.0 / (K + rank as f32 + 1.0);
                rrf_scores.entry(node.id.clone())
                    .and_modify(|e| e.1 += rrf)
                    .or_insert((node, rrf));
            }
        }

        // Entity boost: entity/concept nodes get +25% score (more relevant for knowledge graph)
        for entry in rrf_scores.values_mut() {
            let nt = entry.0.node_type.to_lowercase();
            if nt == "entity" || nt == "concept" || nt.starts_with("entity_") {
                entry.1 *= 1.25;
            }
        }

        // Temporal validity penalty: expired nodes lose 90% of their score
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        for entry in rrf_scores.values_mut() {
            if let Some(until) = entry.0.valid_until
                && until < now { entry.1 *= 0.1; }
        }

        let mut final_results: Vec<(GraphNode, f32)> = rrf_scores.into_values().collect();

        // ASI06: exclude quarantined nodes from recall. Filtered here (post-fusion,
        // single query) rather than in each of the 4 upstream sources (vector/graph/
        // BM25-LIKE/sparse) -- one choke point, can't be missed by adding a 5th
        // source later. Quarantined content stays in SilvaDB for manual review, it
        // just never surfaces through tylluan_recall.
        if !final_results.is_empty() {
            let quarantined_ids = self.quarantined_ids_among(
                &final_results.iter().map(|(n, _)| n.id.clone()).collect::<Vec<_>>()
            ).await.unwrap_or_default();
            if !quarantined_ids.is_empty() {
                final_results.retain(|(node, _)| !quarantined_ids.contains(&node.id));
            }
        }

        // BUSQUEDA-FIX (TL 29-dic): las anclas de enrutamiento no son recuerdo.
        // Capa 1 (la que carga): exclusion ANTES del corte por limite de cada
        // fuente -- en el SQL de `search_impl` (ramas FTS y LIKE, sin tipos;
        // ahi las anclas consumian 107 de 300 puestos en el top-5 medido,
        // DOLOR-BUSQUEDA-tl/INFORME.md), en el SQL de `search_vector_linear`
        // (ventana de 5000), al construir el indice IVF (el almacen no lleva
        // anclas) y en el SQL de la fuente sparse (ventana de 20000). Capa 2
        // (esta, red de seguridad): aqui se descartan tambien la fuente graph
        // y cualquier ancla de un almacen IVF viejo que aun lleve anclas, antes
        // de ordenar y cortar por limite. Se cubren AMBOS tipos:
        // `routing_anchor` y `routing_anchor_archived` (3.154 archivadas en
        // produccion, verificadas en silva.db). Los lectores dedicados
        // (`match_by_anchors`, `get_routing_anchors`) y las busquedas con tipos
        // explicitos no cambian.
        final_results.retain(|(node, _)| {
            let t = node.node_type.to_lowercase();
            t != "routing_anchor" && t != "routing_anchor_archived"
        });

        // 4.3: lo privado de otro agente, fuera antes de cortar por limite.
        self.retain_visible(&mut final_results, |(n, _)| n.id.as_str()).await;

        // Apply post-RRF type filter if provided
        if let Some(filter) = type_filter {
            final_results.retain(|(node, _)| node.node_type.to_lowercase() == filter.to_lowercase());
        }

        final_results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        final_results.truncate(limit);

        let meta = graph_meta.unwrap_or_default();
        Ok((final_results, meta))
    }

    /// BUSQUEDA-FIX (TL 29-dic): busqueda hibrida para la API de memoria con
    /// politica de nodos activos: sobre-muestreo x3, filtro lifecycle ANTES del
    /// corte por limite, corte. Vive aqui (no en el handler) para que el test
    /// de la secuencia ejecute el mismo codigo que llama
    /// `memory_search_handler`: mutar el filtro dentro de este metodo hace
    /// fallar el test.
    pub async fn search_hybrid_active(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
    ) -> Result<Vec<(GraphNode, f32)>> {
        self.search_hybrid_active_for(query, query_embedding, limit, |_| true).await
    }

    /// Como [`Self::search_hybrid_active`], con el filtro de ámbito del
    /// llamante: archivados y ajenos salen ANTES del corte por `limit`.
    pub async fn search_hybrid_active_for(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        visible: impl Fn(Option<&str>) -> bool + Send,
    ) -> Result<Vec<(GraphNode, f32)>> {
        let source_limit = limit.saturating_mul(3).max(limit);
        let mut results = self
            .search_hybrid_weighted(query, query_embedding, source_limit, None, false, DIRECT_DENSE_WEIGHT)
            .await
            .map(|(results, _meta)| results)
            .unwrap_or_default();
        let ids: Vec<String> = results.iter().map(|(n, _)| n.id.clone()).collect();
        let archived = self.archived_lifecycle_ids_among(&ids).await.unwrap_or_default();
        let scopes = self.node_owner_scopes(&ids).await;
        results.retain(|(n, _)| {
            !archived.contains(&n.id) && visible(scopes.get(&n.id).and_then(|s| s.as_deref()))
        });
        results.truncate(limit);
        Ok(results)
    }

    /// Agent-facing hybrid recall with an explicit archived-node policy.
    /// The existing internal search remains unchanged; this choke point applies
    /// the lifecycle filter after all retrieval sources have been fused.
    pub async fn search_hybrid_for_recall(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        type_filter: Option<&str>,
        skip_graph: bool,
        include_archived: bool,
    ) -> Result<Vec<(GraphNode, f32)>> {
        self.search_hybrid_for_recall_detailed(query, query_embedding, limit, type_filter, skip_graph, include_archived)
            .await
            .map(|(results, _meta)| results)
    }

    /// Same recall policy as `search_hybrid_for_recall` plus the
    /// [`SearchMeta`] telemetry (per-node LightRAG graph contribution) so the
    /// ADR-011 Signal Loop can persist real per-row features. Signature-stable
    /// variant: the existing `search_hybrid_for_recall` call sites stay
    /// untouched.
    pub async fn search_hybrid_for_recall_detailed(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        type_filter: Option<&str>,
        skip_graph: bool,
        include_archived: bool,
    ) -> Result<(Vec<(GraphNode, f32)>, SearchMeta)> {
        let source_limit = if include_archived {
            limit
        } else {
            limit.saturating_mul(3).max(limit)
        };
        let (mut results, meta) = self
            .search_hybrid_detailed(query, query_embedding, source_limit, type_filter, skip_graph)
            .await?;
        if !include_archived {
            let archived_ids = self
                .archived_lifecycle_ids_among(
                    &results.iter().map(|(node, _)| node.id.clone()).collect::<Vec<_>>(),
                )
                .await
                .unwrap_or_default();
            results.retain(|(node, _)| !archived_ids.contains(&node.id));
        }
        results.truncate(limit);
        // Honest abstention (opt-in): if the floor is set and even the top
        // fused score is below it, return "no sufficiently relevant memory"
        // instead of forcing noise through as memory. Logged with its own
        // reason so negative memory distinguishes empty from weak — guarded
        // below so the generic 'empty' insert doesn't also fire and blur
        // that distinction.
        let mut abstained = false;
        if !results.is_empty() {
            let floor = self.abstain_floor_x1000.load(std::sync::atomic::Ordering::Relaxed);
            if floor > 0 {
                let top = results[0].1;
                if (top as f64) < (floor as f64 / 1000.0) {
                    use std::collections::hash_map::DefaultHasher;
                    use std::hash::{Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    query.hash(&mut h);
                    let qhash = format!("{:016x}", h.finish());
                    let _ = tokio::task::block_in_place(|| {
                        let conn = self.conn_timed();
                        conn.execute(
                            "INSERT INTO recall_misses (ts, query_hash, reason) VALUES (?1, ?2, 'below_relevance_floor')",
                            params![std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs() as i64, qhash],
                        )
                    });
                    tracing::info!(gen_ai.operation.name = "retrieval",
                        "recall: honest abstention — top fused score {top:.4} below floor {:.3}", floor as f64 / 1000.0);
                    results.clear();
                    abstained = true;
                }
            }
        }
        // Memoria negativa: record that this query found nothing. Hash only —
        // raw queries may carry personal data (soberanía). This is the seed of
        // "what was searched and not found" so learning isn't biased toward
        // what survived the pipeline. Skipped when abstention already logged
        // its own more specific reason above, so one recall never writes two
        // recall_misses rows with contradictory reasons.
        if results.is_empty() && !abstained {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            query.hash(&mut h);
            let qhash = format!("{:016x}", h.finish());
            let _ = tokio::task::block_in_place(|| {
                let conn = self.conn_timed();
                conn.execute(
                    "INSERT INTO recall_misses (ts, query_hash, reason) VALUES (?1, ?2, 'empty')",
                    params![std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64, qhash],
                )
            });
        }
        Ok((results, meta))
    }

    /// Stage-1 body shared by the cascade and the diagnostic probe: fuse
    /// FTS5 + learned-sparse lexically with per-source bits (1=fts, 2=sparse,
    /// 3=both), sorted by fused score desc, truncated to 2×limit.
    async fn lexical_stage1_fuse(
        &self,
        query: &str,
        qsv: Option<&crate::router::embeddings::SparseVec>,
        limit: usize,
    ) -> Result<Vec<(GraphNode, f32, u8)>> {
        const K: f32 = 60.0;
        let mut fused: HashMap<String, (GraphNode, f32, u8)> = HashMap::new();

        let text_results = self.search(query, limit * 2, None).await.unwrap_or_default();
        for (rank, node) in text_results.into_iter().enumerate() {
            let rrf = 1.0 / (K + rank as f32 + 1.0);
            fused.entry(node.id.clone())
                .and_modify(|e| { e.1 += rrf; })
                .or_insert((node.clone(), rrf, 1));
        }
        if let Some(qsv) = qsv
            && let Ok(sparse_nodes) = self.search_sparse_candidates(qsv, limit * 2).await
        {
            for (rank, node) in sparse_nodes.into_iter().enumerate() {
                let rrf = 1.0 / (K + rank as f32 + 1.0);
                fused.entry(node.id.clone())
                    .and_modify(|e| {
                        e.1 += rrf;
                        e.2 |= 2;
                    })
                    .or_insert((node.clone(), rrf, 2));
            }
        }

        let mut v: Vec<(String, (GraphNode, f32, u8))> = fused.into_iter().collect();
        v.sort_by(|a, b| b.1 .1.partial_cmp(&a.1 .1).unwrap_or(std::cmp::Ordering::Equal));
        v.truncate(limit * 2);
        Ok(v.into_iter().map(|(_, t)| t).collect())
    }

    /// Diagnostic probe for benchmarks/ops: what would stage 1 see for this
    /// query right now? Returns (agreement, lexical_total, fts_only,
    /// sparse_only). Cheap (no dense embed).
    pub async fn cascade_stage1_stats(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<(usize, usize, usize, usize)> {
        let qsv = self.sparse_engine_ref().and_then(|e| e.embed(query).ok());
        let lexical = self.lexical_stage1_fuse(query, qsv.as_ref(), limit).await?;
        let agreement = lexical.iter().filter(|(_, _, s)| *s == 3).count();
        let fts_only = lexical.iter().filter(|(_, _, s)| *s == 1).count();
        let sparse_only = lexical.iter().filter(|(_, _, s)| *s == 2).count();
        Ok((agreement, lexical.len(), fts_only, sparse_only))
    }

    /// Two-stage retrieval cascade (arXiv:2404.13357 Two-Step SPLADE pattern),
    /// opt-in via `[silva] cascade_enabled`.
    ///
    /// Stage 1 (cheap): FTS5 + learned-sparse lexical fusion. If enough results
    /// are backed by BOTH independent lexical signals (`cascade_gate`), return
    /// them WITHOUT paying the dense query embed (2-8s CPU per query).
    /// Stage 2 (full): embed via the installed dense engine (query_embed_cache-
    /// backed) and run the standard 4-source `search_hybrid_for_recall`.
    ///
    /// Returns (results, Option<embedding>) — callers forward the embedding to
    /// downstream consumers (CoherenceGate) so a stage-2 hit keeps full parity.
    /// A stage-1 hit returns None there; that matches BM25-only-mode behavior.
    ///
    /// Degraded mode: cascade enabled but dense engine never installed → warn +
    /// lexical-only results (resilient; visible in logs, opt-in feature).
    pub async fn search_recall_cascade(
        &self,
        query: &str,
        limit: usize,
        type_filter: Option<&str>,
        include_archived: bool,
    ) -> Result<(Vec<(GraphNode, f32)>, Option<Vec<f32>>)> {
        // Stage 1: sparse-embed the query when possible; FTS5 always available.
        let qsv = match self.sparse_engine_ref() {
            Some(engine) => tokio::task::block_in_place(|| engine.embed(query)).ok(),
            None => None,
        };
        self.search_recall_cascade_inner(query, qsv.as_ref(), limit, type_filter, include_archived)
            .await
    }

    /// Cascade body with injectable query-sparse-vector (testability without
    /// downloading ONNX models). Production entry is `search_recall_cascade`.
    pub(crate) async fn search_recall_cascade_inner(
        &self,
        query: &str,
        qsv: Option<&crate::router::embeddings::SparseVec>,
        limit: usize,
        type_filter: Option<&str>,
        include_archived: bool,
    ) -> Result<(Vec<(GraphNode, f32)>, Option<Vec<f32>>)> {
        // ── Stage 1: lexical-only fusion with per-source agreement tracking ──
        let lexical = self.lexical_stage1_fuse(query, qsv, limit).await?;

        let agreement = lexical.iter().filter(|(_, _, src)| *src == 3).count();
        if cascade_gate(agreement, lexical.len(), limit) {
            let mut results: Vec<(GraphNode, f32)> =
                lexical.into_iter().map(|(n, s, _)| (n, s)).collect();
            self.apply_recall_filters(&mut results, type_filter, include_archived).await?;
            results.truncate(limit);
            tracing::info!(
                gen_ai.operation.name = "retrieval",
                "cascade: stage-1 hit (agreement={agreement}, total={}) — dense embed skipped", results.len()
            );
            return Ok((results, None));
        }

        // ── Stage 2: full fusion with a freshly-obtained dense embedding ──
        let Some(engine) = self.dense_engine_ref() else {
            tracing::warn!("cascade enabled but no dense engine installed — degrading to lexical-only results");
            let mut results: Vec<(GraphNode, f32)> =
                lexical.into_iter().map(|(n, s, _)| (n, s)).collect();
            self.apply_recall_filters(&mut results, type_filter, include_archived).await?;
            results.truncate(limit);
            return Ok((results, None));
        };
        let emb = self.query_embed_cache.get_or_embed(query, |q| engine.embed_query_coalesced(q))?;
        let results = self
            .search_hybrid_for_recall(query, Some(&emb), limit, type_filter, false, include_archived)
            .await?;
        tracing::info!(gen_ai.operation.name = "retrieval", "cascade: stage-2 full fusion (agreement={agreement})");
        Ok((results, Some(emb)))
    }

    /// Shared post-fusion filters for the cascade paths (quarantine ASI06 +
    /// lifecycle archived + optional type filter) — same policy as the
    /// standard recall path.
    async fn apply_recall_filters(
        &self,
        results: &mut Vec<(GraphNode, f32)>,
        type_filter: Option<&str>,
        include_archived: bool,
    ) -> Result<()> {
        if !results.is_empty() {
            let quarantined_ids = self.quarantined_ids_among(
                &results.iter().map(|(n, _)| n.id.clone()).collect::<Vec<_>>()
            ).await.unwrap_or_default();
            if !quarantined_ids.is_empty() {
                results.retain(|(node, _)| !quarantined_ids.contains(&node.id));
            }
        }
        self.retain_visible(results, |(n, _)| n.id.as_str()).await;
        if !include_archived {
            let archived_ids = self.archived_lifecycle_ids_among(
                &results.iter().map(|(n, _)| n.id.clone()).collect::<Vec<_>>()
            ).await.unwrap_or_default();
            results.retain(|(node, _)| !archived_ids.contains(&node.id));
        }
        if let Some(filter) = type_filter {
            results.retain(|(node, _)| node.node_type.to_lowercase() == filter.to_lowercase());
        }
        Ok(())
    }

    /// RRF + cross-encoder reranking. Fetches limit*4 candidates via RRF then reorders
    /// with BGE cross-encoder for higher precision. Falls back to RRF order on reranker error.
    pub async fn search_hybrid_reranked(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
        reranker: &crate::router::embeddings::RerankEngine,
        skip_graph: bool,
    ) -> Result<Vec<(GraphNode, f32)>> {
        let candidates = self.search_hybrid(query, query_embedding, (limit * 4).min(20), None, skip_graph).await?;
        if candidates.is_empty() { return Ok(candidates); }
        let docs: Vec<&str> = candidates.iter().map(|(n, _)| n.content.as_str()).collect();
        let ranked = tokio::task::block_in_place(|| reranker.rerank(query, &docs)).unwrap_or_else(|_| {
            (0..candidates.len()).map(|i| (i, 0.0f32)).collect()
        });
        Ok(ranked.into_iter()
            .take(limit)
            .filter_map(|(idx, score)| candidates.get(idx).map(|(n, _)| (n.clone(), score)))
            .collect())
    }

    /// Rank nodes by learned-sparse lexical match against the query vector.
    /// Single JOINed query (no N+1); dot product over shared indices; returns
    /// only nodes with a positive score, best first. Lifecycle/quarantine
    /// filtering stays post-fusion in search_hybrid (same as the other sources).
    /// BUSQUEDA-FIX (TL 29-dic): los tipos de ancla se excluyen AQUI, antes de
    /// la ventana de 20000 — la fuente sparse no debe consumar puestos del
    /// limite (mismo criterio que la via lineal).
    pub(crate) async fn search_sparse_candidates(
        &self,
        query: &crate::router::embeddings::SparseVec,
        limit: usize,
    ) -> Result<Vec<GraphNode>> {
        use crate::router::embeddings::SparseVec;
        let mut scored: Vec<(GraphNode, f32)> = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT n.id, n.type, n.content, n.metadata, n.weight, n.protected, n.conflicted,
                        n.topic_key, n.created_at, n.updated_at, n.valid_from, n.valid_until,
                        n.shareable, n.content_hash, n.provenance,
                        s.indices, s.vals
                 FROM node_sparse_embeddings s
                 JOIN nodes n ON n.id = s.node_id
                 WHERE n.weight > 0.005
                   AND n.type NOT IN ('routing_anchor', 'routing_anchor_archived')
                 LIMIT 20000"
            )?;
            let mapped = stmt.query_map([], |row| {
                let node = Self::map_node_row(row)?;
                let ib: Vec<u8> = row.get(15)?;
                let vb: Vec<u8> = row.get(16)?;
                Ok((node, ib, vb))
            })?;
            let mut out: Vec<(GraphNode, f32)> = Vec::new();
            for r in mapped {
                let (node, ib, vb) = r?;
                let Ok(sv) = SparseVec::from_bytes(&ib, &vb) else { continue };
                let score = query.dot(&sv);
                if score > 0.0 {
                    out.push((node, score));
                }
            }
            Ok::<_, anyhow::Error>(out)
        })?;
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        Ok(scored.into_iter().map(|(n, _)| n).collect())
    }

    fn map_node_row(row: &rusqlite::Row) -> rusqlite::Result<GraphNode> {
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
            provenance: row.get::<_, String>(13).unwrap_or_default(),
            content_hash: "".to_string(),
            last_touched: Utc::now(),
        })
    }

    /// FTS5 query sanitizer. Non-alphanumeric characters become SPACES — never
    /// deleted — so hyphenated terms split into their real tokens
    /// (`portability-roundtrip-marker` → "portability" OR "roundtrip" OR
    /// "marker"). Deleting them glued words into single tokens that matched
    /// nothing in the document side of the FTS index (unicode61 splits on the
    /// same punctuation), silently zeroing the silva leg of recall for any
    /// hyphenated query — masked for months by HybridMemory's dual-write, whose
    /// sanitizer already mapped punctuation to spaces. Exposed as a CI failure
    /// ("Portability round-trip") once F1 closed the dual-write.
/// U-KERNEL-COLGADO-R3 (c, lote 51): ventana por rowid para el LIKE de respaldo
/// de search. El barrido '%q%' completo sobre la base grande tardo 2,8-3,1 s por
/// llamada reteniendo el candado unico (medido por el TL, 25/25 muestras en
/// sqlite3_step); acotado a las primeras WINDOW_ROWS filas el barrido es bounded.
/// Valor decision propia de deep2 (el TL propuso ventana por rowid sin fijar cifra).
pub const LIKE_FALLBACK_WINDOW_ROWS: usize = 8000;

    /// U-KERNEL-COLGADO-R3 (TL, 15-dic, medido en el A/B aislado): tope de la
    /// CONSULTA de `search`. retrolink_orphans, auto_link_similar y search_hybrid
    /// pasan el CONTENIDO COMPLETO de un nodo como consulta; en silva.db hay
    /// sintesis de 18,7 MB (2,9 M de palabras) y la consulta FTS5 con tantos
    /// terminos no termina (1000 terminos = 1,4 s). Con estos topes cualquier
    /// llamador queda acotado en milisegundos.
    pub const QUERY_MAX_CHARS: usize = 512;
    /// D5: 32 → 64 porque una racha CJK emite unigramas+bigramas (~2
    /// términos por carácter); 64 términos sigue muy por debajo del
    /// coste medido de 1000 (1,4 s).
    pub const QUERY_MAX_TERMS: usize = 64;
    /// Una busqueda que tarda mas de esto deja un warn! con el comienzo de la
    /// consulta: el QUIEN del proximo cuelgue.
    pub const SEARCH_SLOW_WARN_MS: u128 = 1000;

    fn sanitize_fts_query(query: &str) -> String {
        // D5: mismos tokens que el índice pre-tokenizado (CJK bigramas,
        // hindi entero, árabe sin harakat). Para ES/EN produce los mismos
        // términos que el sanitizador anterior (guiones/puntuación separan,
        // nunca pegan: ver regresión "Portability round-trip" abajo).
        let acotada: String = query.chars().take(Self::QUERY_MAX_CHARS).collect();
        let terms: Vec<String> = tylluan_common::text_tokenizer::tokenize(&acotada)
            .into_iter()
            .take(Self::QUERY_MAX_TERMS)
            .collect();
        // Cierre 2.1: todo en OR sin vacías ES/EN y sin repetidas (ver
        // fts_match_query_terms); BM25 ordena.
        tylluan_common::text_tokenizer::fts_match_query_terms(&terms)
    }

    pub async fn search(
        &self,
        query: &str,
        max_results: usize,
        types: Option<&[&str]>,
    ) -> Result<Vec<GraphNode>> {
        let t0 = std::time::Instant::now();
        let mut r = self.search_impl(query, max_results, types, Self::LIKE_FALLBACK_WINDOW_ROWS).await;
        if let Ok(found) = r.as_mut() {
            self.retain_visible(found, |n| n.id.as_str()).await;
        }
        let ms = t0.elapsed().as_millis();
        if ms >= Self::SEARCH_SLOW_WARN_MS {
            let inicio: String = query.chars().take(80).collect();
            tracing::warn!("🐌 SilvaDB::search tardo {} ms (consulta de {} caracteres): {:?}", ms, query.chars().count(), inicio);
        }
        r
    }

    /// U-KERNEL-COLGADO-R3 (c, lote 51): search con el LIKE de respaldo ACOTADO a
    /// una ventana de rowids (ver LIKE_FALLBACK_WINDOW_ROWS). Devuelve lo hallado
    /// en la ventana; lo que quede fuera cubre el siguiente ciclo.
    async fn search_impl(
        &self,
        query: &str,
        max_results: usize,
        types: Option<&[&str]>,
        like_window_rows: usize,
    ) -> Result<Vec<GraphNode>> {
        self.set_op_label("search");
        let fts_query = Self::sanitize_fts_query(query);
        let n_terminos = if fts_query.is_empty() { 0 } else { fts_query.split(" OR ").count() };

        // FTS5 BM25 primero (rapido: 0,02-0,16 s medido por el TL). El LIKE de
        // respaldo solo si FTS no encontro nada.
        let fts_results: Vec<GraphNode> = if fts_query.is_empty() {
            Vec::new()
        } else {
            tokio::task::block_in_place(|| {
                let conn = self.conn.blocking_lock();
                let (sql, has_types) = if let Some(type_filter) = types {
                    let placeholders: Vec<String> = type_filter
                        .iter()
                        .enumerate()
                        .map(|(i, _)| format!("?{}", i + 2))
                        .collect();
                    let type_clause = placeholders.join(",");
                    (
                        format!(
                            "SELECT n.id, n.type, n.content, n.metadata, n.weight, n.protected, n.conflicted, n.topic_key, n.created_at, n.updated_at, n.valid_from, n.valid_until, n.shareable, n.provenance
                             FROM nodes_fts f
                             JOIN nodes n ON n.rowid = f.rowid
                             WHERE nodes_fts MATCH ?1
                               AND n.type IN ({type_clause})
                             ORDER BY bm25(nodes_fts, 10.0, 5.0, 5.0)
                             LIMIT {max_results}"
                        ),
                        true,
                    )
                } else {
                    (
                        format!(
                            "SELECT n.id, n.type, n.content, n.metadata, n.weight, n.protected, n.conflicted, n.topic_key, n.created_at, n.updated_at, n.valid_from, n.valid_until, n.shareable, n.provenance
                             FROM nodes_fts f
                             JOIN nodes n ON n.rowid = f.rowid
                             WHERE nodes_fts MATCH ?1
                               AND n.type NOT IN ('routing_anchor', 'routing_anchor_archived')
                             ORDER BY bm25(nodes_fts, 10.0, 5.0, 5.0)
                             LIMIT {max_results}"
                        ),
                        false,
                    )
                };
                let mut stmt = conn.prepare(&sql)?;
                let results = if has_types {
                    let Some(type_filter) = types else { return Ok::<Vec<GraphNode>, rusqlite::Error>(Vec::new()); };
                    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
                    param_values.push(Box::new(fts_query));
                    for t in type_filter {
                        param_values.push(Box::new(t.to_string()));
                    }
                    let refs: Vec<&dyn rusqlite::types::ToSql> =
                        param_values.iter().map(|p| p.as_ref()).collect();
                    let rows = stmt.query_map(refs.as_slice(), Self::map_node_row)?;
                    rows.filter_map(|r| r.ok()).collect()
                } else {
                    let rows = stmt.query_map(params![fts_query], Self::map_node_row)?;
                    rows.filter_map(|r| r.ok()).collect()
                };
                Ok(results)
            })?
        };

        // U-KERNEL-COLGADO-R3 (c): FTS dio 0 (o fallo) -> evaluar el LIKE de respaldo.
        if !fts_results.is_empty() {
            return Ok(fts_results);
        }

        // Con >= 2 terminos en OR, si FTS dio 0 ningun nodo contiene ni un
        // termino; la frase exacta del LIKE '%q%' solo podria aportar
        // substrings pegados dentro de otra palabra, nada que justifique
        // sus 2,8-3,1 s de barrido con el candado unico tomado (medido por el TL).
        if n_terminos >= 2 {
            tracing::info!("🌲 SilvaDB::search: LIKE de respaldo omitido ({} terminos en OR, FTS vacio)", n_terminos);
            return Ok(Vec::new());
        }

        // LIKE de respaldo ACOTADO a una ventana de rowids (progress_handler no esta
        // disponible en rusqlite 0.41 sin la feature hooks; la ventana bounding el
        // barrido es la alternativa que el propio TL propuso).
        tokio::task::block_in_place(|| -> Result<Vec<GraphNode>> {
            let conn = self.conn.blocking_lock();
            let pattern = format!("%{}%", query.chars().take(Self::QUERY_MAX_CHARS).collect::<String>().to_lowercase());
            // U-KERNEL-COLGADO-R3 (c): ventana DESDE EL FINAL — las filas mas
            // recientes (rowid alto: memoria de agentes, sesiones) son las que el
            // fallback debe cubrir (TL 0130). El truncado avisa con warn! y queda
            // contado en LIKE_TRUNCADAS.
            let total_nodos: i64 = conn
                .query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))
                .unwrap_or(0);
            let like_truncado = total_nodos as usize > like_window_rows;
            let ventana = like_window_rows as i64;
            let results = if let Some(type_filter) = types {
                let placeholders: Vec<String> = type_filter
                    .iter()
                    .enumerate()
                    .map(|(i, _)| format!("?{}", i + 3))
                    .collect();
                let type_clause = placeholders.join(",");
                let sql = format!(
                    "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, provenance FROM nodes
                     WHERE rowid > (SELECT COALESCE(MAX(rowid), 0) - ?2 FROM nodes)
                       AND (LOWER(content) LIKE ?1 OR LOWER(metadata) LIKE ?1)
                       AND type IN ({type_clause})
                     ORDER BY weight DESC
                     LIMIT {max_results}"
                );
                let mut stmt = conn.prepare(&sql)?;
                // U-TEST-VENTANA-LIKE: los placeholders ?3.. de type IN (...)
                // necesitan sus valores; sin ellos query_map fallaba y toda
                // busqueda con tipos y FTS vacio devolvia error en vez del
                // LIKE acotado (rama sin test hasta ahora).
                let mut refs: Vec<&dyn rusqlite::types::ToSql> = vec![&pattern, &ventana];
                for t in type_filter {
                    refs.push(t);
                }
                let rows = stmt.query_map(refs.as_slice(), Self::map_node_row)?;
                rows.filter_map(|r| r.ok()).collect::<Vec<_>>()
            } else {
                let sql = format!(
                    "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, provenance FROM nodes
                     WHERE rowid > (SELECT COALESCE(MAX(rowid), 0) - ?2 FROM nodes)
                       AND (LOWER(content) LIKE ?1 OR LOWER(metadata) LIKE ?1)
                       AND type NOT IN ('routing_anchor', 'routing_anchor_archived')
                     ORDER BY weight DESC
                     LIMIT {max_results}"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![pattern, ventana], Self::map_node_row)?;
                rows.filter_map(|r| r.ok()).collect::<Vec<_>>()
            };
            if like_truncado {
                let acumuladas = LIKE_TRUNCADAS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                tracing::warn!("🌲 SilvaDB::search: LIKE truncado a la ventana de {} filas (base: {} nodos); truncaciones acumuladas: {}", like_window_rows, total_nodos, acumuladas);
            }
            Ok(results)
        })
    }

    pub async fn search_content(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let mut ids = tokio::task::block_in_place(|| -> Result<Vec<String>> {
            let conn = self.conn.blocking_lock();
            let pattern = format!("%{query}%");
            let mut stmt = conn.prepare(
                "SELECT id FROM nodes WHERE content LIKE ?1 LIMIT ?2"
            )?;
            let rows = stmt.query_map(params![pattern, limit as i64], |row| {
                row.get::<_, String>(0)
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })?;
        self.retain_visible(&mut ids, |id| id.as_str()).await;
        Ok(ids)
    }

    // ─── Memoria privada entre agentes (4.3) ─────────────────────────
    // La memoria es compartida; lo que el operador marca como privado solo
    // lo leen su dueño y el operador humano. La marca vive en su propia
    // tabla para que reescribir el nodo no la borre.

    pub(crate) fn ensure_privacy_table(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS node_privacy (
                 node_id TEXT PRIMARY KEY,
                 owner   TEXT NOT NULL DEFAULT ''
             )",
        )
    }

    /// Marca o desmarca un nodo como privado. Sin `owner`, el dueño es el
    /// `agent_id` que escribio el nodo. `false` si el nodo no existe.
    pub async fn set_node_private(&self, node_id: &str, private: bool, owner: Option<&str>) -> Result<Option<String>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            Self::ensure_privacy_table(&conn)?;
            let written_by: Option<String> = match conn.query_row(
                "SELECT CASE WHEN json_valid(metadata) THEN json_extract(metadata, '$.agent_id') END
                 FROM nodes WHERE id = ?1",
                params![node_id],
                |r| r.get::<_, Option<String>>(0),
            ) {
                Ok(found) => found,
                Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let owner = owner.map(str::to_string).or(written_by).unwrap_or_default();
            if private {
                conn.execute(
                    "INSERT INTO node_privacy (node_id, owner) VALUES (?1, ?2)
                     ON CONFLICT(node_id) DO UPDATE SET owner = excluded.owner",
                    params![node_id, owner],
                )?;
            } else {
                conn.execute("DELETE FROM node_privacy WHERE node_id = ?1", params![node_id])?;
            }
            Ok(Some(owner))
        })
    }

    /// Ids privados que la peticion actual no puede leer. Sin principal no se
    /// lee nada privado (asi los procesos de fondo no lo mezclan); un error de
    /// consulta oculta todo (fail-closed).
    pub(crate) async fn hidden_private_ids(&self, ids: &[String]) -> std::collections::HashSet<String> {
        let principal = crate::transport::http::auth::Principal::capture();
        if ids.is_empty() || (principal.is_present() && principal.is_human_operator()) {
            return std::collections::HashSet::new();
        }
        let viewer = principal.is_present().then(|| principal.origin_id());
        let found: Result<std::collections::HashSet<String>> = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            Self::ensure_privacy_table(&conn)?;
            let mut hidden = std::collections::HashSet::new();
            for chunk in ids.chunks(400) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                // Solo cuenta la marca del operador: `metadata.private` ya lo
                // usan los nodos de identidad, que deben seguir visibles.
                let sql = format!(
                    "SELECT node_id, owner FROM node_privacy WHERE node_id IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, owner) = row?;
                    let mine = viewer
                        .as_deref()
                        .is_some_and(|v| crate::transport::http::auth::principal::same_agent_id(v, &owner));
                    if !mine {
                        hidden.insert(id);
                    }
                }
            }
            Ok(hidden)
        });
        found.unwrap_or_else(|e| {
            tracing::warn!("privacidad: no se pudo comprobar ({e}); no se devuelve nada");
            ids.iter().cloned().collect()
        })
    }

    /// Para las busquedas: quita lo privado ajeno.
    pub(crate) async fn retain_visible<T>(&self, items: &mut Vec<T>, id_of: impl Fn(&T) -> &str) {
        let ids: Vec<String> = items.iter().map(|i| id_of(i).to_string()).collect();
        let hidden = self.hidden_private_ids(&ids).await;
        if !hidden.is_empty() {
            items.retain(|i| !hidden.contains(id_of(i)));
        }
    }

    /// Para los lectores que tambien usa el mantenimiento interno: solo se
    /// filtra cuando hay una peticion identificada.
    pub(crate) async fn retain_visible_to_request<T>(&self, items: &mut Vec<T>, id_of: impl Fn(&T) -> &str) {
        if crate::transport::http::auth::Principal::capture().is_present() {
            self.retain_visible(items, id_of).await;
        }
    }

    /// Return lifecycle-archived IDs among a candidate set.
    pub(crate) async fn archived_lifecycle_ids_among(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        if ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let ids = ids.to_vec();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT id FROM nodes WHERE lifecycle_state = 'archived' AND id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let params_slice: Vec<&dyn rusqlite::ToSql> =
                ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params_slice.as_slice(), |row| row.get::<_, String>(0))?;
            let mut out = std::collections::HashSet::new();
            for row in rows {
                out.insert(row?);
            }
            Ok(out)
        })
    }

    /// ASI06: given a set of node ids, return which of them are currently
    /// quarantined. Used by `search_hybrid` as a single post-fusion filter
    /// point instead of threading the check through every candidate source.
    pub(crate) async fn quarantined_ids_among(&self, ids: &[String]) -> Result<std::collections::HashSet<String>> {
        if ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let ids = ids.to_vec();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            // Oleada 1.5: además de cuarentena ASI06, fuera de recall lo
            // revocado por autoridad y lo firmado cuya firma ya no verifica
            // (registro alterado). Lo legacy sin firma sigue visible: no
            // gobierna efectos, pero no desaparece de la memoria del hogar.
            let sql = format!(
                "SELECT id, quarantined, auth_revoked, content_hash, authority, origin, channel,                  confirmed_by, auth_signature, auth_key_id FROM nodes WHERE id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let params_slice: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params_slice.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            })?;
            let mut out = std::collections::HashSet::new();
            for row in rows {
                let (id, quarantined, revoked, hash, auth, origin, channel, confirmed, sig, kid) = row?;
                if quarantined != 0 || revoked != 0 {
                    out.insert(id);
                    continue;
                }
                if let (Some(sig), Some(kid)) = (sig, kid) {
                    if kid != self.authority_key.key_id {
                        out.insert(id);
                        continue;
                    }
                    let parents: Vec<String> = {
                        let mut ps = conn.prepare(
                            "SELECT parent_id FROM node_lineage WHERE child_id = ?1 ORDER BY parent_id",
                        )?;
                        let prows = ps.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
                        prows.collect::<std::result::Result<Vec<_>, _>>()?
                    };
                    let expected = crate::memory::authority::sign_record(
                        &self.authority_key, &id, &hash,
                        crate::memory::authority::Authority::from_i64(auth),
                        origin.as_deref().unwrap_or(""), channel.as_deref().unwrap_or(""),
                        confirmed.as_deref(), false, &parents,
                    );
                    if sig != expected {
                        out.insert(id);
                    }
                }
            }
            Ok(out)
        })
    }
}

/// Stage-1 gate for the recall cascade: pass to lexical-only results iff the
/// two independent lexical signals (FTS5 + learned-sparse) agree on at least
/// `CASCADE_MIN_AGREEMENT` nodes AND stage 1 filled at least half the budget.
/// Agreement of independent signals is the relevance proxy — this is why RRF
/// works at all; a single-source hit is never trusted to skip the dense path.
pub(crate) const CASCADE_MIN_AGREEMENT: usize = 3;

pub(crate) fn cascade_gate(agreement_count: usize, lexical_total: usize, limit: usize) -> bool {
    agreement_count >= CASCADE_MIN_AGREEMENT && lexical_total >= (limit / 2).max(1)
}

#[cfg(test)]
mod asi06_tests {
    use super::super::SilvaDB;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quarantined_ids_among_returns_only_quarantined() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("n1", "note", "safe content", "{}").await.unwrap();
        db.upsert_node("n2", "note", "flagged content", "{}").await.unwrap();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET quarantined = 1 WHERE id = 'n2'", []).unwrap();
        });

        let ids = db.quarantined_ids_among(&["n1".to_string(), "n2".to_string()]).await.unwrap();
        assert!(!ids.contains("n1"));
        assert!(ids.contains("n2"));
        assert_eq!(ids.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quarantined_ids_among_empty_input_returns_empty() {
        let db = SilvaDB::in_memory().await.unwrap();
        let ids = db.quarantined_ids_among(&[]).await.unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_hybrid_excludes_quarantined_nodes_from_bm25_path() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("keep", "note", "tylluan sovereign memory design", "{}").await.unwrap();
        db.upsert_node("quarantined", "note", "tylluan sovereign memory design flagged", "{}").await.unwrap();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET quarantined = 1 WHERE id = 'quarantined'", []).unwrap();
        });

        let results = db.search_hybrid("tylluan sovereign memory design", None, 10, None, true).await.unwrap();
        assert!(results.iter().any(|(n, _)| n.id == "keep"));
        assert!(!results.iter().any(|(n, _)| n.id == "quarantined"), "quarantined node must not appear in recall results");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn archived_lifecycle_is_opt_in_and_reactivation_is_counted() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("active", "note", "lifecycle archive policy test", "{}").await.unwrap();
        db.upsert_node("archived", "note", "lifecycle archive policy test", "{}").await.unwrap();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET lifecycle_state = 'archived' WHERE id = 'archived'", []).unwrap();
        });

        let default_results = db.search_hybrid_for_recall(
            "lifecycle archive policy test", None, 10, None, true, false,
        ).await.unwrap();
        assert!(!default_results.iter().any(|(node, _)| node.id == "archived"));

        let explicit_results = db.search_hybrid_for_recall(
            "lifecycle archive policy test", None, 10, None, true, true,
        ).await.unwrap();
        assert!(explicit_results.iter().any(|(node, _)| node.id == "archived"));

        db.record_agent_access("archived", 1_700_000_000).await.unwrap();
        let (state, count, access): (String, i64, i64) = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.query_row(
                "SELECT lifecycle_state, reactivation_count, last_agent_access FROM nodes WHERE id = 'archived'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap()
        });
        assert_eq!(state, "active");
        assert_eq!(count, 1);
        assert_eq!(access, 1_700_000_000);

        db.record_agent_access("archived", 1_700_000_001).await.unwrap();
        let count: i64 = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.query_row("SELECT reactivation_count FROM nodes WHERE id = 'archived'", [], |row| row.get(0)).unwrap()
        });
        assert_eq!(count, 1, "active follow-up access must not increment reactivation_count");
    }
}

#[cfg(test)]
mod cascade_tests {
    use super::{super::SilvaDB, cascade_gate};
    use crate::router::embeddings::SparseVec;

    #[test]
    fn cascade_gate_requires_both_conditions() {
        // Fewer than CASCADE_MIN_AGREEMENT dual-source hits → never pass.
        assert!(!cascade_gate(0, 20, 10));
        assert!(!cascade_gate(2, 20, 10));
        // Enough agreement but stage 1 did not fill half the budget → no pass.
        assert!(!cascade_gate(3, 2, 10));
        assert!(!cascade_gate(4, 4, 10));
        // Both conditions met → pass.
        assert!(cascade_gate(3, 5, 10));
        assert!(cascade_gate(4, 10, 8));
        // Tiny limit: total >= max(limit/2, 1).
        assert!(cascade_gate(3, 1, 1));
        assert!(!cascade_gate(3, 0, 1));
    }

    async fn seed_agreeing_nodes(db: &SilvaDB) {
        for i in 0..4 {
            db.upsert_node(
                &format!("q{i}"),
                "note",
                &format!("quantumflux oscillator calibration run {i}"),
                "{}",
            ).await.unwrap();
        }
    }

    fn overlapping_qsv() -> SparseVec {
        SparseVec { indices: vec![10, 11, 12], values: vec![1.0, 1.0, 1.0] }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cascade_stage1_hit_skips_dense_and_returns_none_embedding() {
        let db = SilvaDB::in_memory().await.unwrap();
        seed_agreeing_nodes(&db).await;
        // Manual sparse signatures that all overlap the canned query vector —
        // no ONNX model needed: agreement comes from injected vectors.
        let sv = SparseVec { indices: vec![10, 11, 12], values: vec![1.0, 1.0, 1.0] };
        for i in 0..4 {
            db.save_sparse_embedding(&format!("q{i}"), &sv).await.unwrap();
        }

        let (results, emb) = db
            .search_recall_cascade_inner("quantumflux oscillator", Some(&overlapping_qsv()), 8, None, false)
            .await
            .unwrap();

        assert!(emb.is_none(), "stage-1 hit must not return an embedding (dense was skipped)");
        assert!(results.len() >= 3, "expected the agreeing nodes back, got {}", results.len());
        for i in 0..4 {
            assert!(results.iter().any(|(n, _)| n.id == format!("q{i}")), "q{i} missing from stage-1 results");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cascade_without_sparse_agreement_degrades_gracefully_without_dense_engine() {
        let db = SilvaDB::in_memory().await.unwrap();
        seed_agreeing_nodes(&db).await;
        // Disjoint sparse signature: FTS matches but sparse never agrees → gate fails.
        let disjoint = SparseVec { indices: vec![777], values: vec![1.0] };
        for i in 0..4 {
            db.save_sparse_embedding(&format!("q{i}"), &disjoint).await.unwrap();
        }

        let (results, emb) = db
            .search_recall_cascade_inner("quantumflux oscillator", Some(&overlapping_qsv()), 8, None, false)
            .await
            .unwrap();

        assert!(emb.is_none());
        assert!(!results.is_empty(), "degraded path still returns lexical (FTS-only) results");
        assert!(results.iter().any(|(n, _)| n.id.starts_with("q")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cascade_stage1_respects_quarantine_filter() {
        let db = SilvaDB::in_memory().await.unwrap();
        seed_agreeing_nodes(&db).await;
        let sv = SparseVec { indices: vec![10, 11, 12], values: vec![1.0, 1.0, 1.0] };
        for i in 0..4 {
            db.save_sparse_embedding(&format!("q{i}"), &sv).await.unwrap();
        }
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET quarantined = 1 WHERE id = 'q0'", []).unwrap();
        });

        let (results, _) = db
            .search_recall_cascade_inner("quantumflux oscillator", Some(&overlapping_qsv()), 8, None, false)
            .await
            .unwrap();

        assert!(!results.iter().any(|(n, _)| n.id == "q0"), "quarantined node must not surface via cascade stage-1");
    }
}

/// Regresión de CI "Portability round-trip" (run 37388000510, rojo en 2bc090a,
/// verde en 5b731c3): el leg silva de recall no encontraba el marcador con
/// `embedding_model="none"` porque `sanitize_fts_query` BORRABA los guiones
/// (uniendo `portability-roundtrip-marker` en un token inexistente) mientras el
/// sanitizador de HybridMemory los convertía en espacios. El dual-write (F1)
/// tapaba el hueco: con la escritura híbrida retirada, el leg silva pasó a ser
/// el único y el bug quedó expuesto.
#[cfg(test)]
mod ci_roundtrip_regression {
    use super::super::SilvaDB;

    #[test]
    fn sanitize_fts_query_keeps_word_boundaries_for_hyphenated_terms() {
        let q = SilvaDB::sanitize_fts_query("agent: ci-portability-test portability-roundtrip-marker");
        assert_eq!(
            q,
            "\"agent\" OR \"ci\" OR \"portability\" OR \"test\" OR \"roundtrip\" OR \"mark\"",
            "hyphens/colons must split words, not glue them into a single impossible token"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recall_finds_agent_memory_marker_without_dense_embedding() {
        let db = SilvaDB::in_memory().await.unwrap();
        // Exactamente lo que AgentMemoryManager::record_memory escribe
        // (agent_memory.rs:187-201): tipo agent_memory, contenido etiquetado
        // [agent_id], metadata con agent_id. Marcador del job de CI.
        db.upsert_node_with_validity(
            "agent_memory:ci-portability-test:8997ff6d398e417cae3c7ab866134cc3",
            "agent_memory",
            "[ci-portability-test] portability-roundtrip-marker-f6ee419a-39ef-4848-9eb7-49e401475924",
            r#"{"agent_id":"ci-portability-test","importance":0.7}"#,
            super::super::NodeWriteOptions::new("agent_generated"),
        )
        .await
        .unwrap();

        // effective_query exacto que construye handler_recall.rs:511-513 cuando
        // viene agent_id; embedding None = modo embedding_model="none" de CI.
        let (results, _meta) = db
            .search_hybrid_for_recall_detailed(
                "agent: ci-portability-test portability-roundtrip-marker",
                None,
                100,
                None,
                false,
                false,
            )
            .await
            .unwrap();

        assert!(
            results.iter().any(|(n, _)| n.id.ends_with("8997ff6d398e417cae3c7ab866134cc3")),
            "el leg silva solo debe encontrar el marcador sin embedding denso (F1 cerró el dual-write híbrido); resultados={}",
            results.len()
        );
    }
}

/// T1277-D: the embedding-fingerprint gate, observation by default.
/// Corpus written by one engine, queried by another: the foreign-model row is
/// counted (and, flag OFF, still returned); the sentinel-hash row is never a
/// mismatch; the foreign-dimension row is dropped as it already was.
#[cfg(test)]
mod embedding_fingerprint_tests {
    use super::super::SilvaDB;

    async fn seeded() -> SilvaDB {
        let db = SilvaDB::in_memory().await.unwrap();
        for id in ["same_engine", "other_model", "sentinel_hash", "other_dim"] {
            db.upsert_node(id, "note", "embedding fingerprint gate", "{}").await.unwrap();
        }
        // 4-dim query is [1,0,0,0] => cosine 1.0, far above the 0.05 cut.
        db.save_embedding("same_engine", &[1.0, 0.0, 0.0, 0.0], "engA", Some("hash1")).await.unwrap();
        db.save_embedding("other_model", &[1.0, 0.0, 0.0, 0.0], "engB", Some("hash1")).await.unwrap();
        db.save_embedding("sentinel_hash", &[1.0, 0.0, 0.0, 0.0], "engA", Some("unknown-pre-hash")).await.unwrap();
        db.save_embedding("other_dim", &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], "engA", None).await.unwrap();
        db
    }

    fn ids(results: &[(super::super::GraphNode, f32)]) -> Vec<String> {
        results.iter().map(|(n, _)| n.id.clone()).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn observation_mode_counts_without_excluding() {
        let db = seeded().await;
        let q = [1.0f32, 0.0, 0.0, 0.0];

        // No expected fingerprint declared => gate fully inert.
        assert!(db.expected_embedding_snapshot().is_none());
        let _ = db.search_vector(&q, 10).await.unwrap();
        assert_eq!(db.fingerprint_observation(), (0, 0, 0), "no expected fingerprint => inert");

        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        let got = ids(&db.search_vector(&q, 10).await.unwrap());

        assert!(got.contains(&"same_engine".to_string()), "own-engine row present: {got:?}");
        assert!(
            got.contains(&"other_model".to_string()),
            "observation mode must NOT exclude the foreign model: {got:?}"
        );
        assert!(
            got.contains(&"sentinel_hash".to_string()),
            "unknown-pre-hash sentinel is never a mismatch: {got:?}"
        );
        assert!(
            !got.contains(&"other_dim".to_string()),
            "foreign-dimension row keeps its pre-existing drop: {got:?}"
        );

        let (by_model, by_dim, excluded) = db.fingerprint_observation();
        assert_eq!(by_model, 1, "exactly one foreign-model candidate");
        // IVF-DIMS3 (MEDIO 3): el filtro de dimension va en el SQL (LENGTH ne.embedding),
        // antes de la puerta: la fila foranea (other_dim, 8d) ya no llega como candidata y
        // by_dim deja de verla. Su drop de los resultados sigue guardado por el assert
        // "!got.contains(other_dim)" de arriba.
        assert_eq!(by_dim, 0, "el filtro LENGTH del SQL quita la fila foranea antes de la puerta (MEDIO 3)");
        assert_eq!(excluded, 0, "flag OFF must never exclude");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn enabled_filter_excludes_foreign_model_only() {
        let db = seeded().await;
        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        db.set_fingerprint_filter_enabled(true);
        assert!(db.fingerprint_filter_enabled());

        let got = ids(&db.search_vector(&[1.0f32, 0.0, 0.0, 0.0], 10).await.unwrap());
        assert!(
            !got.contains(&"other_model".to_string()),
            "flag ON must drop the foreign model: {got:?}"
        );
        assert!(got.contains(&"same_engine".to_string()));
        assert!(got.contains(&"sentinel_hash".to_string()));

        let (by_model, by_dim, excluded) = db.fingerprint_observation();
        assert_eq!(by_model, 1);
        // IVF-DIMS3 (MEDIO 3): by_dim ya no ve la fila foranea (el SQL la filtra antes de
        // la puerta); other_model sigue contando en by_model y en excluded.
        assert_eq!(by_dim, 0);
        assert_eq!(excluded, 1, "the dropped candidate must be counted");
    }

    #[test]
    fn predicate_mirrors_get_stale_embeddings_semantics() {
        use super::embedding_row_matches_engine;
        use super::super::ExpectedEmbedding;

        let expected = ExpectedEmbedding {
            model_name: "engA".to_string(),
            model_hash: Some("hash1".to_string()),
        };
        assert!(embedding_row_matches_engine("engA", Some("hash1"), &expected));
        assert!(embedding_row_matches_engine("engA", None, &expected));
        assert!(embedding_row_matches_engine("engA", Some("unknown-pre-hash"), &expected));
        assert!(!embedding_row_matches_engine("engB", Some("hash1"), &expected));
        assert!(!embedding_row_matches_engine("engA", Some("hash2"), &expected));

        // No expected hash => nothing to compare, any known stored hash is fine.
        let no_hash = ExpectedEmbedding { model_name: "engA".to_string(), model_hash: None };
        assert!(embedding_row_matches_engine("engA", Some("whatever"), &no_hash));
        assert!(!embedding_row_matches_engine("engB", Some("whatever"), &no_hash));
    }
}

/// T1277-E: the same fingerprint gate on the index-backed candidate paths
/// (HNSW and IVF). Neither index stores engine metadata — HNSW keeps
/// `node_ids + points`, the IVF/mmap store keeps ids + quantized vectors — so
/// candidate provenance comes from ONE bounded `node_embeddings` lookup over
/// the candidate ids. Inert (no declared fingerprint) => no query at all.
#[cfg(test)]
mod embedding_fingerprint_index_tests {
    use super::super::hnsw::{EmbPoint, HnswIndex};
    use super::super::{GraphNode, SilvaDB};
    use crate::memory::ivf_index::IVFSearcher;
    use crate::memory::mmap_store::MmapEmbeddingStore;

    const IDS: [&str; 4] = ["same_engine", "other_model", "sentinel_hash", "other_dim"];

    /// 4-dim query `[1,0,0,0]`. `other_dim` carries an 8-float row in
    /// `node_embeddings` (foreign dimension) while the index vectors stay 4-dim.
    async fn seeded() -> SilvaDB {
        let db = SilvaDB::in_memory().await.unwrap();
        for id in IDS {
            db.upsert_node(id, "note", "index fingerprint gate", "{}").await.unwrap();
        }
        db.save_embedding("same_engine", &[1.0, 0.0, 0.0, 0.0], "engA", Some("hash1"))
            .await
            .unwrap();
        db.save_embedding("other_model", &[0.9, 0.1, 0.0, 0.0], "engB", Some("hash1"))
            .await
            .unwrap();
        db.save_embedding("sentinel_hash", &[0.95, 0.05, 0.0, 0.0], "engA", Some("unknown-pre-hash"))
            .await
            .unwrap();
        db.save_embedding("other_dim", &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], "engA", None)
            .await
            .unwrap();
        db
    }

    fn ids(results: &[(GraphNode, f32)]) -> Vec<String> {
        results.iter().map(|(n, _)| n.id.clone()).collect()
    }

    fn index_vectors() -> Vec<Vec<f32>> {
        vec![
            vec![1.0, 0.0, 0.0, 0.0],
            vec![0.9, 0.1, 0.0, 0.0],
            vec![0.95, 0.05, 0.0, 0.0],
            vec![1.0, 0.0, 0.0, 0.0],
        ]
    }

    /// Real `HnswIndex` built directly: the 12_000 guard lives in
    /// `build_hnsw()`, not in the type, so a 4-point index is valid here.
    async fn install_hnsw(db: &SilvaDB) {
        let node_ids: Vec<String> = IDS.iter().map(|s| s.to_string()).collect();
        let points: Vec<EmbPoint> =
            index_vectors().iter().map(|v| EmbPoint(v.clone())).collect();
        let map = instant_distance::Builder::default().build(points.clone(), node_ids.clone());
        // IVF-DIMS3 (ALTO 1): el indice guarda la dimension con la que se construyo.
        let dim = points.first().map(|p| p.0.len()).unwrap_or(0);
        *db.hnsw.write().await = Some(HnswIndex { map, node_ids, points, dim });
    }

    /// Installs a real IVF store + searcher over a temp file. Returns the path
    /// so the test can clean it up (Windows rejects deleting a mapped file).
    fn install_ivf(db: &SilvaDB) -> std::path::PathBuf {
        let node_ids: Vec<String> = IDS.iter().map(|s| s.to_string()).collect();
        let centroids = vec![vec![1.0f32, 0.0, 0.0, 0.0]];
        let assignments = vec![0u32, 0, 0, 0];
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("t1277e_ivf_{}_{nonce}.fjv1", std::process::id()));
        let store =
            MmapEmbeddingStore::create(&path, &node_ids, &index_vectors(), 4, 1, &centroids, &assignments)
                .unwrap();
        *db.mmap_store.write().unwrap_or_else(|p| p.into_inner()) = Some(store);
        *db.ivf_searcher.write().unwrap_or_else(|p| p.into_inner()) =
            Some(IVFSearcher::new(centroids, &assignments, 1));
        path
    }

    // IVF-DIMS3 (ALTO 1): una consulta de otra dimension no debe usar el HNSW: la guarda
    // de dims en search_hnsw lo deja vacia y la busqueda cae a IVF/lineal. Aqui el indice
    // es 4d y la consulta 8d: con el arreglo solo other_dim (8d en node_embeddings) puede
    // salir, via lineal (filtro LENGTH); sin la guarda sale la basura del HNSW truncado
    // (los 4 indices). MUTACION (M6): quitar la guarda de search_hnsw lo pone en rojo.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hnsw_no_usa_indice_con_dim_distinta_a_la_consulta() {
        let db = seeded().await;
        install_hnsw(&db).await;
        let q8 = [1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let res = db.search_vector(&q8, 10).await.unwrap();
        assert_eq!(
            ids(&res),
            vec!["other_dim".to_string()],
            "solo el vector de 8d puede matchear una consulta de 8d (lineal); sin la \
             guarda sale la basura del HNSW 4d truncado"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hnsw_observation_counts_without_changing_results() {
        let db = seeded().await;
        install_hnsw(&db).await;
        let q = [1.0f32, 0.0, 0.0, 0.0];

        // No expected fingerprint => gate fully inert on the HNSW path too.
        let before = ids(&db.search_vector(&q, 10).await.unwrap());
        assert_eq!(before.len(), 4, "all four index candidates: {before:?}");
        assert_eq!(db.fingerprint_observation(), (0, 0, 0), "inert => no counters");

        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        let after = ids(&db.search_vector(&q, 10).await.unwrap());
        assert_eq!(
            before.len(),
            after.len(),
            "observation mode must not change HNSW results: before={before:?} after={after:?}"
        );
        assert!(
            after.contains(&"other_model".to_string()),
            "observer counts the foreign model but still returns it: {after:?}"
        );
        assert_eq!(db.fingerprint_observation(), (1, 1, 0), "(model, dim, excluded)");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hnsw_enabled_filter_drops_foreign_candidates() {
        let db = seeded().await;
        install_hnsw(&db).await;
        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        db.set_fingerprint_filter_enabled(true);

        let got = ids(&db.search_vector(&[1.0f32, 0.0, 0.0, 0.0], 10).await.unwrap());
        assert!(got.contains(&"same_engine".to_string()));
        assert!(got.contains(&"sentinel_hash".to_string()), "sentinel never a mismatch: {got:?}");
        assert!(!got.contains(&"other_model".to_string()), "flag ON drops foreign model: {got:?}");
        assert!(!got.contains(&"other_dim".to_string()), "flag ON drops foreign dim: {got:?}");
        assert_eq!(db.fingerprint_observation(), (1, 1, 2));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_observation_counts_without_changing_results() {
        let db = seeded().await;
        let path = install_ivf(&db);
        let q = [1.0f32, 0.0, 0.0, 0.0];

        let before = ids(&db.search_vector(&q, 10).await.unwrap());
        assert_eq!(before.len(), 4, "all four IVF candidates: {before:?}");
        assert_eq!(db.fingerprint_observation(), (0, 0, 0), "inert => no counters");

        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        let after = ids(&db.search_vector(&q, 10).await.unwrap());
        assert_eq!(
            before, after,
            "observation mode must not change IVF results (order included)"
        );
        assert_eq!(db.fingerprint_observation(), (1, 1, 0), "(model, dim, excluded)");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_enabled_filter_drops_foreign_candidates() {
        let db = seeded().await;
        let path = install_ivf(&db);
        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        db.set_fingerprint_filter_enabled(true);

        let got = ids(&db.search_vector(&[1.0f32, 0.0, 0.0, 0.0], 10).await.unwrap());
        assert!(got.contains(&"same_engine".to_string()));
        assert!(got.contains(&"sentinel_hash".to_string()));
        assert!(!got.contains(&"other_model".to_string()), "flag ON drops foreign model: {got:?}");
        assert!(!got.contains(&"other_dim".to_string()), "flag ON drops foreign dim: {got:?}");
        assert_eq!(db.fingerprint_observation(), (1, 1, 2));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Cost probe for the added bounded lookup. Run with:
    ///   cargo test -p tylluan-kernel --lib fingerprint_gate_cost -- --nocapture
    ///
    /// D-20: la aserción era `p95 < 50ms` en ABSOLUTO y fallaba una de cada
    /// tres pasadas completas de la lib en paralelo, porque bajo carga el p95
    /// refleja la contención de la máquina y no el coste de la puerta. Se mide
    /// en RELATIVO contra la resolución por candidato que ya existía en los
    /// bucles HNSW/IVF (`get_node_sync` × 300), midiendo ambas de forma
    /// intercalada.
    ///
    /// D-29: incluso en relativo, se comparaba el p95 de la puerta contra el
    /// **p50** de la referencia, y una preempción del scheduler en una pasada
    /// disparaba el cociente sin que la puerta fuera más cara. Medido en la
    /// repro (10 pasadas completas de la lib, 1 fallo): gate p50=4.493us,
    /// gate p95=129.447us, referencia p50=23.501us → presupuesto 94.004us.
    /// El p95 no medía la puerta, medía la cola de la máquina.
    /// Arreglo: (1) mismo percentil en los dos lados (p95 contra p95 de la
    /// MISMA ronda, misma cola de carga); (2) mínimo de RONDAS rondas (se
    /// queda la ronda menos interferida): la propiedad a probar es "la puerta
    /// acotada no domina el coste", y el peor p95 de una pasada es ruido del
    /// host, no una regresión. Margen y suelo siguen explícitos; si el p95 de
    /// la mejor de 3 rondas no baja del presupuesto, el test falla.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fingerprint_gate_cost() {
        const ROWS: usize = 1000;
        const CANDIDATES: usize = 300; // HNSW window at limit=100 (limit * 3)
        const ITERS: usize = 60; // por ronda
        const ROUNDS: usize = 3;
        /// Margen explícito: la puerta puede costar hasta 4× el p95 de la referencia.
        const MARGIN: u64 = 4;
        /// Suelo: si la referencia es diminuta (máquina ociosa), 2 ms es de
        /// sobra para 300 candidatos y evita un cociente sobre ruido de reloj.
        const FLOOR_US: u64 = 2_000;

        let db = SilvaDB::in_memory().await.unwrap();
        for i in 0..ROWS {
            let id = format!("row_{i:05}");
            db.upsert_node(&id, "note", "cost probe", "{}").await.unwrap();
            db.save_embedding(&id, &[1.0, 0.0, 0.0, 0.0], "engA", Some("hash1"))
                .await
                .unwrap();
        }
        db.set_expected_embedding("engA".to_string(), Some("hash1".to_string()));
        let candidate_ids: Vec<String> = (0..CANDIDATES).map(|i| format!("row_{i:05}")).collect();

        // (ronda) gate_p50, gate_p95, gate_min, gate_max, base_p50, base_p95
        let mut per_round: Vec<(u64, u64, u64, u64, u64, u64)> = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            // Intercalado a propósito: la puerta y su referencia ven la misma
            // carga en cada iteración (ver D-20/D-29 arriba).
            let mut samples = Vec::with_capacity(ITERS);
            let mut baseline = Vec::with_capacity(ITERS);
            tokio::task::block_in_place(|| {
                let conn = db.conn_timed();
                for _ in 0..ITERS {
                    let t0 = std::time::Instant::now();
                    let dropped = db.fingerprint_dropped_ids(&conn, &candidate_ids, 16);
                    samples.push(t0.elapsed().as_micros() as u64);
                    assert!(dropped.is_empty(), "all candidates share the declared engine");

                    // Referencia: la resolución por candidato que ya existía en
                    // los bucles HNSW/IVF antes de la puerta.
                    let t1 = std::time::Instant::now();
                    for id in &candidate_ids {
                        let _ = db.get_node_sync(id, &conn);
                    }
                    baseline.push(t1.elapsed().as_micros() as u64);
                }
            });
            samples.sort_unstable();
            baseline.sort_unstable();
            per_round.push((
                samples[ITERS / 2],
                samples[ITERS * 95 / 100],
                samples[0],
                samples[ITERS - 1],
                baseline[ITERS / 2],
                baseline[ITERS * 95 / 100],
            ));
        }

        // La ronda menos interferida: el mínimo p95 de la puerta entre rondas.
        let best = per_round
            .iter()
            .min_by_key(|r| r.1)
            .copied()
            .expect("al menos una ronda");
        let (gate_p50, gate_p95, gate_min, gate_max, base_p50, base_p95) = best;
        let budget = (base_p95 * MARGIN).max(FLOOR_US);

        for (idx, r) in per_round.iter().enumerate() {
            println!(
                "T1277-E ronda {}: gate p50={}us p95={}us | referencia p50={}us p95={}us",
                idx + 1,
                r.0,
                r.1,
                r.4,
                r.5
            );
        }
        println!(
            "T1277-E fingerprint_gate_cost: rows={ROWS} candidates={CANDIDATES} iters={ITERS} rounds={ROUNDS}              — mejor ronda: gate_p50={gate_p50}us gate_p95={gate_p95}us (min={gate_min}us max={gate_max}us) —              reference get_node_sync loop p50={base_p50}us p95={base_p95}us, budget={budget}us              ({MARGIN}x p95, floor {FLOOR_US}us)"
        );
        assert!(
            gate_p95 <= budget,
            "bounded candidate lookup should stay within {MARGIN}x of the reference p95              (best-round gate p95={gate_p95}us, reference p95={base_p95}us, budget={budget}us)"
        );
    }
}

/// T1277-F (cola D-1): escala del filtro de huella por encima de HNSW_THRESHOLD.
///
/// Corpus sintético de 12.500 nodos en una base en memoria (ningún dato de
/// producción): 20 % con huella de motor B, 5 % con dimensión distinta (16 en
/// vez de 12), disjuntos por construcción (`i % 5 == 0` y `i % 20 == 2` no
/// pueden solaparse). Construye el HNSW REAL por la ruta de producción
/// (`rebuild_hnsw_if_needed`, que exige >= 12.000 filas) y comprueba tres cosas
/// con el flag en false y en true:
///   1. ranking con flag=false IDÉNTICO al de antes de la puerta (sin huella
///      declarada), top-20 y en el mismo orden, en 50 consultas;
///   2. contadores observados == composición EXACTA de la ventana de candidatos
///      (el top-`limit*3` que devuelve el propio índice), consulta a consulta;
///   3. con flag=true, `fp_excluded` == (modelo ajeno + dimensión ajena) de esa
///      misma consulta, y el resultado es la ventana sin los ajenos, truncada.
///
/// Además mide latencia p50/p95 de `search_vector` con la puerta inerte y activa.
///
/// Es `#[ignore]`: tarda minutos y no debe estar en la suite por defecto.
/// Reproducir con:
///   cargo test -p tylluan-kernel --lib t1277f_scale -- --ignored --nocapture
#[cfg(test)]
mod embedding_fingerprint_scale_tests {
    use super::super::SilvaDB;

    const N: usize = 12_500;
    const DIM: usize = 12;
    const DIM_FOREIGN: usize = 16;
    const QUERIES: usize = 50;
    const TOP: usize = 20;

    fn node_index(id: &str) -> usize {
        id[1..].parse().unwrap_or(usize::MAX)
    }
    /// 20 % del corpus: `i % 5 == 0`.
    fn is_engine_b(id: &str) -> bool {
        node_index(id).is_multiple_of(5)
    }
    /// 5 % del corpus: `i % 20 == 2` (nunca divisible por 5, así que disjunto).
    fn is_foreign_dim(id: &str) -> bool {
        node_index(id) % 20 == 2
    }

    fn vec_of(i: usize, dim: usize) -> Vec<f32> {
        (0..dim)
            .map(|j| (((i * 31 + j * 7) % 101) as f32) / 101.0 + 0.01)
            .collect()
    }

    /// Vector de un nodo con dimensión ajena: las mismas `DIM` componentes que
    /// su variante válida, rellenadas con ceros hasta `DIM_FOREIGN`. El relleno
    /// en ceros no altera ni la norma ni el producto escalar, así que el nodo
    /// compite en igualdad dentro del HNSW. Sin ese relleno la métrica coseno
    /// (`hnsw.rs`: producto sobre el mínimo de longitudes, norma sobre la
    /// longitud completa) penaliza sistemáticamente a los nodos de 16 dims y
    /// jamás aparecerían como candidatos — que es exactamente lo que hay que
    /// poder medir aquí.
    fn vec_of_foreign(i: usize) -> Vec<f32> {
        let mut v = vec_of(i, DIM);
        v.resize(DIM_FOREIGN, 0.0);
        v
    }

    fn ids(results: &[(super::super::GraphNode, f32)]) -> Vec<String> {
        results.iter().map(|(n, _)| n.id.clone()).collect()
    }

    fn pct(sorted: &[u64], p: usize) -> u64 {
        sorted[(sorted.len() * p / 100).min(sorted.len() - 1)]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "T1277-F: corpus de 12.5k nodos con HNSW real; minutos. Correr con --ignored"]
    async fn t1277f_scale_ranking_and_counters() {
        let db = SilvaDB::in_memory().await.unwrap();

        // ── Corpus ────────────────────────────────────────────────────────
        let t_corpus = std::time::Instant::now();
        for i in 0..N {
            let id = format!("n{i:05}");
            db.upsert_node(&id, "note", "escala del filtro de huella", "{}")
                .await
                .unwrap();
            if is_engine_b(&id) {
                db.save_embedding(&id, &vec_of(i, DIM), "engB", Some("hashB"))
                    .await
                    .unwrap();
            } else if is_foreign_dim(&id) {
                db.save_embedding(&id, &vec_of_foreign(i), "engA", Some("hashA"))
                    .await
                    .unwrap();
            } else {
                db.save_embedding(&id, &vec_of(i, DIM), "engA", Some("hashA"))
                    .await
                    .unwrap();
            }
        }
        let corpus_secs = t_corpus.elapsed().as_secs_f32();

        // ── HNSW real, por la ruta de producción ──────────────────────────
        let t_hnsw = std::time::Instant::now();
        db.rebuild_hnsw_if_needed().await.unwrap();
        let hnsw_secs = t_hnsw.elapsed().as_secs_f32();
        assert!(
            db.hnsw.read().await.is_some(),
            "con {N} filas (> HNSW_THRESHOLD) rebuild_hnsw_if_needed debe construir el índice"
        );

        // ── Fase 1: sin huella declarada (comportamiento pre-T1277-D) ──────
        assert!(db.expected_embedding_snapshot().is_none());
        let mut base_ids: Vec<Vec<String>> = Vec::with_capacity(QUERIES);
        let mut base_us: Vec<u64> = Vec::with_capacity(QUERIES);
        for q in 0..QUERIES {
            let query = vec_of(q, DIM);
            let t0 = std::time::Instant::now();
            let res = db.search_vector(&query, TOP).await.unwrap();
            base_us.push(t0.elapsed().as_micros() as u64);
            let got = ids(&res);
            assert!(!got.is_empty(), "query {q}: el HNSW debe devolver candidatos");
            base_ids.push(got);
        }
        assert_eq!(
            db.fingerprint_observation(),
            (0, 0, 0),
            "sin huella declarada la puerta es inerte"
        );

        // ── Fase 2: huella declarada, flag false (observación) ───────────
        db.set_expected_embedding("engA".to_string(), Some("hashA".to_string()));
        let mut gate_us: Vec<u64> = Vec::with_capacity(QUERIES);
        let mut identical = 0usize;
        let mut counters_exact = 0usize;
        let mut excluded_exact = 0usize;
        let (mut total_model, mut total_dim, mut total_window) = (0u64, 0u64, 0u64);

        for (q, base) in base_ids.iter().enumerate() {
            let query = vec_of(q, DIM);

            // Ventana real de candidatos: el mismo top-`TOP*3` que usa la ruta
            // HNSW (llamada determinista al mismo índice).
            let win: Vec<String> = {
                let guard = db.hnsw.read().await;
                let state = guard.as_ref().expect("HNSW construido arriba");
                crate::memory::silva::hnsw::search_hnsw(state, &query, TOP * 3)
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect()
            };
            assert!(win.len() >= TOP, "ventana demasiado corta para juzgar: {}", win.len());
            let exp_model = win.iter().filter(|id| is_engine_b(id)).count() as u64;
            let exp_dim = win.iter().filter(|id| is_foreign_dim(id)).count() as u64;

            let before = db.fingerprint_observation();
            let t0 = std::time::Instant::now();
            let res = db.search_vector(&query, TOP).await.unwrap();
            gate_us.push(t0.elapsed().as_micros() as u64);
            let after = db.fingerprint_observation();
            let got = ids(&res);

            // (1) ranking idéntico al de antes de la puerta, mismo orden.
            if got == *base {
                identical += 1;
            }
            // (2) contadores == composición exacta de la ventana.
            if after.0 - before.0 == exp_model && after.1 - before.1 == exp_dim {
                counters_exact += 1;
            }
            total_model += after.0 - before.0;
            total_dim += after.1 - before.1;
            total_window += win.len() as u64;
            assert_eq!(after.2, before.2, "flag false no debe excluir nada");

            // (3) flag true: excluye exactamente los ajenos y devuelve la
            // ventana sin ellos truncada a TOP.
            db.set_fingerprint_filter_enabled(true);
            let before_t = db.fingerprint_observation();
            let filtered = ids(&db.search_vector(&query, TOP).await.unwrap());
            let after_t = db.fingerprint_observation();
            db.set_fingerprint_filter_enabled(false);

            let expected_filtered: Vec<String> = win
                .iter()
                .filter(|id| !is_engine_b(id) && !is_foreign_dim(id))
                .take(TOP)
                .cloned()
                .collect();
            let dropped_foreign = (exp_model + exp_dim) as u64;
            if after_t.2 - before_t.2 == dropped_foreign && filtered == expected_filtered {
                excluded_exact += 1;
            }
        }

        base_us.sort_unstable();
        gate_us.sort_unstable();
        let (b50, b95) = (pct(&base_us, 50), pct(&base_us, 95));
        let (g50, g95) = (pct(&gate_us, 50), pct(&gate_us, 95));

        let mix_b = (0..N).filter(|i| i % 5 == 0).count();
        let mix_dim = (0..N).filter(|i| i % 20 == 2).count();
        println!(
            "T1277-F escala: nodes={N} dim={DIM} (ajenos {DIM_FOREIGN}) window={} queries={QUERIES} top={TOP}\n  \
             corpus: motor B={mix_b} ({:.1}%) · dim ajena={mix_dim} ({:.1}%) · build {corpus_secs:.1}s + HNSW {hnsw_secs:.1}s\n  \
             ranking flag=false idéntico a pre-puerta: {identical}/{QUERIES}\n  \
             contadores == ventana exacta: {counters_exact}/{QUERIES} (modelo {total_model} esperado, dim {total_dim} — sobre {total_window} candidatos juzgados)\n  \
             flag=true excluded == modelo+dim y resultado = ventana filtrada: {excluded_exact}/{QUERIES}\n  \
             latencia search_vector p50/p95: inerte {b50}us/{b95}us · puerta activa {g50}us/{g95}us (delta p50 {}us)",
            TOP * 3,
            100.0 * mix_b as f32 / N as f32,
            100.0 * mix_dim as f32 / N as f32,
            g50 as i64 - b50 as i64
        );

        assert_eq!(identical, QUERIES, "flag=false no debe alterar el ranking ni el orden");
        assert_eq!(
            counters_exact, QUERIES,
            "los contadores deben clavar la composición de la ventana, consulta a consulta"
        );
        assert_eq!(
            excluded_exact, QUERIES,
            "con flag=true se excluye exactamente lo ajeno: (modelo + dimensión)"
        );
    }
}


#[cfg(test)]
mod r3_tests {
    use std::sync::Arc;
    use crate::memory::silva::SilvaDB;

    async fn silva_con_nodos() -> Arc<SilvaDB> {
        let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
        silva.init().await.unwrap();
        // r3a = rowid 1 (VIEJO), r3b = rowid 2 (RECIENTE) — orden de insercion.
        // Ambos contienen 'gammax' como substring (FTS no los encuentra por token).
        silva.upsert_node("r3a", "lesson", "xxgammax viejo", "{}").await.unwrap();
        silva.upsert_node("r3b", "lesson", "xxgammax reciente", "{}").await.unwrap();
        silva
    }

    // ── U-KERNEL-COLGADO-R3 (TL): una consulta gigante se acota y NO cuelga `search` ──
    // MUTACION: quitar .take(QUERY_MAX_TERMS)/.take(QUERY_MAX_CHARS) de sanitize_fts_query
    // deja a la consulta (480 000 terminos) sin terminar en el plazo -> este test en rojo.
    #[tokio::test(flavor = "multi_thread")]
    async fn una_consulta_gigante_se_acota_y_no_cuelga_search() {
        let silva = silva_con_nodos().await;
        silva.upsert_node("r3c", "lesson", "alfa beta gamma delta", "{}").await.unwrap();
        let gigante = "alfa beta gamma delta ".repeat(120_000);
        let s2 = silva.clone();
        let h = tokio::spawn(async move { s2.search(&gigante, 10, None).await });
        let r = tokio::time::timeout(std::time::Duration::from_secs(20), h).await;
        assert!(r.is_ok(), "search con una consulta de 2,6 MB no termino en 20 s: la consulta no esta acotada");
        let ids: Vec<String> = r.unwrap().unwrap().unwrap().iter().map(|g| g.id.clone()).collect();
        assert!(ids.contains(&"r3c".to_string()), "la consulta acotada debe seguir encontrando el nodo: {:?}", ids);
    }

    // ── U-KERNEL-COLGADO-R3 (c.1): sin LIKE de respaldo con 2+ terminos ──
    // MUTACION: reponer el LIKE para consultas de 2+ terminos deja este test en
    // rojo ('%gammax aqui%' matchea 'xxgammax aqui' por substring).
    #[tokio::test(flavor = "multi_thread")]
    async fn con_dos_terminos_y_fts_vacio_no_hay_like_de_respaldo() {
        let silva = silva_con_nodos().await;
        let r = silva.search("gammax aqui", 10, None).await.unwrap();
        assert!(
            r.is_empty(),
            "con >=2 terminos y FTS vacio el LIKE de respaldo debe omitirse: {:?}",
            r.iter().map(|g| g.id.clone()).collect::<Vec<_>>()
        );
    }

    // ── U-KERNEL-COLGADO-R3 (c.2): el LIKE se acota a la ventana de rowids ──
    // MUTACION: quitar la condicion rowid <= ?2 del LIKE deja este test en rojo
    // (sin ventana, el LIKE encontraria 'xxgammax aqui' = 1 resultado).
    #[tokio::test(flavor = "multi_thread")]
    async fn la_ventana_del_like_encuentra_el_dato_reciente_y_no_el_viejo() {
        let silva = silva_con_nodos().await;
        let r = silva.search_impl("gammax", 10, None, 1).await.unwrap();
        let ids: Vec<String> = r.iter().map(|g| g.id.clone()).collect();
        assert!(
            ids.contains(&"r3b".to_string()),
            "el dato RECIENTE (r3b, rowid 2) debe encontrarse con ventana 1: {:?}",
            ids
        );
        assert!(
            !ids.contains(&"r3a".to_string()),
            "el dato VIEJO (r3a, rowid 1) esta FUERA de la ventana: {:?}",
            ids
        );
        // U-TEST-VENTANA-LIKE: la SEGUNDA condicion rowid (rama con filtro
        // de tipos) tampoco tenia test que la matara, y esa rama ni
        // ejecutaba (faltaban los parametros ?3..). Con tipos, ventana 1:
        // solo el reciente, sin error.
        let r = silva.search_impl("gammax", 10, Some(&["lesson"]), 1).await.unwrap();
        let ids: Vec<String> = r.iter().map(|g| g.id.clone()).collect();
        assert_eq!(ids, vec!["r3b".to_string()], "rama con tipos: solo el reciente en ventana");
        // Tipo que no casa: vacio, no error ni el viejo.
        let r = silva.search_impl("gammax", 10, Some(&["note"]), 10).await.unwrap();
        assert!(r.is_empty(), "tipo sin coincidencia debe dar vacio: {:?}", r.iter().map(|g| g.id.clone()).collect::<Vec<_>>());
    }
}

/// D5 (OPORTUNIDADES-LOGS): recall léxico multilingüe en silva. Antes el
/// chino sin espacios era un token FTS gigante (subfrase = 0 resultados) y
/// el hindi se indexaba en fragmentos; ahora índice y consulta comparten
/// el tokenizador Unicode (bigramas CJK, hindi entero, árabe sin harakat).
#[cfg(test)]
mod d5_tokenizer_tests {
    use super::super::SilvaDB;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_encuentra_subfrases_en_ar_zh_hi_es_en() {
        let db = SilvaDB::in_memory().await.unwrap();
        let casos: &[(&str, &str, &str)] = &[
            // (id, documento, consulta-subfrase)
            ("es", "la lechuza vigila siempre la memoria de la familia", "lechuza vigila memoria"),
            ("en", "the owl always watches over the family memory", "owl watches memory"),
            ("ar", "البومة تراقب دائما ذاكرة العائلة", "البومة تراقب ذاكرة"),
            // Árabe vocalizado en la consulta, sin vocalizar en el documento.
            ("ar2", "المكتبة تفتح أيام السبت حتى وقت متأخر", "ٱلْمَكْتَبَةُ تَفْتَحُ ٱلسَّبْتِ"),
            ("zh", "猫头鹰始终守护着家庭的记忆", "猫头鹰守护记忆"),
            ("zh2", "图书馆星期六开到很晚", "星期六开到"),
            ("hi", "उल्लू हमेशा परिवार की स्मृति की रक्षा करता है", "उल्लू स्मृति रक्षा"),
            ("hi2", "ट्रेन सुबह स्टेशन पर पहुँचती है", "ट्रेन स्टेशन"),
        ];
        for (id, doc, _) in casos {
            db.upsert_node(id, "note", doc, "{}").await.unwrap();
        }
        // Distractores en las mismas escrituras.
        db.upsert_node("dx1", "note", "狗在房子的花园里睡觉", "{}").await.unwrap();
        db.upsert_node("dx2", "note", "कुत्ता घर के बगीचे में सोता है", "{}").await.unwrap();
        db.upsert_node("dx3", "note", "الكلب ينام في حديقة المنزل", "{}").await.unwrap();

        for (id, _, consulta) in casos {
            let r = db.search(consulta, 5, None).await.unwrap();
            let ids: Vec<&str> = r.iter().map(|n| n.id.as_str()).collect();
            assert!(
                ids.contains(id),
                "consulta {consulta:?} debe encontrar {id}; resultados={ids:?}"
            );
        }
    }

    /// Cierre 2.1 (U98): pregunta en lenguaje normal con palabras que el
    /// nodo diana NO contiene («zorro») debe encontrarlo igual (OR) y
    /// BM25 debe ponerlo antes que un nodo que solo casa un término.
    /// Con AND esta consulta daba 0 resultados.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_or_encuentra_diana_con_terminos_ausentes_y_bm25_ordena() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("diana", "note", "la lechuza vigila siempre la memoria de la familia", "{}").await.unwrap();
        db.upsert_node("parcial", "note", "la memoria del tren de la mañana", "{}").await.unwrap();
        db.upsert_node("ajeno", "note", "el perro duerme en el jardín de la casa", "{}").await.unwrap();

        let r = db.search("¿qué lechuza vigila la memoria del zorro?", 5, None).await.unwrap();
        let ids: Vec<&str> = r.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids.first(), Some(&"diana"), "diana primero por BM25: {ids:?}");
        assert!(ids.contains(&"parcial"), "un término basta para entrar: {ids:?}");
        assert!(!ids.contains(&"ajeno"), "sin términos casados no entra: {ids:?}");

        // Vacías EN fuera: «the/of/and» no deben arrastrar nodos ingleses
        // que no casan ningún término con contenido.
        db.upsert_node("en-diana", "note", "the owl watches over the family", "{}").await.unwrap();
        db.upsert_node("en-ajeno", "note", "the dog sleeps in the garden of the house", "{}").await.unwrap();
        let r = db.search("what does the owl watch over the family", 5, None).await.unwrap();
        let ids: Vec<&str> = r.iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"en-diana"), "EN diana: {ids:?}");
        assert!(!ids.contains(&"en-ajeno"), "las vacías EN no arrastran: {ids:?}");
    }

    /// Migración v30 → v31: una base con el índice viejo (texto crudo,
    /// porter unicode61 sin tokenchars) se reindexa al abrir y la subfrase
    /// china/hindi pasa a encontrarse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn migracion_v31_reindexa_base_v30() {
        let dir = std::env::temp_dir().join(format!(
            "tylluan-d5-v31-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("silva.db");
        {
            // Base v30 realista: se crea con el esquema completo actual y
            // se degrada solo el índice a como lo dejaba el kernel v30
            // (porter unicode61 sin tokenchars, texto crudo indexado) con
            // user_version=30. Un nodes mínimo sintético no vale: el resto
            // del esquema v30 (índices/columnas) no existiría.
            let db = SilvaDB::open(path.to_str().unwrap()).unwrap();
            db.init().await.unwrap();
            for (id, content) in [
                ("zh", "猫头鹰始终守护着家庭的记忆"),
                ("hi", "उल्लू हमेशा परिवार की स्मृति की रक्षा करता है"),
                ("es", "la lechuza vigila siempre la memoria"),
            ] {
                db.upsert_node(id, "note", content, "{}").await.unwrap();
            }
            drop(db);
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "DROP TABLE nodes_fts;
                 CREATE VIRTUAL TABLE nodes_fts USING fts5(
                     id UNINDEXED, content, metadata,
                     content=nodes, content_rowid=rowid,
                     tokenize='porter unicode61'
                 );
                 INSERT INTO nodes_fts(nodes_fts) VALUES('rebuild');
                 PRAGMA user_version = 30;",
            )
            .unwrap();
        }
        let db = SilvaDB::open(path.to_str().unwrap()).unwrap();
        db.init().await.unwrap();
        for (consulta, esperado) in [
            ("猫头鹰守护记忆", "zh"),
            ("उल्लू स्मृति रक्षा", "hi"),
            ("lechuza vigila memoria", "es"),
        ] {
            let r = db.search(consulta, 5, None).await.unwrap();
            let ids: Vec<&str> = r.iter().map(|n| n.id.as_str()).collect();
            assert!(
                ids.contains(&esperado),
                "tras migrar a v31, {consulta:?} debe encontrar {esperado}; resultados={ids:?}"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod active_tests {
    use crate::memory::silva::SilvaDB;

    const Q: [f32; 3] = [1.0, 0.0, 0.0];

    async fn db() -> SilvaDB {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("texto", "memory", "la lechuza vigila", "{}").await.unwrap();
        db.upsert_node("vector", "concept", "otra cosa distinta", "{}").await.unwrap();
        db.save_embedding("vector", &Q, "t", None).await.unwrap();
        db
    }

    async fn ids(db: &SilvaDB, limit: usize, visible: fn(Option<&str>) -> bool) -> Vec<String> {
        let found = db.search_hybrid_active_for("lechuza", Some(&Q), limit, visible).await;
        found.unwrap().into_iter().map(|(n, _)| n.id).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn el_texto_pesa_mas_que_los_vectores() {
        let db = db().await;
        assert_eq!(ids(&db, 5, |_| true).await, ["texto", "vector"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lo_archivado_no_ocupa_hueco() {
        let db = db().await;
        db.conn.lock().await
            .execute("UPDATE nodes SET lifecycle_state='archived' WHERE id='texto'", [])
            .unwrap();
        assert_eq!(ids(&db, 1, |_| true).await, ["vector"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lo_ajeno_no_ocupa_hueco() {
        let db = db().await;
        db.conn.lock().await
            .execute("UPDATE nodes SET owner_scope='ajeno' WHERE id='texto'", [])
            .unwrap();
        assert_eq!(ids(&db, 1, |scope| scope != Some("ajeno")).await, ["vector"]);
    }
}
