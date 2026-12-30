use anyhow::Result;
use rusqlite::params;
use std::collections::HashMap;
use tracing::{info, warn};

use super::{GraphNode, ThinkAnalysis};

impl super::SilvaDB {
    /// Find clusters of connected nodes (communities) using the Semantic Louvain algorithm.
    /// This combines explicit edges with semantic proximity from embeddings.
    pub async fn find_clusters(&self, min_size: usize) -> Result<Vec<Vec<String>>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();

            // 1. Fetch only relevant nodes with embeddings (Sovereign Relevance Window)
            let mut stmt = conn.prepare(
                "SELECT n.id, e.embedding 
                 FROM nodes n
                 JOIN node_embeddings e ON n.id = e.node_id
                 ORDER BY n.weight DESC, n.updated_at DESC
                 LIMIT 500"
            )?;

            let mut embeddings = HashMap::new();
            let mut active_node_ids = Vec::new();

            let emb_rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let data: Vec<u8> = row.get(1)?;
                let f32_vec: Vec<f32> = data.chunks_exact(4)
                    .map(|c| f32::from_le_bytes(c.try_into().expect("chunk should be exactly 4 bytes")))
                    .collect();
                Ok((id, f32_vec))
            })?;

            for row in emb_rows {
                let (id, vec) = row?;
                active_node_ids.push(id.clone());
                embeddings.insert(id, vec);
            }

            if active_node_ids.is_empty() { return Ok(Vec::new()); }

            // 2. Build Weighted Graph with ALL existing node IDs
            let mut stmt_all = conn.prepare("SELECT id FROM nodes")?;
            let all_node_ids: Vec<String> = stmt_all.query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let mut graph = crate::memory::louvain::WeightedGraph::new(all_node_ids);

            // 3. Add Explicit Edges (from SilvaDB edges table)
            let mut stmt_edges = conn.prepare("SELECT source, target, weight FROM edges")?;
            let edges = stmt_edges.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, f64>(2)?))
            })?;
            for edge_res in edges {
                let (s, t, w) = edge_res?;
                graph.add_edge(&s, &t, w);
            }

            // 4. Add Semantic Edges (Similarity Enrichment)
            for i in 0..active_node_ids.len() {
                for j in i + 1..active_node_ids.len() {
                    let id_a = &active_node_ids[i];
                    let id_b = &active_node_ids[j];

                    let vec_a = &embeddings[id_a];
                    let vec_b = &embeddings[id_b];

                    let sim = crate::memory::cosine::cosine_similarity(vec_a, vec_b);
                    if sim > 0.85 {
                        graph.add_edge(id_a, id_b, sim as f64);
                    }
                }
            }

            // 5. Run Louvain Discovery
            let partition = graph.find_communities();

            // 6. Persist results in node_communities
            conn.execute("DELETE FROM node_communities", [])?;
            let mut stmt = conn.prepare("INSERT INTO node_communities (node_id, cluster_id) VALUES (?, ?)")?;
            for (id, cluster_id) in &partition {
                stmt.execute(params![id, *cluster_id as i64])?;
            }

            // 7. Update nodes.cluster_id for IVF index
            for (node_id, &comm) in &partition {
                conn.execute(
                    "UPDATE nodes SET cluster_id = ?1 WHERE id = ?2",
                    params![comm.to_string(), node_id],
                ).map_err(|e| warn!("🌲 Failed to set cluster_id for '{}': {}", node_id, e)).ok();
            }

            // 8. Compute and store cluster centroids (IVF Materialization)
            let mut cluster_sums: HashMap<usize, Vec<f32>> = HashMap::new();
            let mut cluster_counts: HashMap<usize, usize> = HashMap::new();

            for (node_id, &comm) in &partition {
                if let Some(vec) = embeddings.get(node_id) {
                    let sum = cluster_sums.entry(comm).or_insert_with(|| vec![0.0; vec.len()]);
                    for (i, val) in vec.iter().enumerate() {
                        sum[i] += val;
                    }
                    *cluster_counts.entry(comm).or_insert(0) += 1;
                }
            }

            let mut stmt_centroid = conn.prepare(
                "INSERT OR REPLACE INTO cluster_centroids (cluster_id, centroid_vector, model_id) VALUES (?, ?, ?)"
            )?;
            let model_id = "default";

            for (comm, sum) in cluster_sums.iter() {
                let count = *cluster_counts.get(comm).unwrap_or(&1) as f32;
                let centroid: Vec<u8> = sum.iter()
                    .flat_map(|v| (v / count).to_le_bytes())
                    .collect();
                stmt_centroid.execute(params![comm.to_string(), centroid, model_id])
                    .map_err(|e| warn!("🌲 Failed to store centroid for cluster '{}': {}", comm, e)).ok();
            }

            info!("🔬 IVF Index materialized: {} clusters, {} centroids stored", 
                  cluster_sums.len(), cluster_sums.len());

            // 9. Group by cluster ID and filter by min_size
            let mut groups: HashMap<usize, Vec<String>> = HashMap::new();
            for (id, &comm) in &partition {
                groups.entry(comm).or_default().push(id.clone());
            }

            let results: Vec<Vec<String>> = groups.into_values()
                .filter(|v| v.len() >= min_size)
                .collect();

            Ok(results)
        })
    }

    /// BLOQUE C: Deep graph analysis (Communities, Hubs, Bridges)
    pub async fn analyze_graph_deep(&self) -> Result<serde_json::Value> {
        let nodes = self.get_all_nodes().await?;
        let edges_json = self.get_all_edges().await?;

        let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let edges: Vec<(String, String)> = edges_json.iter().map(|e| {
            (e["source"].as_str().unwrap_or("").to_string(), 
             e["target"].as_str().unwrap_or("").to_string())
        }).collect();

        // 1. Communities (Louvain)
        let mut graph = crate::memory::louvain::WeightedGraph::new(node_ids.clone());
        for (s, t) in &edges {
            graph.add_edge(s, t, 1.0);
        }
        let communities = graph.find_communities();

        // 2. Hubs (Local PageRank). Warm-start optimization (I-5): when a
        // cached score snapshot exists, the initial vector is already close to
        // the fixed point, so fewer iterations converge. Cold runs (no cache:
        // first call or after restart) keep the full 15 iterations.
        let warm = self.pagerank_cache.lock().map(|c| c.is_some()).unwrap_or(false);
        let iterations = if warm { 5 } else { 15 };
        let pr = self.calculate_pagerank_internal(&node_ids, &edges, iterations, 0.85);
        let mut hub_list: Vec<_> = pr.into_iter().collect();
        hub_list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let hubs: Vec<_> = hub_list.into_iter().take(10).map(|(id, score)| {
            serde_json::json!({ "id": id, "score": score })
        }).collect();

        Ok(serde_json::json!({
            "communities": communities,
            "hubs": hubs,
            "stats": {
                "nodes": nodes.len(),
                "edges": edges.len()
            }
        }))
    }

    /// Returns the subset of `ids` that exist as real node IDs in `nodes`.
    /// Used by callers (e.g. ppr's seed validation) that need to distinguish
    /// "the ID doesn't exist at all" from "it exists but has no connections" --
    /// a distinction this crate's callers otherwise had no way to make, since
    /// personalized_pagerank_local's own BFS treats an unresolved seed and an
    /// isolated real node identically (both just never expand the frontier).
    pub async fn existing_node_ids(&self, ids: &[String]) -> Result<std::collections::HashSet<String>> {
        if ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut found = std::collections::HashSet::new();
            for chunk in ids.chunks(100) {
                let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let query = format!("SELECT id FROM nodes WHERE id IN ({placeholders})");
                let mut stmt = conn.prepare(&query)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(chunk.iter()))?;
                while let Some(row) = rows.next()? {
                    found.insert(row.get::<_, String>(0)?);
                }
            }
            Ok(found)
        })
    }

    /// TAREA 1 — Implementar silva.rs:personalized_pagerank_local() (R11-4)
    pub async fn personalized_pagerank_local(
        &self,
        seed_ids: &[String],
        alpha: f64,
        iterations: u32,
        top_k: usize,
    ) -> Result<Vec<(String, f64)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();

            // 1. BFS to load local subgraph up to 2 hops
            let mut visited = std::collections::HashSet::new();
            for seed in seed_ids {
                visited.insert(seed.clone());
                if visited.len() >= 200 {
                    break;
                }
            }
            let mut current_frontier = seed_ids.to_vec();

            for _depth in 0..2 {
                if current_frontier.is_empty() || visited.len() >= 200 {
                    break;
                }

                let mut next_frontier = Vec::new();
                for chunk in current_frontier.chunks(50) {
                    let placeholders = std::iter::repeat_n("?", chunk.len())
                        .collect::<Vec<_>>()
                        .join(",");
                    let edges_query = format!(
                        "SELECT source, target FROM edges WHERE source IN ({placeholders}) OR target IN ({placeholders})"
                    );
                    let mut stmt = conn.prepare(&edges_query)?;
                    let mut rows = stmt.query(rusqlite::params_from_iter(chunk.iter().chain(chunk.iter())))?;
                    while let Some(row) = rows.next()? {
                        let src: String = row.get(0)?;
                        let tgt: String = row.get(1)?;

                        for node in [&src, &tgt] {
                            if !visited.contains(node)
                                && visited.len() < 200 {
                                    visited.insert(node.clone());
                                    next_frontier.push(node.clone());
                                }
                        }
                    }
                }
                current_frontier = next_frontier;
            }

            if visited.is_empty() {
                return Ok(Vec::new());
            }

            let nodes_vec: Vec<String> = visited.into_iter().collect();
            let nodes_set: std::collections::HashSet<String> = nodes_vec.iter().cloned().collect();

            // 2. Fetch edges between nodes in the subgraph
            let mut edges = Vec::new();
            for chunk in nodes_vec.chunks(50) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let query = format!("SELECT source, target FROM edges WHERE source IN ({placeholders})");
                let mut stmt = conn.prepare(&query)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(chunk))?;
                while let Some(row) = rows.next()? {
                    let src: String = row.get(0)?;
                    let tgt: String = row.get(1)?;
                    if nodes_set.contains(&tgt) {
                        edges.push((src, tgt));
                    }
                }
            }

            // Find active seeds present in subgraph
            let seeds_in_subgraph: Vec<String> = seed_ids
                .iter()
                .filter(|id| nodes_set.contains(*id))
                .cloned()
                .collect();

            let seeds = if seeds_in_subgraph.is_empty() {
                nodes_vec.clone()
            } else {
                seeds_in_subgraph
            };

            // 3. Initialize scores
            let mut scores: HashMap<String, f64> = nodes_vec.iter().map(|id| (id.clone(), 0.0)).collect();
            let initial_score = 1.0 / seeds.len() as f64;
            for seed in &seeds {
                if let Some(score) = scores.get_mut(seed) {
                    *score = initial_score;
                }
            }

            // 4. Calculate out-degrees and incoming neighbors
            let mut out_degree: HashMap<String, usize> = HashMap::new();
            let mut incoming_neighbors: HashMap<String, Vec<String>> = HashMap::new();
            for id in &nodes_vec {
                out_degree.insert(id.clone(), 0);
                incoming_neighbors.insert(id.clone(), Vec::new());
            }
            for (s, t) in &edges {
                *out_degree.entry(s.clone()).or_insert(0) += 1;
                incoming_neighbors.entry(t.clone()).or_default().push(s.clone());
            }

            // 5. Power iterations
            for _ in 0..iterations {
                let mut next_scores = HashMap::new();
                let mut dangling_sum = 0.0;
                for id in &nodes_vec {
                    if *out_degree.get(id).unwrap_or(&0) == 0 {
                        dangling_sum += scores[id];
                    }
                }

                for v in &nodes_vec {
                    let mut incoming_sum = 0.0;
                    if let Some(neighbors) = incoming_neighbors.get(v) {
                        for u in neighbors {
                            let deg = out_degree[u];
                            if deg > 0 {
                                incoming_sum += scores[u] / deg as f64;
                            }
                        }
                    }

                    let is_seed = seeds.contains(v);
                    let base = if is_seed {
                        (1.0 - alpha) / seeds.len() as f64
                    } else {
                        0.0
                    };

                    let dangling_share = if is_seed {
                        alpha * dangling_sum / seeds.len() as f64
                    } else {
                        0.0
                    };

                    let score_v = base + dangling_share + alpha * incoming_sum;
                    next_scores.insert(v.clone(), score_v);
                }
                scores = next_scores;
            }

            // 6. Exclude seeds and return sorted desc top_k
            let mut results: Vec<(String, f64)> = scores
                .into_iter()
                .filter(|(id, _)| !seed_ids.contains(id))
                .collect();

            results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            results.truncate(top_k);

            Ok(results)
        })
    }

    fn calculate_pagerank_internal(
        &self,
        node_ids: &[String],
        edges: &[(String, String)],
        iterations: usize,
        damping: f64,
    ) -> HashMap<String, f64> {
        let n = node_ids.len();
        if n == 0 {
            // Graph is empty: nothing to rank. Drop any stale snapshot so the
            // next (non-empty) run starts cold instead of warming from a graph
            // that no longer exists.
            if let Ok(mut cache) = self.pagerank_cache.lock() {
                *cache = None;
            }
            return HashMap::new();
        }

        // Warm-start: reuse the previous run's scores for nodes that still
        // exist, uniform 1/n only for brand-new nodes. When the graph changed
        // little, the initial vector is already close to the fixed point, so
        // fewer iterations suffice (caller picks max_iterations accordingly).
        let cached = self.pagerank_cache.lock().ok().and_then(|c| c.clone());
        let mut pr: HashMap<String, f64> = match cached {
            Some(prev) => node_ids
                .iter()
                .map(|id| (id.clone(), prev.get(id).copied().unwrap_or(1.0 / n as f64)))
                .collect(),
            None => node_ids
                .iter()
                .map(|id| (id.clone(), 1.0 / n as f64))
                .collect(),
        };
        let mut out_degree: HashMap<String, usize> = HashMap::new();
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();

        for (s, t) in edges {
            if node_ids.contains(s) && node_ids.contains(t) {
                adj.entry(s.clone()).or_default().push(t.clone());
                *out_degree.entry(s.clone()).or_insert(0) += 1;
            }
        }

        for _ in 0..iterations {
            let mut next_pr: HashMap<String, f64> = node_ids.iter().map(|id| (id.clone(), (1.0 - damping) / n as f64)).collect();
            let mut dangling_sum = 0.0;

            for id in node_ids {
                if *out_degree.get(id).unwrap_or(&0) == 0 {
                    dangling_sum += pr[id];
                } else if let Some(neighbors) = adj.get(id) {
                    for neighbor in neighbors {
                        if let Some(score) = next_pr.get_mut(neighbor) {
                            *score += damping * pr[id] / out_degree[id] as f64;
                        }
                    }
                }
            }

            for id in node_ids {
                if let Some(score) = next_pr.get_mut(id) {
                    *score += damping * dangling_sum / n as f64;
                }
            }

            pr = next_pr;
        }

        // Persist the snapshot for the next warm-started run.
        if let Ok(mut cache) = self.pagerank_cache.lock() {
            *cache = Some(pr.clone());
        }

        pr
    }

    /// Generate a summary for a cluster of nodes.
    pub async fn generate_cluster_summary(&self, node_ids: &[String]) -> Result<String> {
        if node_ids.is_empty() {
            return Ok("No nodes provided.".into());
        }

        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let placeholders: Vec<String> = node_ids.iter().map(|_| "?".to_string()).collect();
            let sql = format!(
                "SELECT type, content FROM nodes WHERE id IN ({})",
                placeholders.join(",")
            );

            let mut stmt = conn.prepare(&sql)?;
            let refs: Vec<&dyn rusqlite::types::ToSql> = node_ids.iter().map(|n| n as &dyn rusqlite::types::ToSql).collect();
            let rows = stmt.query_map(refs.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;

            let mut by_type: HashMap<String, Vec<String>> = HashMap::new();
            for row in rows.flatten() {
                by_type.entry(row.0).or_default().push(row.1);
            }

            let mut summary = String::new();
            summary.push_str("## Cluster Summary\n\n");

            for (node_type, contents) in by_type.iter() {
                summary.push_str(&format!("### {} ({} items)\n", node_type, contents.len()));
                for content in contents.iter().take(3) {
                    let preview = if content.len() > 80 {
                        format!("{}...", content.chars().take(80).collect::<String>())
                    } else {
                        content.clone()
                    };
                    summary.push_str(&format!("- {preview}\n"));
                }
                if contents.len() > 3 {
                    summary.push_str(&format!("  ... and {} more\n", contents.len() - 3));
                }
                summary.push('\n');
            }

            let edge_placeholders: Vec<String> = node_ids.iter().map(|_| "?".to_string()).collect();
            let edge_sql = format!(
                "SELECT type, COUNT(*) as cnt FROM edges WHERE source IN ({}) OR target IN ({}) GROUP BY type",
                edge_placeholders.join(","), edge_placeholders.join(",")
            );

            if let Ok(mut edge_stmt) = conn.prepare(&edge_sql) {
                let edge_refs: Vec<&dyn rusqlite::types::ToSql> = node_ids.iter()
                    .chain(node_ids.iter())
                    .map(|n| n as &dyn rusqlite::types::ToSql)
                    .collect();
                if let Ok(edge_rows) = edge_stmt.query_map(edge_refs.as_slice(), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                }) {
                    summary.push_str("### Relationships\n");
                    for row in edge_rows.flatten() {
                        summary.push_str(&format!("- {}: {} connections\n", row.0, row.1));
                    }
                }
            }
            Ok(summary)
        })
    }

    /// IVF Autobuild: builds cluster centroids from node_embeddings when:
    ///   - embedding count > IVF_MIN_VECTORS (50)
    ///   - cluster_centroids table is empty
    ///
    /// Returns IvfBuildResult with skipped=true if conditions are not met.
    pub async fn consolidate_ivf_index(&self) -> anyhow::Result<IvfBuildResult> {
        let active_dim = self.active_embedding_dim();
        self.consolidate_ivf_index_with(active_dim, |vectors, nlist| {
            crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
        })
        .await
    }

    /// IVF-DIMS: dimension de salida del modelo de embeddings ACTIVO (el motor denso instalado,
    /// la misma fuente que usa el reindexador). `None` si no hay motor instalado (p.ej. tests):
    /// quien construye cae entonces a la dimension del primer vector y lo avisa, de modo que
    /// mezclar dimensiones nunca vuelve a panicar incluso sin fuente.
    pub(crate) fn active_embedding_dim(&self) -> Option<usize> {
        self.dense_engine_ref().map(|eng| eng.dimension() as usize)
    }

    /// Igual que [`Self::consolidate_ivf_index`] con el calculo de centroides inyectable (los tests lo
    /// ralentizan para comprobar que la conexion NO esta retenida mientras se calcula) y con la
    /// dimension activa inyectable (los tests fijan una para comprobar que el indice se construye
    /// con la dim del modelo activo y no con la del primer vector).
    ///
    /// Tres fases: (1) bajo el candado de la conexion, decidir si hace falta reconstruir y leer los
    /// vectores; (2) SIN candado, el k-means (en produccion el 15-dic 12:57Z tardo 156 s con 19.000
    /// vectores y, retenida la conexion unica de silva, el servidor no contesto 160 s); (3) bajo el
    /// candado, guardar centroides y contador. El almacen mmap se escribe sin candado.
    pub(crate) async fn consolidate_ivf_index_with<F>(
        &self,
        active_dim: Option<usize>,
        compute: F,
    ) -> anyhow::Result<IvfBuildResult>
    where
        F: FnOnce(&[Vec<f32>], u32) -> (Vec<Vec<f32>>, Vec<u32>) + Send,
    {
        use crate::memory::ivf_index::IVFOptions;

        enum Loaded {
            Skip(IvfBuildResult),
            Vectors(Vec<String>, Vec<Vec<f32>>, usize),
        }

        let _build = self.index_build_lock.lock().await;
        let start = std::time::Instant::now();
        const IVF_MIN_VECTORS: usize = 50;

        // FASE 1 (con candado, corta): decidir y leer los vectores.
        let loaded = tokio::task::block_in_place(|| -> anyhow::Result<Loaded> {
            let conn = self.conn.blocking_lock();

            // 1. Check if centroids already exist AND .fjv1 file already exists -> skip
            let centroid_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM cluster_centroids",
                [],
                |r| r.get(0),
            ).unwrap_or(0);

            let fjv1_exists = self.mmap_path.as_ref().map(|p| p.exists()).unwrap_or(false);

            if centroid_count > 0 && fjv1_exists {
                // IVF-DIMS: dimension con la que se construyo el indice la ultima vez. Si el
                // operador cambio de modelo de embeddings (la dim activa difiere), el indice
                // esta viejo: los vectores que el reindexador pase al modelo nuevo deben
                // volver a entrar. Un almacen previo sin esta clave se reconstruye una vez.
                let built_dim: Option<i64> = conn.query_row(
                    "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_built_dim_v1'",
                    [],
                    |r| r.get(0),
                ).ok();

                // Misma poblacion que la carga de abajo: contar tambien las anclas daria
                // el indice por viejo en cada arranque cuando superan el 10 %.
                // IVF-DIMS: si conocemos la dimension activa, contamos SOLO los vectores de
                // esa dimension (misma poblacion que ivf_last_build_count_v2, que se guarda ya
                // filtrado). IVF-DIMS3 (MEDIO 2): sin motor (active_dim None) se cuenta la
                // dimension YA CONSTRUIDA (built_dim): contar el total contra el recuento de
                // una sola dimension dava rebuild continuo en cada ciclo. Sin built_dim
                // (almacen previo a IVF-DIMS) se cuenta el total, como antes.
                let count_dim: Option<i64> = active_dim.map(|d| d as i64).or(built_dim);
                let current_embeddings: i64 = match count_dim {
                    Some(dim) => conn.query_row(
                        "SELECT COUNT(*) FROM node_embeddings ne JOIN nodes n ON n.id = ne.node_id \
                         WHERE n.type NOT IN ('routing_anchor', 'routing_anchor_archived') \
                         AND (LENGTH(ne.embedding) / 4) = ?1",
                        params![dim],
                        |r| r.get(0),
                    ).unwrap_or(0),
                    None => conn.query_row(
                        "SELECT COUNT(*) FROM node_embeddings ne JOIN nodes n ON n.id = ne.node_id \
                         WHERE n.type NOT IN ('routing_anchor', 'routing_anchor_archived')",
                        [],
                        |r| r.get(0),
                    ).unwrap_or(0),
                };
                let last_build_count: i64 = conn.query_row(
                    "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_last_build_count_v2'",
                    [],
                    |r| r.get(0),
                ).unwrap_or(0);

                let dim_changed = match (active_dim, built_dim) {
                    (Some(now), Some(before)) => now as i64 != before,
                    (Some(_), None) => true,
                    (None, _) => false,
                };

                // _v2: un almacen anterior (contado con anclas) no tiene la clave y
                // por tanto se reconstruye una vez al actualizar.
                // ADR-012 guard: a significant shrink means embeddings were
                // purged (prune_dead_nodes, lifecycle-archiving, delete_node)
                // while the .fjv1 still references ghost vectors.
                let purged = current_embeddings < last_build_count - (last_build_count / 3);
                let is_stale = last_build_count == 0
                    || current_embeddings > last_build_count + (last_build_count / 10)
                    || purged
                    || dim_changed;

                if !is_stale {
                    return Ok(Loaded::Skip(IvfBuildResult {
                        n_centroids: centroid_count as usize,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        skipped: true,
                    }));
                }

                info!("🔬 IVF stale: {} embeddings vs {} at last build, dim_changed={} — forcing rebuild",
                      current_embeddings, last_build_count, dim_changed);
                let _ = conn.execute("DELETE FROM cluster_centroids", []);
                // IVF-DIMS3 (ALTO 2, regresion del ALTO 3 de la 2a pasada): el almacen viejo
                // SIGUE SIRVIENDO durante el k-means (en produccion tardo 156 s con 19.000
                // vectores; soltarlo al empezar dejaba las consultas en lineal sobre 5000 de
                // 19000). Se suelta en el recreate (mas abajo), salvo casos en que el indice
                // viejo esta activamente malo y conviene soltarlo ya.
                // IVF-AJUSTE (TL 30-dic): built_dim ausente NO es dim cambiada. En el primer
                // arranque tras actualizar no existe la clave ivf_built_dim_v1 y el almacen
                // cargado puede ser valido con la dim activa: soltarlo al empezar dejaba las
                // consultas en lineal durante todo el k-means. El rebuild se fuerza igual
                // (dim_changed sigue en is_stale); el almacen viejo solo se suelta ya si hay
                // purga o si la dim REAL del store cargado difiere de la activa (vectores de
                // la dim vieja que la busqueda IVF no puede comparar bien).
                let store_dim_bad = {
                    let guard = self.mmap_store.read().unwrap_or_else(|poisoned| poisoned.into_inner());
                    match (active_dim, guard.as_ref()) {
                        (Some(a), Some(store)) => store.dim() as usize != a,
                        _ => false,
                    }
                };
                if purged || store_dim_bad {
                    *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                    *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                }
                if let Some(ref p) = self.mmap_path {
                    let _ = std::fs::remove_file(p);
                }
            }

            if fjv1_exists {
                info!("🔬 IVF: .fjv1 missing but centroids in SQLite — regenerating mmap store");
            }

            // 2. Load all embeddings
            // BUSQUEDA-FIX (TL 29-dic): las anclas se excluyen AL CONSTRUIR el
            // indice — el almacen IVF no debe llevar vectores que el recuerdo
            // no debe ver (en produccion 2000 routing_anchor_archived
            // re-embebidos). node_embeddings no guarda el tipo: se une con
            // nodes. El contador ivf_last_build_count queda con los vectores
            // que entran al almacen (los filtrados).
            // IVF-DIMS2 (MEDIO): el filtro de dimension va EN EL SQL (LENGTH del blob), no
            // despues del LIMIT: con mas de 100000 filas el LIMIT cortaba antes de filtrar y
            // los vectores del modelo nuevo podian quedar fuera de la ventana. Sin dimension
            // activa no se puede filtrar en SQL; alla se filtra en Rust (dim mayoritaria).
            let dim_clause = match active_dim {
                Some(d) => format!(" AND LENGTH(ne.embedding) = {}", (d as i64) * 4),
                None => String::new(),
            };
            let load_sql = format!(
                "SELECT ne.node_id, ne.embedding FROM node_embeddings ne \
                 JOIN nodes n ON n.id = ne.node_id \
                 WHERE n.type NOT IN ('routing_anchor', 'routing_anchor_archived'){} LIMIT 100000",
                dim_clause
            );
            let mut stmt = conn.prepare(&load_sql)?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let blob: Vec<u8> = row.get(1)?;
                Ok((id, blob))
            })?;

            let mut node_ids: Vec<String> = Vec::new();
            let mut vectors: Vec<Vec<f32>> = Vec::new();
            for row in rows.flatten() {
                let (id, blob) = row;
                if blob.len() < 4 { continue; }
                let v: Vec<f32> = blob.chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                node_ids.push(id);
                vectors.push(v);
            }

            // IVF-DIMS: construir SOLO con vectores de la dimension del modelo activo. El
            // k-means toma dim = vectors[0].len() e indexa vectors[v][d] para d en 0..dim; con
            // dos tamanos (cambiar de modelo) un vector mas corto desborda (E5: 5/5 abort).
            // Filtramos por la dimension activa (motor -> None si no hay motor instalado); sin
            // fuente caemos a la dimension del primero y avisamos, asi mezclar dimensiones nunca
            // vuelve a panicar. Los excluidos vuelven a entrar cuando el reindexador los pasa al
            // modelo activo (la dim activa cambio -> dim_changed -> rebuild).
            // IVF-DIMS2 (MEDIO): sin motor no se confia en el primer vector (podria ser del
            // modelo viejo): se usa la dim MAYORITARIA; empate -> la del primero (lo de antes).
            let filter_dim = match active_dim {
                Some(d) => d,
                None => {
                    let first = vectors.first().map(|v| v.len()).unwrap_or(0);
                    let mut counts: HashMap<usize, usize> = HashMap::new();
                    for v in vectors.iter() {
                        *counts.entry(v.len()).or_insert(0) += 1;
                    }
                    let mut best = first;
                    let mut best_count = counts.get(&first).copied().unwrap_or(0);
                    for (&d, &c) in counts.iter() {
                        if c > best_count {
                            best_count = c;
                            best = d;
                        }
                    }
                    best
                }
            };
            if active_dim.is_none() && !vectors.is_empty() {
                warn!("🔬 IVF: sin dimension de modelo activo; usando la mayoritaria ({})", filter_dim);
            }
            let mut kept_ids: Vec<String> = Vec::new();
            let mut kept_vecs: Vec<Vec<f32>> = Vec::new();
            let mut excluded = 0usize;
            for (id, v) in node_ids.into_iter().zip(vectors) {
                if v.len() == filter_dim {
                    kept_ids.push(id);
                    kept_vecs.push(v);
                } else {
                    excluded += 1;
                }
            }
            if excluded > 0 {
                info!("🔬 IVF: {} vectores fuera (dim != {}); {} entran al indice",
                      excluded, filter_dim, kept_vecs.len());
            }

            if kept_vecs.len() < IVF_MIN_VECTORS {
                // IVF-DIMS2 (ALTO 2): menos de 50 vectores activos -> se salta el rebuild,
                // pero el indice viejo debe irse: sin esto queda cargado el almacen anterior
                // (fantasmas con la dimension vieja). Se vacia en memoria y se borra el
                // fichero; la busqueda cae a lineal hasta que haya materiales para rebuild.
                *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                if let Some(ref p) = self.mmap_path {
                    let _ = std::fs::remove_file(p);
                }
                return Ok(Loaded::Skip(IvfBuildResult {
                    n_centroids: 0,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    skipped: true,
                }));
            }
            Ok(Loaded::Vectors(kept_ids, kept_vecs, filter_dim))
        })?;
        let (node_ids, vectors, filter_dim) = match loaded {
            Loaded::Skip(result) => return Ok(result),
            Loaded::Vectors(ids, vecs, dim) => (ids, vecs, dim),
        };

        // FASE 2 (SIN candado): K-Means++. nlist = sqrt(n_vectors), acotado por el defecto y por n_vectors.
        let opts = IVFOptions::default();
        let nlist = ((vectors.len() as f64).sqrt() as u32)
            .min(opts.nlist)
            .min(vectors.len() as u32)
            .max(1);
        let (centroids, assignments) = tokio::task::block_in_place(|| compute(&vectors, nlist));
        let n_centroids = centroids.len();

        // FASE 3 (con candado, corta): persistir centroides. El contador y la dimension
        // (silva_kv) se escriben SOLO despues del create del almacen (IVF-DIMS3 MEDIO 1):
        // si el create fallaba quedaba kv nuevo + .fjv1 parcial o ausente, y al arrancar
        // ese estado a medias puede paniquear.
        tokio::task::block_in_place(|| -> anyhow::Result<()> {
            let conn = self.conn.blocking_lock();
            let mut insert_stmt = conn.prepare(
                "INSERT OR REPLACE INTO cluster_centroids (cluster_id, centroid_vector, model_id) VALUES (?1, ?2, ?3)"
            )?;
            for (i, centroid) in centroids.iter().enumerate() {
                let blob: Vec<u8> = centroid.iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                insert_stmt.execute(params![
                    format!("ivf_auto_{}", i),
                    blob,
                    "bge-m3"
                ])?;
            }
            Ok(())
        })?;

        let elapsed_ms = start.elapsed().as_millis() as u64;
        info!("🔬 IVF Autobuild complete: {} centroids from {} vectors in {}ms",
              n_centroids, vectors.len(), elapsed_ms);

        // 5. Create .fjv1 mmap file and populate in-memory store + IVF searcher (sin candado de la conexion)
        let mut create_ok = true;
        if let Some(ref mmap_path) = self.mmap_path {
            // IVF-DIMS2 (ALTO 3) + IVF-DIMS3 (ALTO 2): el almacen viejo ha servido durante
            // el k-means; se suelta aqui, antes de recrear el fichero. File::create trunca;
            // con el mapping viejo abierto Windows puede fallar y el warn de abajo lo traga.
            *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            let dim = vectors[0].len();
            match crate::memory::mmap_store::MmapEmbeddingStore::create(
                mmap_path,
                &node_ids,
                &vectors,
                dim,
                nlist,
                &centroids,
                &assignments,
            ) {
                Ok(store) => {
                    let searcher = crate::memory::ivf_index::IVFSearcher::new(
                        store.centroids().to_vec(),
                        store.assignments(),
                        10,
                    );
                    *self.mmap_store.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(store);
                    *self.ivf_searcher.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(searcher);
                    info!("🔬 IVF mmap store written to {}", mmap_path.display());
                }
                Err(e) => {
                    warn!("🔬 Failed to create IVF mmap store: {}", e);
                    // IVF-DIMS3 (MEDIO 1): borrar el .fjv1 parcial para que al arrancar no
                    // se cargue un estado a medias (el kv no se escribio; el almacen viejo
                    // quedo soltado arriba).
                    let _ = std::fs::remove_file(mmap_path);
                    create_ok = false;
                }
            }
        }
        // IVF-DIMS3 (MEDIO 1): el kv (recuento y dimension construida) se escribe SOLO cuando
        // el build termina bien: con el create Ok, o sin mmap_path (build en memoria, que no
        // tiene create que pueda fallar). Si el create falla no se escribe: queda el kv viejo
        // y el .fjv1 parcial borrado -> estado coherente al arrancar.
        // IVF-DIMS: registrar la dimension con la que se construyo fuerza la reconstruccion
        // cuando el modelo activo cambie (los omitidos vuelven a entrar).
        if create_ok {
            let kv_count = vectors.len().to_string();
            let kv_dim = filter_dim.to_string();
            tokio::task::block_in_place(|| {
                let conn = self.conn.blocking_lock();
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO silva_kv (key, value) VALUES ('ivf_last_build_count_v2', ?1)",
                    params![kv_count],
                );
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO silva_kv (key, value) VALUES ('ivf_built_dim_v1', ?1)",
                    params![kv_dim],
                );
            });
        }

        Ok(IvfBuildResult {
            n_centroids,
            elapsed_ms,
            skipped: false,
        })
    }

    /// Graph analysis for tylluan_think: finds hubs, paths, and contradictions
    /// among a set of candidate node IDs.
    pub async fn analyze_subgraph(
        &self,
        node_ids: &[String],
        _query: &str,
    ) -> Result<ThinkAnalysis> {
        if node_ids.is_empty() {
            return Ok(ThinkAnalysis::default());
        }

        let mut degree_map: HashMap<String, usize> = HashMap::new();
        for id in node_ids {
            let neighbors: Vec<GraphNode> = self.get_context(id, 1).await.unwrap_or_default();
            let relevant_neighbors = neighbors.iter()
                .filter(|n| node_ids.contains(&n.id) && &n.id != id)
                .count();
            degree_map.insert(id.clone(), relevant_neighbors);
        }
        let hub = degree_map.iter()
            .max_by_key(|entry| *entry.1)
            .map(|(k, v)| (k.clone(), *v));

        let contradictions = self.find_contradictions_in(node_ids).await
            .unwrap_or_default();

        let path_summary = if node_ids.len() >= 2 {
            let path = self.get_context(&node_ids[0], 2).await.unwrap_or_default();
            path.iter()
                .filter(|n| node_ids.contains(&n.id) && n.id != node_ids[0])
                .take(3)
                .map(|n| {
                    if n.content.len() > 60 {
                        format!("{}...", n.content.chars().take(60).collect::<String>())
                    } else {
                        n.content.clone()
                    }
                })
                .collect()
        } else {
            vec![]
        };

        Ok(ThinkAnalysis {
            hub_node: hub,
            contradictions,
            connected_path: path_summary,
            node_count: node_ids.len(),
        })
    }

    /// Calculates the degree centrality (incoming + outgoing edge count) of a set of node IDs
    pub async fn degree_centrality(&self, node_ids: &[String]) -> Result<HashMap<String, usize>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut degree_map = HashMap::new();
            if node_ids.is_empty() {
                return Ok(degree_map);
            }

            // Initialize all IDs with 0
            for id in node_ids {
                degree_map.insert(id.clone(), 0);
            }

            // Query in chunks of 50 to avoid SQLite parameter limits
            for chunk in node_ids.chunks(50) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "SELECT source, target FROM edges WHERE source IN ({placeholders}) OR target IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(chunk.iter().chain(chunk.iter())))?;

                while let Some(row) = rows.next()? {
                    let s: String = row.get(0)?;
                    let t: String = row.get(1)?;
                    if node_ids.contains(&s) {
                        *degree_map.entry(s).or_insert(0) += 1;
                    }
                    if node_ids.contains(&t) {
                        *degree_map.entry(t).or_insert(0) += 1;
                    }
                }
            }

            Ok(degree_map)
        })
    }

    /// Performs a local query over the graph using seed node IDs (activated via vector search)
    /// to return a ranked list of neighboring context nodes based on Personalized PageRank and degree centrality.
    pub async fn local_query_graph(
        &self,
        seed_ids: &[String],
        limit: usize,
    ) -> Result<Vec<(GraphNode, f32)>> {
        if seed_ids.is_empty() {
            return Ok(vec![]);
        }

        // 1. Personalized PageRank local around seeds
        let pagerank_results = self.personalized_pagerank_local(seed_ids, 0.85, 10, limit * 2).await?;
        if pagerank_results.is_empty() {
            return Ok(vec![]);
        }

        // 2. Compute degree centrality for candidate nodes
        let candidate_ids: Vec<String> = pagerank_results.iter().map(|(id, _)| id.clone()).collect();
        let degree_map = self.degree_centrality(&candidate_ids).await?;

        // 3. Retrieve GraphNodes and combine PageRank with Degree Centrality
        // final_score = pr_score / (1.0 + degree * 0.1)
        // Inverted bias: high-degree hub nodes are penalized, low-degree specific nodes are preferred.
        let results = tokio::task::block_in_place(|| -> Result<Vec<(GraphNode, f32)>> {
            let conn = self.conn_timed();
            let mut scored_nodes = Vec::new();

            for (id, pr_score) in pagerank_results {
                if let Ok(Some(node)) = self.get_node_sync(&id, &conn) {
                    let deg = *degree_map.get(&id).unwrap_or(&0) as f64;
                    let final_score = pr_score / (1.0 + deg * 0.1);
                    scored_nodes.push((node, final_score as f32));
                }
            }

            scored_nodes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            scored_nodes.truncate(limit);
            Ok(scored_nodes)
        })?;

        Ok(results)
    }

    async fn find_contradictions_in(&self, _node_ids: &[String]) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

/// Result of IVF index build.
#[derive(Debug, Clone)]
pub struct IvfBuildResult {
    /// Number of centroids built (0 if skipped).
    pub n_centroids: usize,
    /// Elapsed build time in milliseconds.
    pub elapsed_ms: u64,
    /// True if build was skipped (not enough vectors or centroids already exist).
    pub skipped: bool,
}

#[cfg(test)]
mod tests {
    use super::super::SilvaDB;
    use std::time::Instant;

    // Contract that consolidate_ivf_index() must fulfill:
    //   pub async fn consolidate_ivf_index(&self) -> anyhow::Result<IvfBuildResult>
    //   pub struct IvfBuildResult { pub n_centroids: usize, pub elapsed_ms: u64, pub skipped: bool }
    //   skipped=true si embeddings < IVF_MIN_VECTORS (50) o centroids ya existen

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_autobuild_skips_when_empty() {
        let db = SilvaDB::in_memory().await.unwrap();
        let result = db.consolidate_ivf_index().await.unwrap();
        assert!(result.skipped, "should skip build if no embeddings exist");
        assert_eq!(result.n_centroids, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_autobuild_skips_when_centroids_already_exist() {
        let db = SilvaDB::in_memory().await.unwrap();

        // Insert fake centroid directly
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let fake_vec: Vec<u8> = vec![0u8; 1024 * 4]; // 1024-dim f32
            conn.execute(
                "INSERT OR REPLACE INTO cluster_centroids (cluster_id, centroid_vector, model_id) VALUES (?1, ?2, ?3)",
                rusqlite::params!["c0", fake_vec, "test"],
            ).unwrap();
        });

        let result = db.consolidate_ivf_index().await.unwrap();
        assert!(result.skipped, "debe saltarse si ya hay centroides");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_autobuild_completes_within_5s_for_200_vectors() {
        let db = SilvaDB::in_memory().await.unwrap();

        // Insertar 200 nodos con embeddings sintéticos (1024-dim)
        for i in 0..200usize {
            let node_id = format!("bench_node_{i}");
            db.upsert_node(&node_id, "bench", &format!("contenido bench {i}"), "{}").await.unwrap();
            // Embedding sintético: vector con varianza real para que Louvain forme clusters
            let mut emb = vec![0.0f32; 1024];
            let cluster = i % 8;
            emb[cluster * 128] = 1.0 + (i as f32 * 0.01);
            emb[cluster * 128 + 1] = 0.5 + (i as f32 * 0.005);
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "test-bge"],
                ).unwrap();
            });
        }

        let start = Instant::now();
        let result = db.consolidate_ivf_index().await.unwrap();
        let elapsed = start.elapsed();

        assert!(!result.skipped, "no debe saltar con 200 embeddings");
        assert!(result.n_centroids > 0, "must have at least 1 centroid");
        // In debug (unoptimized) builds allow more time; release target is <5s
        let time_limit_secs = if cfg!(debug_assertions) { 60 } else { 5 };
        assert!(
            elapsed.as_secs() < time_limit_secs,
            "warm-up excede {}s: {}ms", time_limit_secs, elapsed.as_millis()
        );
    }

    // Corte de produccion del 15-dic 12:57Z: el rebuild periodico del IVF retuvo la conexion unica de
    // silva durante todo el k-means (156 s) y el servidor no contesto. El calculo de centroides debe
    // hacerse SIN el candado de la conexion. MUTACION: tomar `self.conn` alrededor de `compute(...)`
    // deja este test en rojo (la conexion no se puede tomar en 500 ms durante el calculo de 1,5 s).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn el_kmeans_del_ivf_no_retiene_la_conexion_de_silva() {
        use std::time::Duration;
        let db = std::sync::Arc::new(SilvaDB::in_memory().await.unwrap());
        for i in 0..60usize {
            let node_id = format!("lock_node_{i}");
            db.upsert_node(&node_id, "locktest", &format!("lock test {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 64];
            emb[i % 64] = 1.0;
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "test-64"],
                ).unwrap();
            });
        }

        let observer_db = db.clone();
        let observer = tokio::spawn(async move {
            // A los 400 ms el calculo lento (1,5 s) ya esta en marcha.
            tokio::time::sleep(Duration::from_millis(400)).await;
            tokio::time::timeout(Duration::from_millis(500), observer_db.conn.lock()).await.is_ok()
        });

        let result = db
            .consolidate_ivf_index_with(None, |vectors, nlist| {
                std::thread::sleep(Duration::from_millis(1500));
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap();

        assert!(!result.skipped, "con 60 embeddings debe construir");
        assert!(result.n_centroids > 0);
        assert!(
            observer.await.unwrap(),
            "la conexion de silva debe poder tomarse mientras se calculan los centroides"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_autobuild_produces_queryable_centroids() {
        let db = SilvaDB::in_memory().await.unwrap();

        // 60 nodos con embeddings (supera el umbral de 50)
        for i in 0..60usize {
            let node_id = format!("qtest_node_{i}");
            db.upsert_node(&node_id, "qtest", &format!("query test {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 64];
            emb[i % 64] = 1.0;
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "test-64"],
                ).unwrap();
            });
        }

        db.consolidate_ivf_index().await.unwrap();

        // Verificar que search_vector_ivf funciona tras el build
        let query = vec![1.0f32; 64];
        let results = db.search_vector_ivf(&query, 5).await;
        assert!(results.is_ok(), "IVF search debe funcionar tras autobuild: {:?}", results.err());
    }

    // IVF-DIMS (E5, rojo->verde): dims mezcladas. 60 vectores 1024d (primero) + 20 de 384d.
    // El k-means toma dim = vectors[0].len() = 1024 e indexa vectors[v][d] para d en 0..1024;
    // un vector 384d desborda en d=384 (panic=abort en produccion; E5 5/5). Sin el arreglo este
    // test PANICA. Con el arreglo el indice se construye solo con la dim del modelo activo
    // (sin motor en tests -> active_embedding_dim None -> cae a la dim del primero, 1024):
    // entran los 60 de 1024d, los 20 de 384d quedan fuera (log) y no hay panic.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_mixed_dimensions_does_not_panic() {
        let db = SilvaDB::in_memory().await.unwrap();
        for i in 0..60usize {
            let node_id = format!("mixed_1024_{i}");
            db.upsert_node(&node_id, "note", &format!("mixed long {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 1024];
            emb[i % 1024] = 1.0 + (i as f32 * 0.001);
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "mxbai-1024"],
                ).unwrap();
            });
        }
        for i in 0..20usize {
            let node_id = format!("mixed_384_{i}");
            db.upsert_node(&node_id, "note", &format!("mixed short {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 384];
            emb[i % 384] = 1.0 + (i as f32 * 0.001);
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "e5-384"],
                ).unwrap();
            });
        }

        let result = db.consolidate_ivf_index().await.unwrap();
        assert!(!result.skipped, "con 60 vectores de 1024d debe construir");
        assert!(result.n_centroids > 0, "debe quedar al menos un centroide");
    }

    // IVF-DIMS (verde): el indice se construye con la dimension del modelo ACTIVO, no con la
    // del primer vector. Aqui el primero es 384d pero la dim activa inyectada es 1024: deben
    // entrar solo los 60 de 1024d (ivf_last_build_count_v2=60) y registrarse ivf_built_dim_v1=1024.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_uses_active_dimension_not_the_first() {
        let db = SilvaDB::in_memory().await.unwrap();
        for i in 0..20usize {
            let node_id = format!("act_first_384_{i}");
            db.upsert_node(&node_id, "note", &format!("first {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 384];
            emb[i % 384] = 1.0;
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "e5-384"],
                ).unwrap();
            });
        }
        for i in 0..60usize {
            let node_id = format!("act_1024_{i}");
            db.upsert_node(&node_id, "note", &format!("act {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 1024];
            emb[i % 1024] = 1.0 + (i as f32 * 0.001);
            let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                let conn = db.conn.blocking_lock();
                conn.execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, emb_bytes, "mxbai-1024"],
                ).unwrap();
            });
        }

        let result = db
            .consolidate_ivf_index_with(Some(1024), |vectors, nlist| {
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap();

        assert!(!result.skipped, "con 60 vectores de 1024d debe construir");
        assert!(result.n_centroids > 0);
        let (built_count, built_dim): (i64, i64) = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let c: i64 = conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_last_build_count_v2'",
                [], |r| r.get(0)).unwrap_or(-1);
            let d: i64 = conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_built_dim_v1'",
                [], |r| r.get(0)).unwrap_or(-1);
            (c, d)
        });
        assert_eq!(built_count, 60, "entran solo los 60 de 1024d (los 20 de 384d fuera)");
        assert_eq!(built_dim, 1024, "ivf_built_dim_v1 = la dim activa 1024, no la del primero 384");
    }

    // IVF-DIMS2 (ALTO 1): almacen con dimension vieja + consulta del modelo nuevo -> antes
    // Ok(vacio) (cosine_query da None a todos y no habia respaldo). Ahora cae a la busqueda
    // lineal, que compara la dim del blob y encuentra los nodos ya re-embedidos.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_old_dim_store_falls_back_to_linear() {
        let dir = std::env::temp_dir().join(format!("silva_ivf2_alto1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap();
        db.init_schema().await.unwrap();

        for i in 0..60usize {
            let id = format!("old_dim_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 64];
            emb[i % 64] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 60 embeddings debe construir");
        assert!(db.mmap_store.read().unwrap().is_some(), "almacen cargado tras construir");

        // El reindexador pasa 10 nodos al modelo nuevo (128d); el almacen sigue en 64d.
        // old_dim_0 queda EXACTAMENTE igual a la consulta (coseno 1.0, ranked #1 sea
        // cual sea el desempate); los demas no solapan con la consulta (coseno 0).
        for i in 0..10usize {
            let mut emb = vec![0.0f32; 128];
            emb[i % 128] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&format!("old_dim_{i}"), &emb, "test-new", None).await.unwrap();
        }

        let query = { let mut q = vec![0.0f32; 128]; q[0] = 1.0; q };
        let results = db.search_vector_ivf(&query, 5).await.unwrap();
        assert!(
            !results.is_empty(),
            "consulta 128d contra almacen 64d debe caer a lineal y devolver los re-embedidos"
        );
        assert!(
            results.iter().any(|(n, _)| n.id == "old_dim_0"),
            "el nodo re-embedido debe salir por la busqueda lineal"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-DIMS2 (ALTO 2): al saltar el rebuild por menos de 50 vectores activos el indice
    // viejo debe vaciarse (memoria y fichero); antes quedaba cargado con fantasmas.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_skip_rebuild_empties_old_index() {
        let dir = std::env::temp_dir().join(format!("silva_ivf2_alto2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap();
        db.init_schema().await.unwrap();

        for i in 0..60usize {
            let id = format!("shrink_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 60 embeddings debe construir");
        assert!(db.mmap_store.read().unwrap().is_some(), "almacen cargado tras construir");

        // Purga 25 embeddings -> 35 activos: < 50 (skip) y 35 < 60 - 20 (shrink ADR-012) -> stale.
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            for i in 0..25usize {
                conn.execute(
                    "DELETE FROM node_embeddings WHERE node_id = ?1",
                    rusqlite::params![format!("shrink_{i}")],
                ).unwrap();
            }
        });

        let second = db.consolidate_ivf_index().await.unwrap();
        assert!(second.skipped, "con 35 vectores activos (< 50) se salta el rebuild");
        assert!(db.mmap_store.read().unwrap().is_none(), "el almacen viejo debe vaciarse en memoria");
        assert!(db.ivf_searcher.read().unwrap().is_none(), "el searcher viejo debe vaciarse");
        assert!(!dir.join("silva.fjv1").exists(), "el fichero viejo debe borrarse");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-DIMS3 (ALTO 2/3): con PURGA de vectores el almacen viejo si se suelta ya (el .fjv1
    // queda con fantasmas): durante el calculo debe estar soltado. Con crecimiento puro
    // (test siguiente) el almacen viejo sigue sirviendo hasta el recreate. Se comprueba
    // desde el closure de calculo. MUTACION (M7b): no soltar nunca en la rama stale lo pone
    // en rojo.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_rebuild_releases_old_store_before_recreate() {
        let dir = std::env::temp_dir().join(format!("silva_ivf3_alto3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = std::sync::Arc::new(SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap());
        db.init_schema().await.unwrap();

        for i in 0..200usize {
            let id = format!("swap_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 200 embeddings debe construir");
        assert!(db.mmap_store.read().unwrap().is_some(), "almacen cargado tras construir");

        // Purga 80 embeddings -> 120 activos: 120 < 200 - 66 (merma ADR-012) -> stale con
        // purga -> suelta temprana. 120 >= 50 -> rebuild completo (no skip).
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            for i in 0..80usize {
                conn.execute(
                    "DELETE FROM node_embeddings WHERE node_id = ?1",
                    rusqlite::params![format!("swap_{i}")],
                ).unwrap();
            }
        });

        let db_obs = db.clone();
        let second = db
            .consolidate_ivf_index_with(None, move |vectors, nlist| {
                let alive = db_obs.mmap_store.read().unwrap().is_some();
                assert!(
                    !alive,
                    "con purga el almacen viejo debe estar soltado durante el calculo (ALTO 2/3)"
                );
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap();
        assert!(!second.skipped, "con 120 vectores activos debe reconstruir");
        let n_vectors = db.mmap_store.read().unwrap().as_ref().map(|s| s.n_vectors()).unwrap_or(0);
        assert_eq!(n_vectors, 120, "el almacen nuevo debe tener los 120 vectores");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-DIMS3 (ALTO 2, regresion de la 2a pasada): crecimiento puro (misma dimension, sin
    // purga) -> el almacen viejo SIGUE SIRVIENDO durante el k-means (en produccion 156 s;
    // soltarlo al empezar dejaba las consultas en lineal sobre 5000 de 19000). Se suelta en
    // el recreate, no aqui. MUTACION (M7): soltar al empezar todo rebuild lo deja en rojo.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_rebuild_sigue_sirviendo_el_almacen_viejo_durante_el_calculo() {
        let dir = std::env::temp_dir().join(format!("silva_ivf3_alto2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = std::sync::Arc::new(SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap());
        db.init_schema().await.unwrap();

        for i in 0..60usize {
            let id = format!("grow_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 60 embeddings debe construir");
        assert!(db.mmap_store.read().unwrap().is_some(), "almacen cargado tras construir");

        // +10 NODOS NUEVOS (grow_60..grow_69) -> 70 > 60 + 6 (10%) -> stale por crecimiento,
        // MISMA dimension y SIN purga: el almacen viejo debe seguir cargado durante el calculo.
        for i in 0..10usize {
            let id = format!("grow_{}", 60 + i);
            db.upsert_node(&id, "note", &format!("contenido extra {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }

        let db_obs = db.clone();
        let second = db
            .consolidate_ivf_index_with(None, move |vectors, nlist| {
                let alive = db_obs.mmap_store.read().unwrap().is_some();
                assert!(
                    alive,
                    "durante el rebuild el almacen viejo sigue sirviendo (ALTO 2); \
                     solo se suelta antes del recreate"
                );
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap();
        assert!(!second.skipped, "con 70 vectores debe reconstruir");
        let n_vectors = db.mmap_store.read().unwrap().as_ref().map(|s| s.n_vectors()).unwrap_or(0);
        assert_eq!(n_vectors, 70, "el almacen nuevo debe tener los 70 vectores");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-AJUSTE (TL 30-dic): primer arranque tras actualizar — no existe la clave
    // ivf_built_dim_v1 y el almacen cargado es valido con la dim activa. Antes el match
    // (Some(_), None) => true marcaba dim_changed y el almacen se soltaba al empezar el
    // rebuild: consultas en lineal durante todo el k-means (produccion 156 s). Ahora el
    // rebuild se fuerza igual pero el almacen valido sigue sirviendo.
    // MUTACION (M-AJUSTE): volver a soltar con dim_changed || purged lo pone en rojo.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_primer_arranque_conserva_el_almacen_valido() {
        let dir = std::env::temp_dir().join(format!("silva_ivf_ajuste_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = std::sync::Arc::new(SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap());
        db.init_schema().await.unwrap();

        for i in 0..60usize {
            let id = format!("ajuste_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 60 embeddings debe construir");
        assert!(db.mmap_store.read().unwrap().is_some(), "almacen cargado tras construir");

        // Primer arranque tras actualizar: la clave ivf_built_dim_v1 no existe (el almacen
        // la construyo con la version anterior) pero sigue siendo valido en 32d.
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "DELETE FROM silva_kv WHERE key = 'ivf_built_dim_v1'",
                [],
            ).unwrap();
        });

        // Rebuild forzado (built_dim ausente -> dim_changed) con dim activa 32: el almacen
        // viejo debe seguir sirviendo durante el calculo (IVF-AJUSTE).
        let db_obs = db.clone();
        let second = db
            .consolidate_ivf_index_with(Some(32), move |vectors, nlist| {
                let alive = db_obs.mmap_store.read().unwrap().is_some();
                assert!(
                    alive,
                    "con built_dim ausente el almacen valido NO debe soltarse al empezar (IVF-AJUSTE)"
                );
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap();
        assert!(!second.skipped, "built_dim ausente debe forzar el rebuild");
        let n_vectors = db.mmap_store.read().unwrap().as_ref().map(|s| s.n_vectors()).unwrap_or(0);
        assert_eq!(n_vectors, 60, "el almacen nuevo debe tener los 60 vectores");
        let built_dim: i64 = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_built_dim_v1'",
                [], |r| r.get(0),
            ).unwrap_or(-1)
        });
        assert_eq!(built_dim, 32, "tras el rebuild la dim construida se registra de nuevo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-DIMS3 (MEDIO 1): si el create del almacen falla, el kv (recuento y dimension
    // construida) NO se escribe: kv solo tras Ok. Aqui el camino del almacen apunta a un
    // subdirectorio inexistente -> File::create falla (NotFound en Windows y Linux).
    // MUTACION (M8): escribir el kv antes del create (FASE 3, lo de antes) lo pone en rojo.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_kv_solo_tras_create_ok() {
        let dir = std::env::temp_dir().join(format!("silva_ivf3_medio1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap();
        db.init_schema().await.unwrap();

        for i in 0..60usize {
            let id = format!("kv_{i}");
            db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        let first = db.consolidate_ivf_index().await.unwrap();
        assert!(!first.skipped, "con 60 embeddings debe construir");

        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let v: i64 = conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_last_build_count_v2'",
                [],
                |r| r.get(0),
            ).unwrap_or(0);
            assert_eq!(v, 60, "tras construir, el kv registra el recuento real (60)");
        });

        // +10 -> 70 > 66 -> stale. El almacen nuevo apunta a un subdirectorio que no
        // existe: el create falla y el kv NO debe pasar de 60.
        for i in 0..10usize {
            let id = format!("kv_{}", 60 + i);
            db.upsert_node(&id, "note", &format!("contenido extra {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 32];
            emb[i % 32] = 1.0 + i as f32 * 0.01;
            db.save_embedding(&id, &emb, "test", None).await.unwrap();
        }
        db.mmap_path = Some(dir.join("no_existe").join("silva.fjv1"));

        let second = db.consolidate_ivf_index().await.unwrap();
        assert!(!second.skipped, "con 70 vectores debe intentar el rebuild");
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let v: i64 = conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_last_build_count_v2'",
                [],
                |r| r.get(0),
            ).unwrap_or(0);
            assert_eq!(v, 60, "si el create falla el kv no se escribe (MEDIO 1)");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    // IVF-DIMS2 (MEDIO): sin motor el indice se construye con la dim MAYORITARIA, no con la
    // del primer vector. Aqui el primero es 384d (20) pero la mayoria es 1024d (60).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ivf_without_engine_uses_majority_dim() {
        let db = SilvaDB::in_memory().await.unwrap();
        for i in 0..20usize {
            let node_id = format!("maj_first_{i}");
            db.upsert_node(&node_id, "note", &format!("first {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 384];
            emb[i % 384] = 1.0;
            let bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                db.conn.blocking_lock().execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, bytes, "e5-384"],
                ).unwrap();
            });
        }
        for i in 0..60usize {
            let node_id = format!("maj_1024_{i}");
            db.upsert_node(&node_id, "note", &format!("maj {i}"), "{}").await.unwrap();
            let mut emb = vec![0.0f32; 1024];
            emb[i % 1024] = 1.0 + i as f32 * 0.001;
            let bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
            tokio::task::block_in_place(|| {
                db.conn.blocking_lock().execute(
                    "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![node_id, bytes, "mxbai-1024"],
                ).unwrap();
            });
        }
        let result = db.consolidate_ivf_index().await.unwrap();
        assert!(!result.skipped, "con 60 vectores de 1024d debe construir");
        let built_dim: i64 = tokio::task::block_in_place(|| {
            db.conn.blocking_lock().query_row(
                "SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key = 'ivf_built_dim_v1'",
                [], |r| r.get(0)).unwrap_or(-1)
        });
        assert_eq!(built_dim, 1024, "sin motor debe usarse la dim mayoritaria (1024), no la del primero (384)");
    }

    // ── CONTRACT-01 invariants ─────────────────────────────────────

    #[test]
    fn contract_01_degree_penalty_formula() {
        // CONTRACT-01: degree penalty uses DIVISION, not multiplication
        // Formula: pr_score / (1.0 + degree * 0.1)
        // High-degree hubs must be PENALIZED (lower score), not boosted
        let hub_score: f64 = 0.9 / (1.0 + 10.0 * 0.1);  // deg=10 → 0.9/2.0 = 0.45
        let leaf_score: f64 = 0.8 / (1.0 + 1.0 * 0.1);  // deg=1 → 0.8/1.1 ≈ 0.727

        assert!(
            hub_score < leaf_score,
            "CONTRACT-01: Hub ({hub_score}) must be penalized below leaf ({leaf_score}). \
             Division is correct; multiplication would be a bug."
        );
        // Verify the exact values for regression detection
        assert!((hub_score - 0.45f64).abs() < 1e-10, "Hub should be exactly 0.45, got {hub_score}");
        assert!((leaf_score - 0.8f64 / 1.1f64).abs() < 1e-10, "Leaf should be exactly 0.8/1.1, got {leaf_score}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn contract_01_degree_penalty_integration() {
        // Real SilvaDB test: hub nodes appear lower in PPR results
        let db = SilvaDB::in_memory().await.unwrap();

        db.upsert_node("seed", "concept", "Seed", "{}").await.unwrap();
        db.upsert_node("hub", "concept", "Hub with many edges", "{}").await.unwrap();
        db.upsert_node("leaf", "concept", "Specific leaf node", "{}").await.unwrap();
        db.upsert_node("orphan", "concept", "Irrelevant", "{}").await.unwrap();

        // Hub connects to many dummy nodes (high degree)
        for i in 0..10 {
            let dummy = format!("dummy_{i}");
            db.upsert_node(&dummy, "concept", &format!("Dummy {i}"), "{}").await.unwrap();
            db.add_edge("hub", &dummy, "links_to", 1.0, "{}").await.unwrap();
        }
        db.add_edge("seed", "hub", "links_to", 1.0, "{}").await.unwrap();
        db.add_edge("seed", "leaf", "links_to", 1.0, "{}").await.unwrap();
        db.add_edge("hub", "leaf", "links_to", 1.0, "{}").await.unwrap();

        let seeds = vec!["seed".to_string()];
        let results = db.personalized_pagerank_local(&seeds, 0.85, 20, 10).await.unwrap();
        let scores: std::collections::HashMap<String, f64> = results.into_iter().collect();

        // Both hub and leaf should appear; leaf should outrank hub
        assert!(scores.contains_key("hub"), "Hub must appear in PPR results");
        assert!(scores.contains_key("leaf"), "Leaf must appear in PPR results");

        // degree_penalty ensures leaf (degree ~2) outranks hub (degree ~11)
        assert!(
            scores["leaf"] > scores["hub"],
            "CONTRACT-01: leaf ({}) should outrank hub ({}) due to degree penalty",
            scores["leaf"], scores["hub"]
        );
    }

    // --- PageRank warm-start (I-5) ---

    use std::collections::HashMap;

    /// Deterministic pseudo-random synthetic graph: `n` nodes, 3 edges each
    /// (ring-ish), no RNG dependency.
    fn synthetic_graph(n: usize, seed: u64) -> (Vec<String>, Vec<(String, String)>) {
        let mut rng_state = seed;
        let mut next_u64 = move || {
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            rng_state
        };
        let node_ids: Vec<String> = (0..n).map(|i| format!("n{i:03}")).collect();
        let mut edges = Vec::new();
        for i in 0..n {
            for _ in 0..3 {
                let j = (next_u64() as usize) % n;
                edges.push((node_ids[i].clone(), node_ids[j].clone()));
            }
        }
        (node_ids, edges)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pagerank_warm_start_converges_to_full_recompute() {
        let db = SilvaDB::in_memory().await.unwrap();
        let (mut node_ids, mut edges) = synthetic_graph(40, 42);
        // Cold run: fills the cache, behaves exactly like pre-cache Tylluan.
        let _ = db.calculate_pagerank_internal(&node_ids, &edges, 60, 0.85);

        // Small mutation: 1 new node + 2 edges.
        node_ids.push("n_new".to_string());
        edges.push(("n_new".to_string(), "n000".to_string()));
        edges.push(("n001".to_string(), "n_new".to_string()));

        // Warm run: 60 iterations from the cached snapshot (same total as the
        // reference below).
        let warm = db.calculate_pagerank_internal(&node_ids, &edges, 60, 0.85);

        // Reference: full recomputation from scratch on the mutated graph.
        {
            let mut cache = db.pagerank_cache.lock().unwrap();
            *cache = None;
        }
        let cold_ref = db.calculate_pagerank_internal(&node_ids, &edges, 60, 0.85);

        assert_eq!(warm.len(), node_ids.len());
        for id in &node_ids {
            let d = (warm[id] - cold_ref[id]).abs();
            assert!(d < 1e-4, "warm vs cold diverge for {id}: {d}");
        }
        // Sanity: the warm run actually moved scores for the new node (it must
        // NOT just replay the pre-mutation snapshot).
        assert!(
            warm["n_new"] > 1e-9,
            "new node must receive score after warm recalc"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pagerank_first_call_matches_uniform_initialization() {
        let db = SilvaDB::in_memory().await.unwrap();
        let (node_ids, edges) = synthetic_graph(30, 7);
        let n = node_ids.len();

        // Hand-rolled reference: exact pre-warm-start algorithm (uniform 1/n
        // init, full iteration scheme). The real fn with an empty cache must
        // produce bit-identical math to this.
        let mut ref_pr: HashMap<String, f64> =
            node_ids.iter().map(|id| (id.clone(), 1.0 / n as f64)).collect();
        let mut out_degree: HashMap<String, usize> = HashMap::new();
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for (s, t) in &edges {
            adj.entry(s.clone()).or_default().push(t.clone());
            *out_degree.entry(s.clone()).or_insert(0) += 1;
        }
        for _ in 0..60 {
            let mut next_pr: HashMap<String, f64> =
                node_ids.iter().map(|id| (id.clone(), 0.15 / n as f64)).collect();
            let mut dangling_sum = 0.0;
            for id in &node_ids {
                if *out_degree.get(id).unwrap_or(&0) == 0 {
                    dangling_sum += ref_pr[id];
                } else if let Some(neighbors) = adj.get(id) {
                    for nb in neighbors {
                        if let Some(s) = next_pr.get_mut(nb) {
                            *s += 0.85 * ref_pr[id] / out_degree[id] as f64;
                        }
                    }
                }
            }
            for id in &node_ids {
                if let Some(s) = next_pr.get_mut(id) {
                    *s += 0.85 * dangling_sum / n as f64;
                }
            }
            ref_pr = next_pr;
        }

        let actual = db.calculate_pagerank_internal(&node_ids, &edges, 60, 0.85);
        for id in &node_ids {
            assert!(
                (actual[id] - ref_pr[id]).abs() < 1e-12,
                "cold call must match uniform-init reference for {id}: {} vs {}",
                actual[id],
                ref_pr[id]
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "manual benchmark: prints warm-start vs cold timings"]
    async fn pagerank_warm_start_benchmark() {
        let db = SilvaDB::in_memory().await.unwrap();
        let (node_ids, edges) = synthetic_graph(500, 99); // 500 nodes / 1500 edges

        let start = Instant::now();
        let _ = db.calculate_pagerank_internal(&node_ids, &edges, 15, 0.85);
        let cold_ms = start.elapsed().as_millis();

        // 5% mutation: 25 new nodes + 50 new edges.
        let mut n2 = node_ids.clone();
        let mut e2 = edges.clone();
        for i in 0..25usize {
            let id = format!("new{i:03}");
            n2.push(id.clone());
            e2.push((id.clone(), format!("n{:03}", i % 500)));
            e2.push((format!("n{:03}", (i * 7) % 500), id));
        }
        let start = Instant::now();
        let _ = db.calculate_pagerank_internal(&n2, &e2, 5, 0.85);
        let warm_ms = start.elapsed().as_millis();

        println!(
            "[bench] pagerank cold 15it: {cold_ms}ms | warm 5it after 5% mutation: {warm_ms}ms"
        );
    }
}
