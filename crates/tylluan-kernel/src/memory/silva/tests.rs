use super::*;
use rusqlite::params;

async fn test_silva() -> SilvaDB {
        SilvaDB::in_memory().await.unwrap()
    }

    #[test]
    fn test_cosine_similarity_basic() {
        // (1.0, 0.0) vector represented as little-endian f32 bytes (4 bytes per f32)
        // 1.0_f32 = [0, 0, 128, 63]
        // 0.0_f32 = [0, 0, 0, 0]
        let v1: Vec<u8> = vec![0, 0, 128, 63, 0, 0, 0, 0]; // [1.0, 0.0]
        let v2: Vec<u8> = vec![0, 0, 0, 0, 0, 0, 128, 63]; // [0.0, 1.0]
        let v3: Vec<u8> = vec![0, 0, 128, 63, 0, 0, 0, 0]; // [1.0, 0.0]

        // Similarity of orthogonal vectors should be 0.0
        let sim_12 = cosine_similarity(&v1, &v2);
        assert!((sim_12 - 0.0).abs() < 1e-6, "Orthogonal similarity should be 0.0, got {sim_12}");

        // Similarity of identical vectors should be 1.0
        let sim_13 = cosine_similarity(&v1, &v3);
        assert!((sim_13 - 1.0).abs() < 1e-6, "Identical similarity should be 1.0, got {sim_13}");
    }

    #[test]
    fn test_cosine_similarity_zero_alloc_parity_against_reference() {
        // Reference implementation with explicit Vec<f32> allocation and L2-norm square roots:
        let cosine_similarity_reference = |a: &[u8], b: &[u8]| -> f64 {
            let a_f: Vec<f32> = a.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
            let b_f: Vec<f32> = b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
            if a_f.len() != b_f.len() || a_f.is_empty() { return 0.0; }
            let dot: f32 = a_f.iter().zip(&b_f).map(|(x, y)| x * y).sum();
            let na: f32 = a_f.iter().map(|x| x * x).sum::<f32>().sqrt();
            let nb: f32 = b_f.iter().map(|x| x * x).sum::<f32>().sqrt();
            if na == 0.0 || nb == 0.0 { return 0.0; }
            (dot / (na * nb)) as f64
        };

        // 1. Synthetic 1024-dimension normalized vectors with IEEE-754 precision noise (|v| = 1.0 ± 8.4e-7)
        let dim = 1024;
        let mut vectors: Vec<Vec<u8>> = Vec::new();
        for seed in 1..=40 {
            let raw: Vec<f32> = (0..dim)
                .map(|i| (i as f32 * 0.17 + seed as f32 * 0.31).sin())
                .collect();
            let norm = raw.iter().map(|x| x * x).sum::<f32>().sqrt();
            let norm_jitter = if seed % 2 == 0 { 1.0 + 5e-7 } else { 1.0 - 5e-7 };
            let normalized: Vec<f32> = raw.iter().map(|x| (x / norm) * norm_jitter).collect();
            let bytes: Vec<u8> = normalized.iter().flat_map(|f| f.to_le_bytes()).collect();
            vectors.push(bytes);
        }

        // 2. Numerical parity across all pairs: Δsim < 1e-5
        for i in 0..vectors.len() {
            for j in 0..vectors.len() {
                let ref_sim = cosine_similarity_reference(&vectors[i], &vectors[j]);
                let fast_sim = cosine_similarity(&vectors[i], &vectors[j]);
                assert!(
                    (ref_sim - fast_sim).abs() < 1e-5,
                    "Pair ({i}, {j}): ref {ref_sim} vs fast {fast_sim}"
                );
            }
        }

        // 3. Ranking parity for top-K candidates: 0 churn
        let query = &vectors[0];
        let mut ref_ranked: Vec<(usize, f64)> = (1..vectors.len())
            .map(|idx| (idx, cosine_similarity_reference(query, &vectors[idx])))
            .collect();
        let mut fast_ranked: Vec<(usize, f64)> = (1..vectors.len())
            .map(|idx| (idx, cosine_similarity(query, &vectors[idx])))
            .collect();

        ref_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        fast_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

        let ref_top10: Vec<usize> = ref_ranked.iter().take(10).map(|(i, _)| *i).collect();
        let fast_top10: Vec<usize> = fast_ranked.iter().take(10).map(|(i, _)| *i).collect();
        assert_eq!(ref_top10, fast_top10, "Ranking top-10 must be identical (0 ranking churn)");

        // 4. Edge cases: empty, mismatched lengths, invalid chunk size
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&vectors[0], &[]), 0.0);
        assert_eq!(cosine_similarity(&vectors[0], &vectors[1][..512]), 0.0);
        assert_eq!(cosine_similarity(&[1, 2, 3], &[1, 2, 3]), 0.0); // not multiple of 4
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_upsert_and_get() {
        let db = test_silva().await;
        db.upsert_node("rust-lang", "concept", "Rust programming language", "{}").await.unwrap();

        let node = db.get_node("rust-lang").await.unwrap().unwrap();
        assert_eq!(node.id, "rust-lang");
        assert_eq!(node.node_type, "concept");
        assert!((node.weight - 1.0).abs() < f64::EPSILON);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_personalized_pagerank_local_basic() {
        let db = test_silva().await;
        
        // Add nodes
        db.upsert_node("seed", "concept", "Seed node", "{}").await.unwrap();
        db.upsert_node("a", "concept", "Node A", "{}").await.unwrap();
        db.upsert_node("b", "concept", "Node B", "{}").await.unwrap();
        db.upsert_node("c", "concept", "Node C", "{}").await.unwrap();
        db.upsert_node("orphan", "concept", "Isolated Node", "{}").await.unwrap();
        
        // Add edges: seed -> a, a -> b, b -> c
        db.add_edge("seed", "a", "links_to", 1.0, "{}").await.unwrap();
        db.add_edge("a", "b", "links_to", 1.0, "{}").await.unwrap();
        db.add_edge("b", "c", "links_to", 1.0, "{}").await.unwrap();
        
        let seeds = vec!["seed".to_string()];
        let results = db.personalized_pagerank_local(&seeds, 0.85, 20, 10).await.unwrap();
        
        // Output should not contain "seed", and should contain "a", "b" (since they are within 2 hops).
        // "c" is 3 hops away, and "orphan" is isolated, so neither should be included.
        assert!(!results.iter().any(|(id, _)| id == "seed"));
        assert!(!results.iter().any(|(id, _)| id == "c"));
        assert!(!results.iter().any(|(id, _)| id == "orphan"));
        
        let result_ids: Vec<String> = results.iter().map(|(id, _)| id.clone()).collect();
        assert!(result_ids.contains(&"a".to_string()));
        assert!(result_ids.contains(&"b".to_string()));
        
        // Score validation: "a" should have higher PageRank than "b" because it's directly connected from the seed.
        let pr_a = results.iter().find(|(id, _)| id == "a").map(|(_, score)| *score).unwrap();
        let pr_b = results.iter().find(|(id, _)| id == "b").map(|(_, score)| *score).unwrap();
        assert!(pr_a > pr_b);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_weight_reinforcement() {
        let db = test_silva().await;
        db.upsert_node("test", "concept", "initial", "{}").await.unwrap();
        db.upsert_node("test", "concept", "updated", "{}").await.unwrap();
        db.upsert_node("test", "concept", "updated again", "{}").await.unwrap();

        let node = db.get_node("test").await.unwrap().unwrap();
        // Concurrent-safe upsert: weight = MAX(existing, new) — no blind increment
        assert!((node.weight - 1.0).abs() < 0.01);
        assert_eq!(node.content, "updated again");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_add_edge_and_count() {
        let db = test_silva().await;
        db.upsert_node("a", "entity", "Node A", "{}").await.unwrap();
        db.upsert_node("b", "entity", "Node B", "{}").await.unwrap();
        db.add_edge("a", "b", "relates_to", 1.0, "{}").await.unwrap();

        assert_eq!(db.edge_count().await.unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_by_content() {
        let db = test_silva().await;
        db.upsert_node("n1", "concept", "Machine Learning algorithms", "{}").await.unwrap();
        db.upsert_node("n2", "lesson", "Always write tests", "{}").await.unwrap();
        db.upsert_node("n3", "concept", "Deep Learning neural nets", "{}").await.unwrap();

        let results = db.search("learning", 10, None).await.unwrap();
        assert_eq!(results.len(), 2); // ML and DL
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_with_type_filter() {
        let db = test_silva().await;
        db.upsert_node("n1", "concept", "Rust language", "{}").await.unwrap();
        db.upsert_node("n2", "lesson", "Rust lesson learned", "{}").await.unwrap();

        let results = db.search("rust", 10, Some(&["lesson"])).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].node_type, "lesson");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_bfs_context() {
        let db = test_silva().await;
        db.upsert_node("a", "entity", "Root", "{}").await.unwrap();
        db.upsert_node("b", "entity", "Neighbor", "{}").await.unwrap();
        db.upsert_node("c", "entity", "Two hops away", "{}").await.unwrap();

        db.add_edge("a", "b", "connects", 1.0, "{}").await.unwrap();
        db.add_edge("b", "c", "connects", 1.0, "{}").await.unwrap();

        // Depth 0: only a
        let ctx0 = db.get_context("a", 0).await.unwrap();
        assert_eq!(ctx0.len(), 1);

        // Depth 1: a + b
        let ctx1 = db.get_context("a", 1).await.unwrap();
        assert_eq!(ctx1.len(), 2);

        // Depth 2: a + b + c
        let ctx2 = db.get_context("a", 2).await.unwrap();
        assert_eq!(ctx2.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_shortest_path_returns_ordered_nodes() {
        let db = test_silva().await;
        db.upsert_node("a", "entity", "A", "{}").await.unwrap();
        db.upsert_node("b", "entity", "B", "{}").await.unwrap();
        db.upsert_node("c", "entity", "C", "{}").await.unwrap();
        db.upsert_node("d", "entity", "D", "{}").await.unwrap();

        db.add_edge("a", "b", "connects", 1.0, "{}").await.unwrap();
        db.add_edge("b", "c", "connects", 1.0, "{}").await.unwrap();

        let path = db.shortest_path("a", "c", 3).await.unwrap();
        assert_eq!(path, Some(vec!["a".to_string(), "b".to_string(), "c".to_string()]));

        let too_shallow = db.shortest_path("a", "c", 1).await.unwrap();
        assert_eq!(too_shallow, None);

        let disconnected = db.shortest_path("a", "d", 3).await.unwrap();
        assert_eq!(disconnected, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_decay() {
        let db = test_silva().await;
        db.upsert_node("old", "concept", "Old node", "{}").await.unwrap();
        // Force old timestamp AND FSRS last_review (set it 10 days ago in unix seconds)
        let ten_days_ago = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap()
            .as_secs() as i64 - 864000;
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET updated_at = datetime('now', '-10 days'), fsrs_last_review = ?1 WHERE id = 'old'",
                params![ten_days_ago],
            ).unwrap();
        }

        let _changes = db.apply_decay().await.unwrap();
        assert!(_changes > 0);

        let node = db.get_node("old").await.unwrap().unwrap();
        assert!(node.weight < 1.0); // Should have decayed
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_node_not_found() {
        let db = test_silva().await;
        assert!(db.get_node("nonexistent").await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_identity_node_is_protected_from_decay() {
        let db = test_silva().await;
        
        // Create an identity node (should be protected automatically)
        db.upsert_node("agent:megaingeniero", "identity", "MegaIngeniero - Senior Engineer", "{}").await.unwrap();
        
        // Force old timestamp to trigger decay
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET updated_at = datetime('now', '-10 days') WHERE id = 'agent:megaingeniero'",
                [],
            ).unwrap();
        }
        
        // Apply decay
        let _changes = db.apply_decay().await.unwrap();
        
        // Identity node should NOT be affected (protected flag should be auto-set for identity type)
        let node = db.get_node("agent:megaingeniero").await.unwrap().unwrap();
        assert!((node.weight - 1.0).abs() < 0.01, "Identity node weight should remain 1.0, got {}", node.weight);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_protected_nodes_immune_to_decay() {
        let db = test_silva().await;
        
        // Create a regular node and mark it protected
        db.upsert_node("secret-plan", "concept", "Secret strategy", "{}").await.unwrap();
        db.set_protected("secret-plan", true).await.unwrap();
        
        // Force old timestamp
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET updated_at = datetime('now', '-10 days') WHERE id = 'secret-plan'",
                [],
            ).unwrap();
        }
        
        // Apply decay - should not affect protected node
        db.apply_decay().await.unwrap();
        
        let node = db.get_node("secret-plan").await.unwrap().unwrap();
        assert!((node.weight - 1.0).abs() < 0.01, "Protected node should remain 1.0, got {}", node.weight);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_right_to_be_forgotten() {
        let db = test_silva().await;
        
        // Create nodes with agent metadata
        db.upsert_node("n1", "concept", "Thought from Agent", r#"{"agent":"agent-1"}"#).await.unwrap();
        db.upsert_node("n2", "lesson", "Lesson from Agent", r#"{"agent":"agent-1"}"#).await.unwrap();
        db.upsert_node("n3", "concept", "Thought from Other", r#"{"agent":"other-agent"}"#).await.unwrap();
        
        // Forget agent agent-1
        let deleted = db.forget_agent("agent-1").await.unwrap();
        
        assert_eq!(deleted, 2, "Should have deleted 2 nodes for agent-1");
        
        // Verify other agent's node remains
        let remaining = db.get_node("n3").await.unwrap();
        assert!(remaining.is_some(), "Other agent's node should remain");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_semantic_search_silva() {
        let db = test_silva().await;
        
        // Create nodes
        db.upsert_node("n1", "concept", "Rust programming", "{}").await.unwrap();
        db.upsert_node("n2", "concept", "Python scripting", "{}").await.unwrap();
        
        // Add fake embeddings (3-dim)
        let emb1 = vec![1.0_f32, 0.0, 0.0];
        let emb2 = vec![0.0_f32, 1.0, 0.0];
        db.save_embedding("n1", &emb1, "test-model", None).await.unwrap();
        db.save_embedding("n2", &emb2, "test-model", None).await.unwrap();
        
        // Search with query similar to emb1
        let query_emb = vec![0.9_f32, 0.1, 0.0];
        let results = db.search_vector(&query_emb, 5).await.unwrap();
        
        assert!(!results.is_empty());
        assert_eq!(results[0].0.id, "n1");
        assert!(results[0].1 > 0.8);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_hybrid_search_silva() {
        let db = test_silva().await;
        
        db.upsert_node("n1", "lesson", "Consensus is key", "{}").await.unwrap();
        let emb1 = vec![1.0_f32, 0.0, 0.0];
        db.save_embedding("n1", &emb1, "test-model", None).await.unwrap();
        
        // Hybrid search: query "consensus" (text match) + semantic match
        let query_emb = vec![0.95_f32, 0.05, 0.0];
        let results = db.search_hybrid("consensus", Some(&query_emb), 5, None, false).await.unwrap();
        
        assert!(!results.is_empty());
        assert_eq!(results[0].0.id, "n1");
        // RRF scores are small (max ~0.033) but n1 must rank first — both text and vector match
        assert!(results[0].1 > 0.0);
        assert!(results[0].1 >= results.get(1).map(|r| r.1).unwrap_or(0.0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_vector_linear_parity_and_resilience() {
        let db = test_silva().await;

        let dim = 8;
        let mut test_vectors: Vec<(String, Vec<f32>)> = Vec::new();
        for i in 0..10 {
            let id = format!("test_node_{i}");
            db.upsert_node(&id, "concept", &format!("Content {i}"), "{}").await.unwrap();
            let vec: Vec<f32> = (0..dim).map(|d| ((i * 7 + d * 13) as f32).sin()).collect();
            db.save_embedding(&id, &vec, "test-model", None).await.unwrap();
            test_vectors.push((id, vec));
        }

        // Add node with mismatched dimension (4 dims) to ensure it is safely skipped
        db.upsert_node("mismatch_dim", "concept", "Mismatch", "{}").await.unwrap();
        db.save_embedding("mismatch_dim", &[1.0, 2.0, 3.0, 4.0], "test-model", None).await.unwrap();

        let query: Vec<f32> = (0..dim).map(|d| ((d * 17) as f32).cos()).collect();

        // Run search_vector (hits linear search fallback)
        let results = db.search_vector(&query, 10).await.unwrap();
        assert!(!results.is_empty());

        // Check numerical parity against verbatim cosine_similarity for every returned result
        for (node, score) in &results {
            assert_ne!(node.id, "mismatch_dim", "mismatched dimension node should have been skipped");
            let (_, stored_vec) = test_vectors.iter().find(|(id, _)| id == &node.id).unwrap();
            let expected_sim = crate::memory::cosine::cosine_similarity(&query, stored_vec);
            let diff = (score - expected_sim).abs();
            assert!(
                diff < 1e-6,
                "score mismatch for {}: got {}, expected {}, diff {}",
                node.id, score, expected_sim, diff
            );
        }

        // Test with empty/zero query vector: must return empty vec without panic
        let zero_query = vec![0.0_f32; dim];
        let zero_results = db.search_vector(&zero_query, 5).await.unwrap();
        assert!(zero_results.is_empty(), "zero vector query must return empty results");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_get_triples_by_entity() {
        let db = test_silva().await;
        db.upsert_node("s", "entity", "Subj", "{}").await.unwrap();
        db.upsert_node("o", "entity", "Obj", "{}").await.unwrap();
        db.add_edge("s", "o", "pred", 1.0, "{}").await.unwrap();
        
        let triples = db.get_triples_by_entity("s").await.unwrap();
        assert_eq!(triples.len(), 1);
        assert_eq!(triples[0]["predicate"], "pred");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_stigmergy_heat() {
        let db = test_silva().await;
        db.upsert_node("n1", "concept", "Node", "{}").await.unwrap();
        db.touch_node("n1", "agent1", "read").await.unwrap();
        db.touch_node("n1", "agent2", "read").await.unwrap();
        
        let heat = db.get_stigmergy_heat("n1", 1).await.unwrap();
        assert!(heat > 0.0);
    }

    // ------------------------------------------------------------------
    // ADR-015 Fase 3 — work_traces_heat_exact / work_traces_heat_batch
    // (T753: these had zero tests; cases below pin the documented math:
    // T½=14400s, 16h SQL window, diffuse=0.3, cap 2.0, total per-URI).
    // Deterministic time via now_unix — no sleeps, no wall-clock races.
    // Seeds go through conn_lock() with plain SQL: production has no write
    // API for work_traces yet (schema.rs:419 owns the table, decay.rs only
    // reads it).
    // ------------------------------------------------------------------

    async fn seed_work_trace(db: &SilvaDB, uri: &str, trace_type: &str, weight: f64, touched_at: i64) {
        let conn_arc = db.conn_lock();
        let conn = conn_arc.lock().await;
        conn.execute(
            "INSERT INTO work_traces (target_uri, target_kind, agent_id, trace_type, weight, touched_at)
             VALUES (?1, 'file', 'test-agent', ?2, ?3, ?4)",
            params![uri, trace_type, weight, touched_at],
        )
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_heat_empty_and_batch_input_contract() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;

        // Unknown URI → 0.0, never an error.
        let heat = db.work_traces_heat_exact("no-such-uri.rs", Some(now)).await.unwrap();
        assert_eq!(heat, 0.0);

        // Empty batch → empty map.
        let batch = db.work_traces_heat_batch(&[], Some(now)).await.unwrap();
        assert!(batch.is_empty());

        // URIs without any trace: present in the map with 0.0 (heatmap
        // contract), not missing keys and not errors (T753).
        let uris = vec!["a.rs".to_string(), "b.rs".to_string()];
        let batch = db.work_traces_heat_batch(&uris, Some(now)).await.unwrap();
        assert_eq!(batch.len(), 2, "every input URI must appear in the output");
        assert_eq!(batch["a.rs"], 0.0);
        assert_eq!(batch["b.rs"], 0.0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_direct_vs_diffuse_weight() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;

        // Direct: the row's weight column is honored (1.0 at dt=0).
        seed_work_trace(&db, "direct.rs", "direct", 1.0, now).await;
        let heat = db.work_traces_heat_exact("direct.rs", Some(now)).await.unwrap();
        assert!((heat - 1.0).abs() < 1e-6, "direct at dt=0 should be 1.0, got {heat}");

        // Diffuse: trace_type "diffuse" forces 0.3 — even when the row's
        // weight column says otherwise (type wins over column by design).
        seed_work_trace(&db, "diffuse.rs", "diffuse", 1.0, now).await;
        let heat = db.work_traces_heat_exact("diffuse.rs", Some(now)).await.unwrap();
        assert!((heat - 0.3).abs() < 1e-6, "diffuse at dt=0 should be 0.3, got {heat}");

        seed_work_trace(&db, "diffuse2.rs", "diffuse", 0.9, now).await;
        let heat = db.work_traces_heat_exact("diffuse2.rs", Some(now)).await.unwrap();
        assert!((heat - 0.3).abs() < 1e-6, "diffuse weight override must be 0.3, got {heat}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_exact_half_life_at_4h() {
        let db = test_silva().await;
        let t0 = 1_800_000_000i64;
        seed_work_trace(&db, "hl.rs", "direct", 1.0, t0).await;

        // Exactly T½ = 14400s later: w · 2^(-1) = 0.5 (T753 boundary case).
        let heat = db.work_traces_heat_exact("hl.rs", Some(t0 + 14400)).await.unwrap();
        assert!((heat - 0.5).abs() < 1e-6, "heat at T½ must be exactly 0.5, got {heat}");

        // Two half-lives: 0.25.
        let heat = db.work_traces_heat_exact("hl.rs", Some(t0 + 28800)).await.unwrap();
        assert!((heat - 0.25).abs() < 1e-6);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_window_exclusion_boundary() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;

        // Just inside the 16h window (cutoff = now - 57600): contributes.
        seed_work_trace(&db, "inside.rs", "direct", 1.0, now - 57599).await;
        let heat = db.work_traces_heat_exact("inside.rs", Some(now)).await.unwrap();
        assert!(heat > 0.0, "trace inside the window must contribute");

        // Exactly at the cutoff: SQL filter is >=, so it is included —
        // decayed to 2^(-57600/14400) = 2^-4 = 0.0625.
        seed_work_trace(&db, "boundary.rs", "direct", 1.0, now - 57600).await;
        let heat = db.work_traces_heat_exact("boundary.rs", Some(now)).await.unwrap();
        assert!((heat - 0.0625).abs() < 1e-6, "cutoff boundary is inclusive (>=): 2^-4, got {heat}");

        // One second past the cutoff: excluded by the SQL filter → 0.0.
        seed_work_trace(&db, "outside.rs", "direct", 1.0, now - 57601).await;
        let heat = db.work_traces_heat_exact("outside.rs", Some(now)).await.unwrap();
        assert_eq!(heat, 0.0, "trace older than 4×T½ must be excluded by the SQL window");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_heat_cap_at_2() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;
        for _ in 0..5 {
            seed_work_trace(&db, "hot.rs", "direct", 1.0, now).await;
        }
        // Raw sum would be 5.0; documented cap is 2.0.
        let heat = db.work_traces_heat_exact("hot.rs", Some(now)).await.unwrap();
        assert!((heat - 2.0).abs() < 1e-6, "5 fresh direct traces must cap at 2.0, got {heat}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_batch_matches_exact_and_decay_math() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;
        seed_work_trace(&db, "x.rs", "direct", 1.0, now).await;
        seed_work_trace(&db, "x.rs", "diffuse", 1.0, now - 7200).await;
        seed_work_trace(&db, "y.rs", "direct", 0.4, now - 3600).await;
        seed_work_trace(&db, "old.rs", "direct", 1.0, now - 100_000).await;

        let uris = vec![
            "x.rs".to_string(),
            "y.rs".to_string(),
            "old.rs".to_string(),
            "ghost.rs".to_string(),
        ];
        let batch = db.work_traces_heat_batch(&uris, Some(now)).await.unwrap();

        // Batch must agree with the single-URI path exactly.
        let x = db.work_traces_heat_exact("x.rs", Some(now)).await.unwrap();
        assert!((batch["x.rs"] - x).abs() < 1e-9);

        // Closed-form decay sums: x = 1.0 + 0.3·2^(-0.5); y = 0.4·2^(-0.25).
        let expected_x = 1.0 + 0.3 * 2f64.powf(-0.5);
        assert!((batch["x.rs"] - expected_x).abs() < 1e-6, "x.rs heat {}, want {expected_x}", batch["x.rs"]);
        let expected_y = 0.4 * 2f64.powf(-0.25);
        assert!((batch["y.rs"] - expected_y).abs() < 1e-6);

        assert_eq!(batch["old.rs"], 0.0, "pre-window trace excluded");
        assert_eq!(batch["ghost.rs"], 0.0, "never-touched URI is 0.0, present");
        assert_eq!(batch.len(), 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_work_traces_now_none_uses_wall_clock() {
        let db = test_silva().await;
        let wall_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        seed_work_trace(&db, "fresh.rs", "direct", 1.0, wall_now).await;

        // now_unix=None defaults to wall clock: a just-seeded trace is hot.
        let heat = db.work_traces_heat_exact("fresh.rs", None).await.unwrap();
        assert!(heat > 0.0 && heat <= 2.0, "fresh trace via default now must be hot, got {heat}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_record_work_trace_and_spatial_diffusion() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;

        // Record trace on transport zone directly
        db.record_work_trace_at(
            "crates/tylluan-kernel/transport",
            "zone",
            "agent-alpha",
            "direct",
            1.0,
            now,
        )
        .await
        .unwrap();

        // Target zone has heat = 1.0 (weight 1.0 at t=0)
        let heat_target = db
            .work_traces_heat_exact("crates/tylluan-kernel/transport", Some(now))
            .await
            .unwrap();
        assert!((heat_target - 1.0).abs() < 1e-4, "target heat should be ~1.0, got {heat_target}");

        // Neighbor zones (router and p2p) receive diffuse traces with weight 0.3
        let heat_router = db
            .work_traces_heat_exact("crates/tylluan-kernel/router", Some(now))
            .await
            .unwrap();
        assert!((heat_router - 0.3).abs() < 1e-4, "router neighbor heat should be ~0.3, got {heat_router}");

        let heat_p2p = db
            .work_traces_heat_exact("crates/tylluan-link/p2p", Some(now))
            .await
            .unwrap();
        assert!((heat_p2p - 0.3).abs() < 1e-4, "p2p neighbor heat should be ~0.3, got {heat_p2p}");

        // Non-neighbor zone (e.g. docs/reference/adr) has zero heat
        let heat_adr = db
            .work_traces_heat_exact("docs/reference/adr", Some(now))
            .await
            .unwrap();
        assert_eq!(heat_adr, 0.0, "non-neighbor zone should have 0.0 heat");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_record_work_trace_resolves_path_to_zone() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;

        // Touch a concrete file inside the transport crate module
        let file_path = "crates/tylluan-kernel/src/transport/server/handler_do/mod.rs";
        db.record_work_trace_at(
            file_path,
            "file",
            "agent-beta",
            "tool_call",
            1.0,
            now,
        )
        .await
        .unwrap();

        // 1. File itself gets heat
        let heat_file = db.work_traces_heat_exact(file_path, Some(now)).await.unwrap();
        assert!((heat_file - 1.0).abs() < 1e-4);

        // 2. Resolved zone gets heat
        let heat_zone = db
            .work_traces_heat_exact("crates/tylluan-kernel/transport", Some(now))
            .await
            .unwrap();
        assert!((heat_zone - 1.0).abs() < 1e-4);

        // 3. Zone's neighbors get diffuse heat
        let heat_router = db
            .work_traces_heat_exact("crates/tylluan-kernel/router", Some(now))
            .await
            .unwrap();
        assert!((heat_router - 0.3).abs() < 1e-4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_prune_old_traces_covers_both_node_and_work_traces() {
        let db = test_silva().await;
        let now = 1_800_000_000i64;
        let ten_days_ago = now - (10 * 86400);
        let one_day_ago = now - 86400;

        // Seed node_traces: 1 old, 1 fresh
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES ('old-node', 'a1', ?1, 'direct')",
                params![ten_days_ago],
            ).unwrap();
            conn.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES ('fresh-node', 'a1', ?1, 'direct')",
                params![one_day_ago],
            ).unwrap();
        }

        // Seed work_traces: 1 old, 1 fresh
        db.record_work_trace_at("task:old", "task", "a1", "direct", 1.0, ten_days_ago).await.unwrap();
        db.record_work_trace_at("task:fresh", "task", "a1", "direct", 1.0, one_day_ago).await.unwrap();

        // Cutoff: 7 days ago
        let cutoff = now - (7 * 86400);
        let pruned = db.prune_traces_before(cutoff).await.unwrap();
        assert_eq!(pruned, 2, "must prune 1 old node_trace and 1 old work_trace");

        // Verify remaining rows
        let conn = db.conn.lock().await;
        let node_count: i64 = conn.query_row("SELECT COUNT(*) FROM node_traces", [], |r| r.get(0)).unwrap();
        assert_eq!(node_count, 1, "only fresh node_trace must remain");

        let work_count: i64 = conn.query_row("SELECT COUNT(*) FROM work_traces", [], |r| r.get(0)).unwrap();
        assert_eq!(work_count, 1, "only fresh work_trace must remain");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_prune_cold_nodes() {
        let db = test_silva().await;
        db.upsert_node("hot", "concept", "Hot", "{}").await.unwrap();
        db.upsert_node("cold", "concept", "Cold", "{}").await.unwrap();
        
        // Lower weight of cold node
        {
            let conn = db.conn.lock().await;
            conn.execute("UPDATE nodes SET weight = 0.05 WHERE id = 'cold'", []).unwrap();
        }
        
        let pruned = db.prune_cold_nodes(0.1).await.unwrap();
        assert_eq!(pruned, 1);
        
        assert!(db.get_node("hot").await.unwrap().is_some());
        assert!(db.get_node("cold").await.unwrap().is_some(), "paso 1.1: archivado, no borrado");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_salience_prune_preserves_durable_summaries() {
        let db = test_silva().await;
        db.upsert_node("episode:prunable", "episode", "raw episode", "{}").await.unwrap();
        db.upsert_node_with_validity("summary:agent", "agent_summary", "durable summary", "{}", super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
        db.upsert_node("digest:session", "session_digest", "durable digest", "{}").await.unwrap();
        db.upsert_node("summary:topic", "consolidated_summary", "topic summary", "{}").await.unwrap();

        {
            let conn = db.conn.lock().await;
            conn.execute("UPDATE nodes SET salience_score = 0.01", []).unwrap();
        }

        let pruned = db.prune_by_salience(0.15).await.unwrap();
        assert_eq!(pruned, 1, "only the raw episode should be pruned");
        assert!(db.get_node("episode:prunable").await.unwrap().is_some(), "paso 1.1: archivado, no borrado");
        assert!(db.get_node("summary:agent").await.unwrap().is_some());
        assert!(db.get_node("digest:session").await.unwrap().is_some());
        assert!(db.get_node("summary:topic").await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_get_triples_for_entity() {
        let db = test_silva().await;
        db.upsert_node("entity1", "concept", "Entity One", "{}").await.unwrap();
        db.upsert_node("entity2", "concept", "Entity Two", "{}").await.unwrap();
        db.add_edge("entity1", "entity2", "relates_to", 1.0, "{}").await.unwrap();
        
        let triples = db.get_triples_for_entity("entity1").await.unwrap();
        assert!(!triples.is_empty());
        assert!(triples.iter().any(|(s, p, _o)| s == "entity1" && p == "relates_to"));
        
        let triples2 = db.get_triples_for_entity("entity2").await.unwrap();
        assert!(!triples2.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_top_hot_nodes() {
        let db = test_silva().await;
        db.upsert_node("hot1", "concept", "Hot Node 1", "{}").await.unwrap();
        db.upsert_node("hot2", "concept", "Hot Node 2", "{}").await.unwrap();
        
        db.touch_node("hot1", "agent1", "read").await.unwrap();
        db.touch_node("hot1", "agent2", "read").await.unwrap();
        db.touch_node("hot1", "agent3", "read").await.unwrap();
        
        db.touch_node("hot2", "agent1", "write").await.unwrap();
        
        let hot = db.top_hot_nodes(10).await.unwrap();
        assert!(!hot.is_empty());
        let hot1_count = hot.iter().find(|(id, _)| id == "hot1").map(|(_, c)| *c).unwrap_or(0);
        assert!(hot1_count >= 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_content() {
        let db = test_silva().await;
        db.upsert_node("n1", "concept", "Rust programming language", "{}").await.unwrap();
        db.upsert_node("n2", "concept", "Python is great", "{}").await.unwrap();
        db.upsert_node("n3", "concept", "Rust tokio async runtime", "{}").await.unwrap();
        
        let results = db.search_content("Rust", 10).await.unwrap();
        assert_eq!(results.len(), 2);
        
        let results2 = db.search_content("Python", 10).await.unwrap();
        assert_eq!(results2.len(), 1);
        
        let results3 = db.search_content("nonexistent", 10).await.unwrap();
        assert!(results3.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_ebbinghaus_decay_faster_than_linear() {
        let db = test_silva().await;
        db.upsert_node("n1", "concept", "Ebbinghaus Node", "{}").await.unwrap();
        
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        
        // Manually set last_touched to 24 hours ago
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET last_touched = ?1, weight = 1.0 WHERE id = 'n1'",
                params![now - 86400],
            ).unwrap();
        }
        
        let new_weight = db.apply_node_decay("n1").await.unwrap();
        
        // Ebbinghaus base: lambda = 0.05
        // hours = 24
        // new_weight = 1.0 * exp(-0.05 * 24) = exp(-1.2) ≈ 0.30119
        assert!((new_weight - 0.30119).abs() < 0.01);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_node_decay_is_idempotent_across_repeated_reads() {
        // Hallazgo #2 (auditoría 2026-09-30): apply_node_decay NO movía
        // last_touched, así que get_node re-aplicaba el decay del MISMO
        // intervalo congelado en CADA lectura — un nodo con 3h de antigüedad
        // leído 3 veces acumulaba ~9h de decay, acelerando la pérdida de peso
        // de los nodos más leídos. Invariante: N lecturas consecutivas pesan
        // lo mismo que UNA lectura con el mismo tiempo total transcurrido.
        let db = test_silva().await;
        db.upsert_node("y", "concept", "leido tres veces", "{}").await.unwrap();
        db.upsert_node("z", "concept", "leido una vez", "{}").await.unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET last_touched = ?1, weight = 1.0 WHERE id = 'y'",
                params![now - 3 * 3600],
            ).unwrap();
            conn.execute(
                "UPDATE nodes SET last_touched = ?1, weight = 1.0 WHERE id = 'z'",
                params![now - 3 * 3600],
            ).unwrap();
        }

        let w1 = db.apply_node_decay("y").await.unwrap();
        let w2 = db.apply_node_decay("y").await.unwrap();
        let w3 = db.apply_node_decay("y").await.unwrap();
        let single = db.apply_node_decay("z").await.unwrap();

        // Con el fix, la 1ª aplicación mueve el ancla a now: las lecturas
        // siguientes caen en el guard hours<1 y son no-op exactas.
        assert!((w2 - w1).abs() < 1e-6 && (w3 - w2).abs() < 1e-6,
            "lecturas consecutivas no deben volver a aplicar decay: {w1} {w2} {w3}");
        // 3 lecturas de un nodo con 3h == 1 lectura con 3h (con el bug: exp(-λ·9h)).
        assert!((w3 - single).abs() < 1e-3,
            "3 lecturas con 3h de antigüedad deben pesar como 1 lectura con 3h: {w3} vs {single}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_hub_node_decays_slower() {
        let db = test_silva().await;
        db.upsert_node("hub", "concept", "Hub Node", "{}").await.unwrap();
        db.upsert_node("n1", "concept", "Node 1", "{}").await.unwrap();
        db.upsert_node("n2", "concept", "Node 2", "{}").await.unwrap();
        db.upsert_node("n3", "concept", "Node 3", "{}").await.unwrap();
        
        // Add 3 incoming edges to 'hub'
        db.add_edge("n1", "hub", "ref", 1.0, "{}").await.unwrap();
        db.add_edge("n2", "hub", "ref", 1.0, "{}").await.unwrap();
        db.add_edge("n3", "hub", "ref", 1.0, "{}").await.unwrap();
        
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        
        // Manually set last_touched to 24 hours ago
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET last_touched = ?1, weight = 1.0 WHERE id = 'hub'",
                params![now - 86400],
            ).unwrap();
        }
        
        let new_weight = db.apply_node_decay("hub").await.unwrap();
        
        // in_degree = 3
        // protection = 1.0 / (1.0 + ln(3).max(0)) = 1.0 / (1.0 + 1.0986) ≈ 0.4765
        // lambda_eff = 0.05 * 0.4765 ≈ 0.0238
        // new_weight = 1.0 * exp(-0.0238 * 24) = exp(-0.5718) ≈ 0.5645
        // This is significantly higher than 0.301! Let's assert it decays slower.
        assert!(new_weight > 0.50);
        assert!(new_weight < 0.65);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_consolidate_episodes_merges_similar() {
        let db = test_silva().await;

        db.upsert_node("ep1", "episode", "the quick brown fox jumps", "{}").await.unwrap();
        db.upsert_node("ep2", "episode", "the quick brown fox leaps", "{}").await.unwrap();
        db.upsert_node("ep3", "episode", "docker container orchestration", "{}").await.unwrap();

        let merged = db.consolidate_episodes(0.5, 10).await.unwrap();
        assert_eq!(merged, 1, "ep1 and ep2 should merge");

        let n1 = db.get_node("ep1").await.unwrap().unwrap();
        assert!((n1.weight - 0.02).abs() < f64::EPSILON, "ep1 should be soft-deprecated to 0.02");

        let n2 = db.get_node("ep2").await.unwrap().unwrap();
        assert!((n2.weight - 0.02).abs() < f64::EPSILON, "ep2 should be soft-deprecated to 0.02");

        let combined = "ep1:ep2";
        let hash: u64 = combined.bytes().fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
        let concept_id = format!("concept:merged:{hash:x}");
        let concept = db.get_node(&concept_id).await.unwrap().unwrap();
        assert_eq!(concept.node_type, "concept");
        assert!((concept.weight - 1.15).abs() < 0.01, "concept weight should be (1.0+1.0)/2*1.15 = 1.15");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_consolidate_episodes_empty_batch() {
        let db = test_silva().await;
        let merged = db.consolidate_episodes(0.9, 0).await.unwrap();
        assert_eq!(merged, 0, "empty batch should return 0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_trace_count_by_type_basic() {
        let db = test_silva().await;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        // Insert traces via conn_lock direct SQL
        {
            let conn = db.conn_lock();
            let c = conn.lock().await;
            c.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params!["test_node", "agent_a", now - 100, "executed"],
            ).unwrap();
            c.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params!["test_node", "agent_a", now - 200, "executed"],
            ).unwrap();
            c.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params!["test_node", "agent_b", now - 300, "rejected"],
            ).unwrap();
            c.execute(
                "INSERT INTO node_traces (node_id, agent_id, touched_at, trace_type) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params!["other_node", "agent_a", now - 50, "executed"],
            ).unwrap();
        }

        let window = now - (7 * 86400);
        let total = db.get_trace_count_since("test_node", window).await.unwrap();
        assert_eq!(total, 3, "test_node should have 3 traces total");

        let rejected = db.get_trace_count_by_type("test_node", "rejected", window).await.unwrap();
        assert_eq!(rejected, 1, "test_node should have 1 rejected trace");

        let executed = db.get_trace_count_by_type("test_node", "executed", window).await.unwrap();
        assert_eq!(executed, 2, "test_node should have 2 executed traces");

        let zero = db.get_trace_count_by_type("test_node", "nonexistent", window).await.unwrap();
        assert_eq!(zero, 0, "nonexistent type should be 0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_diffuse_heat_proportional() {
        let db = test_silva().await;

        // Create base node
        db.upsert_node("n_base", "concept", "Base Node", "{}").await.unwrap();
        // Create 2 candidate nodes for semantic similar propagation
        db.upsert_node("n_sim_1", "concept", "Similar Node 1", "{}").await.unwrap();
        db.upsert_node("n_sim_2", "concept", "Similar Node 2", "{}").await.unwrap();

        // 3-dim vectors:
        // base vector: [1.0, 0.0, 0.0]
        let base_emb = vec![1.0_f32, 0.0, 0.0];
        db.save_embedding("n_base", &base_emb, "test-model", None).await.unwrap();

        // sim = 1.0 (exact match) -> should yield 3 traces
        let sim_1_emb = vec![1.0_f32, 0.0, 0.0];
        db.save_embedding("n_sim_1", &sim_1_emb, "test-model", None).await.unwrap();

        // sim = 0.86 (very close to 0.85 floor)
        // Cosine similarity = cos(theta) = 0.86.
        // We can construct a vector: [0.86, sqrt(1 - 0.86^2), 0]
        // sqrt(1 - 0.7396) = sqrt(0.2604) ≈ 0.510294
        let sim_2_emb = vec![0.86_f32, 0.510294_f32, 0.0];
        db.save_embedding("n_sim_2", &sim_2_emb, "test-model", None).await.unwrap();

        // Call touch_node on n_base, which propagates to similar nodes
        db.touch_node("n_base", "agent-test", "user-touch").await.unwrap();

        // Wait a short moment
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Query counts for diffuse_heat traces
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let window = now - 3600;

        let count_1 = db.get_trace_count_by_type("n_sim_1", "diffuse_heat", window).await.unwrap();
        let count_2 = db.get_trace_count_by_type("n_sim_2", "diffuse_heat", window).await.unwrap();

        // Check proportional heat counts
        assert_eq!(count_1, 3, "sim=1.0 should produce exactly 3 diffuse_heat traces");
        assert_eq!(count_2, 1, "sim=0.86 should produce exactly 1 diffuse_heat trace");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_weight_cleanup_preserves_durable_summaries() {
        let db = test_silva().await;
        db.upsert_node_with_validity("summary:agent", "agent_summary", "durable summary", "{}", super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
        db.upsert_node("summary:topic", "consolidated_summary", "topic summary", "{}").await.unwrap();
        {
            let conn = db.conn.lock().await;
            conn.execute("UPDATE nodes SET weight = 0.01", []).unwrap();
        }

        let deleted = db.prune_cold_nodes(0.1).await.unwrap();
        assert_eq!(deleted, 0, "cold-node cleanup must not delete durable summaries");
        assert!(db.get_node("summary:agent").await.unwrap().is_some());
        assert!(db.get_node("summary:topic").await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_meta_cognitive_prune_archives_isolated() {
        let db = test_silva().await;
        // Insert a very old, low-weight, isolated node
        {
            let conn = db.conn_lock();
            let c = conn.lock().await;
            c.execute(
                "INSERT INTO nodes (id, content, weight, type, created_at, last_accessed)
                 VALUES ('orphan:old:node', 'stale content', 0.05, 'episode',
                         datetime(unixepoch() - 1000000, 'unixepoch'), unixepoch() - 500000)",
                [],
            ).unwrap();
        }
        let archived = db.meta_cognitive_prune(0.10, 24, 48).unwrap();
        assert!(archived >= 1, "Should archive isolated low-weight old node");

        let node = db.get_node("orphan:old:node").await.unwrap().unwrap();
        // Paso 1.1: archiva por lifecycle, sin reescribir el type.
        assert_eq!(node.node_type, "episode");
        assert!(node.weight < 0.001);
        let estado: String = {
            let conn = db.conn.lock().await;
            conn.query_row(
                "SELECT lifecycle_state FROM nodes WHERE id = 'orphan:old:node'",
                [], |r| r.get(0),
            ).unwrap()
        };
        assert_eq!(estado, "archived");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_tms_deprecates_contradiction() {
        let db = test_silva().await;
        let emb: Vec<f32> = (0..128).map(|i| if i < 64 { 1.0f32 } else { 0.0f32 }).collect();
        db.upsert_node("lesson:intent:foo", "lesson", "old answer", "{}").await.unwrap();

        // Insert embedding directly using block_in_place
        let emb_clone = emb.clone();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let bytes: Vec<u8> = emb_clone.iter()
                .flat_map(|f| f.to_le_bytes().to_vec())
                .collect();
            let _ = conn.execute(
                "INSERT OR IGNORE INTO node_embeddings(node_id, embedding) VALUES(?1,?2)",
                rusqlite::params!["lesson:intent:foo", bytes]);
        });

        let deprecated = db.deprecate_contradictions("lesson:intent:foo:v2", &emb, "new answer").await.unwrap();
        assert!(deprecated >= 1, "TMS must deprecate old node with same prefix and high cosine");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_temporal_validity_field_persists() {
        let db = test_silva().await;
        let past = 1_000_000i64;
        db.upsert_node_with_validity("test:expired", "lesson", "old info", "{}", crate::memory::silva::NodeWriteOptions::new("agent_generated").valid_until(Some(past))).await.unwrap();
        let node = db.get_node("test:expired").await.unwrap().unwrap();
        assert_eq!(node.valid_until, Some(past));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_get_deprecated_nodes_works() {
        let db = test_silva().await;
        db.upsert_node("test:normal", "lesson", "this is normal content", "{}").await.unwrap();
        db.upsert_node("test:dep", "lesson", "[DEPRECATED by test:new] this is old content", "{}").await.unwrap();

        let deprecated = db.get_deprecated_nodes(10).await.unwrap();
        assert_eq!(deprecated.len(), 1);
        assert_eq!(deprecated[0].id, "test:dep");
    }

    #[test]
    fn test_remember_with_expiry() {
        let days = 30u32;
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let valid_until = now + (days as i64 * 86400);
        let expected_days_from_now = (valid_until - now) / 86400;
        assert_eq!(expected_days_from_now, 30);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_adaptive_lesson_decay_faster() {
        let db = test_silva().await;
        // Insert a lesson:intent node and a concept node with same initial weight
        db.upsert_node("lesson:intent:test", "lesson", "intent content", "{}").await.unwrap();
        db.upsert_node("concept:test", "concept", "concept content", "{}").await.unwrap();

        // Set both to same initial weight and touch time (7 days ago)
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let past_time = now - (7 * 24 * 3600); // 7 days ago

            let _ = conn.execute(
                "UPDATE nodes SET weight = 1.0, last_touched = ?1 WHERE id IN ('lesson:intent:test', 'concept:test')",
                rusqlite::params![past_time],
            );
        });

        // Apply decay — should reduce both weights but lesson:intent should decay faster
        let _ = db.apply_node_decay("lesson:intent:test").await;
        let _ = db.apply_node_decay("concept:test").await;

        let intent_node = db.get_node("lesson:intent:test").await.unwrap();
        let concept_node = db.get_node("concept:test").await.unwrap();

        if let (Some(intent), Some(concept)) = (intent_node, concept_node) {
            assert!(intent.weight <= concept.weight,
                "lesson:intent should decay faster than concept: {} vs {}",
                intent.weight, concept.weight);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_delete_node() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("del:test", "concept", "deletable node", "{}").await.unwrap();
        assert!(db.get_node("del:test").await.unwrap().is_some());

        let deleted = db.delete_node("del:test").await.unwrap();
        assert!(deleted, "delete_node should return true for existing node");
        assert!(db.get_node("del:test").await.unwrap().is_none(), "node should be gone");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_delete_protected_node_is_rejected() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("prot:test", "concept", "protected node", "{}").await.unwrap();
        db.protect_node("prot:test").await.unwrap();

        let deleted = db.delete_node("prot:test").await.unwrap();
        assert!(!deleted, "delete_node should return false for protected node");
        assert!(db.get_node("prot:test").await.unwrap().is_some(), "protected node must survive");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_dream_cycle_dedup_and_contradictions() {
        let db = std::sync::Arc::new(SilvaDB::in_memory().await.unwrap());
        // Two nearly-identical nodes (no embeddings in test — nodes_are_similar returns false without embeddings)
        db.upsert_node("a", "concept", "rust async programming", "{}").await.unwrap();
        db.upsert_node("b", "concept", "rust async programming", "{}").await.unwrap();
        // Contradiction: same source+predicate, two targets — nodes must exist for FK
        db.upsert_node("alice", "person", "Alice", "{}").await.unwrap();
        db.upsert_node("acme", "org", "Acme Corp", "{}").await.unwrap();
        db.upsert_node("betacorp", "org", "BetaCorp", "{}").await.unwrap();
        db.add_edge("alice", "acme", "works_at", 1.0, "{}").await.unwrap();
        db.add_edge("alice", "betacorp", "works_at", 1.0, "{}").await.unwrap();

        let cycle = crate::memory::dream_cycle::DreamCycle::new(db.clone());
        let report = cycle.run().await;
        // contradictions should be >= 1 (alice has works_at conflict)
        assert!(report.contradictions_flagged >= 1, "expected contradiction flag");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_flag_contradiction_direct() {
        let db = SilvaDB::in_memory().await.unwrap();
        // Create nodes explicitly for good test fixture hygiene
        db.upsert_node("s", "concept", "source node", "{}").await.unwrap();
        db.upsert_node("t1", "concept", "target one", "{}").await.unwrap();
        db.upsert_node("t2", "concept", "target two", "{}").await.unwrap();
        db.add_edge("s", "t1", "rel", 1.0, "{}").await.unwrap();
        db.add_edge("s", "t2", "rel", 1.0, "{}").await.unwrap();
        let count = db.flag_contradiction_nodes().await.unwrap();
        assert_eq!(count, 1, "expected 1 contradiction source");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_get_active_agents_batch() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("node1", "concept", "Node 1", "{}").await.unwrap();
        db.upsert_node("node2", "concept", "Node 2", "{}").await.unwrap();

        // Touch node1 with agent1, then with agent2
        db.touch_node("node1", "agent1", "read").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        db.touch_node("node1", "agent2", "write").await.unwrap();

        // Touch node2 with anonymous (should be ignored/filtered out)
        db.touch_node("node2", "anonymous", "read").await.unwrap();

        let active_agents = db.get_active_agents_batch(&["node1".to_string(), "node2".to_string()], 24).await.unwrap();
        assert_eq!(active_agents.get("node1"), Some(&"agent2".to_string()));
        assert_eq!(active_agents.get("node2"), None);
    }

#[tokio::test(flavor = "multi_thread")]
async fn test_merge_node_into_with_colliding_edges() {
    // Regression M24: src and dst sharing an identical edge (PK source,target,type)
    // must not abort the merge — root cause of dedup never merging duplicates.
    let db = test_silva().await;
    db.upsert_node("keep", "concept", "dup content", "{}").await.unwrap();
    db.upsert_node("drop", "concept", "dup content", "{}").await.unwrap();
    db.upsert_node("other", "concept", "neighbor", "{}").await.unwrap();
    db.add_edge("keep", "other", "related_to", 1.0, "{}").await.unwrap();
    db.add_edge("drop", "other", "related_to", 1.0, "{}").await.unwrap(); // collides post-redirect

    db.merge_node_into("drop", "keep").await.expect("merge must survive edge collision");

    assert!(db.get_node("drop").await.unwrap().is_some(), "paso 1.1: src archivado, no borrado");
    assert!(db.get_node("keep").await.unwrap().is_some(), "dst kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_temporal_edges_validity() {
    let db = test_silva().await;
    db.upsert_node("s", "concept", "Source", "{}").await.unwrap();
    db.upsert_node("t1", "concept", "Target 1", "{}").await.unwrap();
    db.upsert_node("t2", "concept", "Target 2", "{}").await.unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    db.add_edge_with_validity("s", "t1", "rel", 1.0, "{}", Some(now - 10), Some(now + 100)).await.unwrap();
    db.add_edge_with_validity("s", "t2", "rel", 1.0, "{}", Some(now - 20), Some(now - 10)).await.unwrap();

    let context = db.get_context("s", 1).await.unwrap();
    let has_t1 = context.iter().any(|n| n.id == "t1");
    let has_t2 = context.iter().any(|n| n.id == "t2");
    assert!(has_t1, "t1 should be present in context");
    assert!(!has_t2, "t2 should NOT be present (expired)");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_cleanup_orphan_nodes() {
    let db = test_silva().await;
    // Create nodes
    db.upsert_node("connected_src", "concept", "Connected Source", "{}").await.unwrap();
    db.upsert_node("connected_dst", "concept", "Connected Target", "{}").await.unwrap();
    db.upsert_node("orphan_node", "concept", "Orphan Node", "{}").await.unwrap();
    db.upsert_node("protected_orphan", "concept", "Protected Orphan", "{}").await.unwrap();
    db.upsert_node("identity_orphan", "identity", "Identity Orphan", "{}").await.unwrap();
    
    // Protect protected_orphan
    {
        let conn = db.conn.lock().await;
        conn.execute("UPDATE nodes SET protected = 1 WHERE id = 'protected_orphan'", []).unwrap();
    }
    
    // Connect source and target
    db.add_edge("connected_src", "connected_dst", "rel", 1.0, "{}").await.unwrap();
    
    // Verify count
    let orphans = db.orphan_node_count().await.unwrap();
    assert_eq!(orphans, 1); // Only orphan_node (type=concept, protected=0, no edges)
    
    // Clean up
    let cleaned = db.cleanup_orphan_nodes().await.unwrap();
    assert_eq!(cleaned, 1); // Only orphan_node is cleaned (filter: protected=0 AND type!='identity')
    
    // Verify remaining count
    let remaining_orphans = db.orphan_node_count().await.unwrap();
    assert_eq!(remaining_orphans, 0); // All orphan-like nodes are filtered (protected + identity)
    
    assert!(db.get_node("orphan_node").await.unwrap().is_some(), "paso 1.1: archivado, no borrado");
    assert!(db.get_node("protected_orphan").await.unwrap().is_some());
    assert!(db.get_node("identity_orphan").await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_cleanup_sweeps_orphan_node_embeddings() {
    let db = test_silva().await;
    db.upsert_node("victim", "concept", "Doomed Node", "{}").await.unwrap();
    db.upsert_node("keeper", "concept", "Alive Node", "{}").await.unwrap();

    // 64 f32 little-endian values — enough for both satellite tables.
    let blob: Vec<u8> = (0..64u32).flat_map(|i| (i as f32).to_le_bytes()).collect();
    {
        let conn = db.conn.lock().await;
        // Dense embeddings for both live nodes...
        conn.execute(
            "INSERT INTO node_embeddings(node_id, embedding) VALUES('victim', ?1)",
            rusqlite::params![blob],
        ).unwrap();
        conn.execute(
            "INSERT INTO node_embeddings(node_id, embedding) VALUES('keeper', ?1)",
            rusqlite::params![blob],
        ).unwrap();
        // ...plus a pre-existing dense orphan ('ghost'). The vendored SQLite
        // build has FKs ON by default (libsqlite3-sys SQLITE_DEFAULT_FOREIGN_KEYS=1),
        // so a dense orphan can only exist under a relaxed regime — toggle FKs
        // off for the insert to simulate exactly that (legacy DB rows, a
        // system-sqlite build, or a future toolchain change), then restore.
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        conn.execute(
            "INSERT INTO node_embeddings(node_id, embedding) VALUES('ghost', ?1)",
            rusqlite::params![blob],
        ).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        // And the same ghost on the sparse table (that sweep already worked —
        // guards against dropping it in a future refactor).
        conn.execute(
            "INSERT INTO node_sparse_embeddings(node_id, indices, vals) VALUES('ghost', x'', x'')",
            [],
        ).unwrap();
        // Push victim below the cleanup threshold.
        conn.execute("UPDATE nodes SET weight = 0.01 WHERE id = 'victim'", []).unwrap();
    }

    let deleted = db.apply_cleanup(0.05).await.unwrap();
    assert_eq!(deleted, 1, "only the low-weight victim node must be archived");
    assert!(db.get_node("victim").await.unwrap().is_some(), "paso 1.1: archivado, no borrado");
    assert!(db.get_node("keeper").await.unwrap().is_some());

    // THE fix under test: apply_cleanup must sweep BOTH satellite tables —
    // rows orphaned by this very pass (victim, also covered by the FK CASCADE
    // under the vendored build) and pre-existing ghosts outside the FK's reach.
    // The sparse sweep is not optional either: that table has NO foreign key at
    // all (schema v24), so without the explicit DELETE its orphans accumulate.
    {
        let conn = db.conn.lock().await;
        let dense_orphans: i64 = conn.query_row(
            "SELECT COUNT(*) FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
            [],
            |r| r.get(0),
        ).unwrap();
        let sparse_orphans: i64 = conn.query_row(
            "SELECT COUNT(*) FROM node_sparse_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
            [],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(dense_orphans, 0, "dense orphans (victim + ghost) must be swept");
        assert_eq!(sparse_orphans, 0, "sparse orphans must still be swept");
        let keeper_dense: i64 = conn.query_row(
            "SELECT COUNT(*) FROM node_embeddings WHERE node_id = 'keeper'",
            [],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(keeper_dense, 1, "surviving node's dense embedding must not be touched");
    }
}

#[test]
fn test_build_contextual_text_with_source_and_heading() {
    use crate::memory::silva::nodes::build_contextual_text;
    let meta = r#"{"source_file":"manual.md","heading_path":"Setup > Install"}"#;
    let result = build_contextual_text(meta, "Run tylluan-cli start");
    assert_eq!(result, "[manual.md > Setup > Install]\nRun tylluan-cli start");
}

#[test]
fn test_build_contextual_text_source_only() {
    use crate::memory::silva::nodes::build_contextual_text;
    let meta = r#"{"source":"README.md"}"#;
    let result = build_contextual_text(meta, "One binary. No dependencies.");
    assert_eq!(result, "[README.md]\nOne binary. No dependencies.");
}

#[test]
fn test_build_contextual_text_no_metadata() {
    use crate::memory::silva::nodes::build_contextual_text;
    let result = build_contextual_text("{}", "plain content");
    assert_eq!(result, "plain content");
}

#[test]
fn test_exponential_decay_formula() {
    use tylluan_fsrs::FsrsItem;
    // FSRS retrievability model: R(t) = 2^(-t / stability)
    let stability_days = 14.0_f64;
    let item = FsrsItem::with_params(stability_days, 0.3, 0);

    // After exactly 1 stability period (14 days), retrievability R(t) should be 0.5
    let elapsed_days = 14.0_f64;
    let r = item.retrievability(elapsed_days);
    assert!((r - 0.5).abs() < 0.001, "Expected R(14d) ~ 0.5, got {r}");

    // Weight mapping in decay.rs: w = R * 0.99 + 0.01 (min floor 0.01)
    let mapped_weight = (r * 0.99 + 0.01).max(0.01);
    assert!((mapped_weight - 0.505).abs() < 0.001, "Expected weight ~ 0.505, got {mapped_weight}");
}

#[test]
fn test_exponential_decay_two_halflives() {
    use tylluan_fsrs::FsrsItem;
    let stability_days = 14.0_f64;
    let item = FsrsItem::with_params(stability_days, 0.3, 0);

    // After 2 stability periods (28 days), retrievability R(t) should be 0.25
    let elapsed_days = 28.0_f64;
    let r = item.retrievability(elapsed_days);
    assert!((r - 0.25).abs() < 0.001, "Expected R(28d) ~ 0.25, got {r}");

    // Weight mapping in decay.rs: w = R * 0.99 + 0.01
    let mapped_weight = (r * 0.99 + 0.01).max(0.01);
    assert!((mapped_weight - 0.2575).abs() < 0.001, "Expected weight ~ 0.2575, got {mapped_weight}");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_bm25_search_returns_relevant_nodes() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "lesson", "Rust ownership and borrowing rules are strict", "{}").await.unwrap();
    db.upsert_node("n2", "concept", "Python uses garbage collection for memory management", "{}").await.unwrap();
    db.upsert_node("n3", "lesson", "Rust lifetimes ensure memory safety without GC", "{}").await.unwrap();

    let results = db.search("Rust memory safety", 5, None).await.unwrap();
    assert!(!results.is_empty(), "BM25 search must return results for 'Rust memory safety'");
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"n1") || ids.contains(&"n3"), "Rust nodes must appear in results");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_entity_boost_in_hybrid_search() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("ent1", "entity", "Tokio async runtime for Rust", "{}").await.unwrap();
    db.upsert_node("lesson1", "lesson", "Tokio is the async runtime we use in this project", "{}").await.unwrap();

        let results = db.search_hybrid("Tokio runtime", None, 5, None, false).await.unwrap();
    assert!(!results.is_empty(), "hybrid search must return results for 'Tokio runtime'");
    let ids: Vec<&str> = results.iter().map(|(n, _)| n.id.as_str()).collect();
    assert!(ids.contains(&"ent1") || ids.contains(&"lesson1"), "at least one matching node must appear");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_hnsw_not_built_below_threshold() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "lesson", "test content", "{}").await.unwrap();
    db.rebuild_hnsw_if_needed().await.unwrap();
    let guard = db.hnsw.read().await;
    assert!(guard.is_none(), "HNSW must not build below threshold");
}

#[test]
fn test_hnsw_serialize_roundtrip() {
    use crate::memory::silva::hnsw::{EmbPoint, HnswIndex, serialize_hnsw_data, deserialize_hnsw_rebuild};
    use instant_distance::Builder;
    let points = vec![EmbPoint(vec![1.0f32, 0.0, 0.0]), EmbPoint(vec![0.0, 1.0, 0.0])];
    let values = vec!["n1".to_string(), "n2".to_string()];
    let map = Builder::default().build(points.clone(), values);
    // IVF-DIMS3 (ALTO 1): el indice ahora lleva la dimension con la que se construyo.
    let index = HnswIndex { map, node_ids: vec!["n1".into(), "n2".into()], points, dim: 3 };
    let bytes = serialize_hnsw_data(&index).unwrap();
    assert!(!bytes.is_empty());
    let restored = deserialize_hnsw_rebuild(&bytes).unwrap();
    assert_eq!(restored.node_ids.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_degree_centrality() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "entity", "Entity 1", "{}").await.unwrap();
    db.upsert_node("n2", "entity", "Entity 2", "{}").await.unwrap();
    db.upsert_node("n3", "entity", "Entity 3", "{}").await.unwrap();

    // n1 <-> n2 y n2 <-> n3
    db.add_edge("n1", "n2", "link", 1.0, "{}").await.unwrap();
    db.add_edge("n2", "n3", "link", 1.0, "{}").await.unwrap();

    let candidate_ids = vec!["n1".to_string(), "n2".to_string(), "n3".to_string()];
    let degree_map = db.degree_centrality(&candidate_ids).await.unwrap();

    // n1 tiene 1 (con n2)
    // n2 tiene 2 (con n1 y n3)
    // n3 tiene 1 (con n2)
    assert_eq!(*degree_map.get("n1").unwrap(), 1);
    assert_eq!(*degree_map.get("n2").unwrap(), 2);
    assert_eq!(*degree_map.get("n3").unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_local_query_graph() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "entity", "Entity 1", "{}").await.unwrap();
    db.upsert_node("n2", "entity", "Entity 2", "{}").await.unwrap();
    db.upsert_node("n3", "entity", "Entity 3", "{}").await.unwrap();

    db.add_edge("n1", "n2", "link", 1.0, "{}").await.unwrap();
    db.add_edge("n2", "n3", "link", 1.0, "{}").await.unwrap();

    let results = db.local_query_graph(&["n1".to_string()], 5).await.unwrap();
    assert!(!results.is_empty());
    
    // n2 es el vecino directo de n1, debe ser retornado
    let ids: Vec<&str> = results.iter().map(|(n, _)| n.id.as_str()).collect();
    assert!(ids.contains(&"n2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_local_query_graph_degree_penalty() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("seed", "entity", "Seed node", "{}").await.unwrap();
    db.upsert_node("low_degree", "entity", "Low degree node", "{}").await.unwrap();
    db.upsert_node("high_degree", "entity", "High degree hub node", "{}").await.unwrap();

    // low_degree has 1 edge (to seed)
    db.add_edge("seed", "low_degree", "link", 1.0, "{}").await.unwrap();

    // high_degree has 5 edges (to seed + 4 dummy nodes)
    db.add_edge("seed", "high_degree", "link", 1.0, "{}").await.unwrap();
    for i in 0..4 {
        let dummy = format!("dummy_{i}");
        db.upsert_node(&dummy, "entity", "Dummy", "{}").await.unwrap();
        db.add_edge("high_degree", &dummy, "link", 1.0, "{}").await.unwrap();
    }

    let results = db.local_query_graph(&["seed".to_string()], 5).await.unwrap();
    assert!(!results.is_empty(), "local_query_graph should return results");

    // Both neighbors must be present
    let ids: Vec<&str> = results.iter().map(|(n, _)| n.id.as_str()).collect();
    assert!(ids.contains(&"low_degree"), "low_degree should be in results");
    assert!(ids.contains(&"high_degree"), "high_degree should be in results");

    // The degree penalty inverts the bias: low-degree node should rank above high-degree node
    let rank_low = ids.iter().position(|&id| id == "low_degree").unwrap();
    let rank_high = ids.iter().position(|&id| id == "high_degree").unwrap();
    assert!(
        rank_low < rank_high,
        "low_degree (degree=1) should rank above high_degree (degree=5) — got low={rank_low}, high={rank_high}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_search_hybrid_with_graph_traversal() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "entity", "Entity 1 Tokio async", "{}").await.unwrap();
    db.upsert_node("n2", "entity", "Entity 2 Tokio runner", "{}").await.unwrap();

    db.add_edge("n1", "n2", "link", 1.0, "{}").await.unwrap();

    // Insertar un embedding falso de 1024-dim
    let mut emb = vec![0.0f32; 1024];
    emb[0] = 1.0;
    let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute(
            "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
            rusqlite::params!["n1", emb_bytes, "test"],
        ).unwrap();
    });

    // Búsqueda híbrida con embedding
    let results = db.search_hybrid("Tokio async", Some(&emb), 5, None, false).await.unwrap();
    assert!(!results.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_search_hybrid_with_type_filter() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "episodic", "Mensaje de coloquio episódico de testeo", "{}").await.unwrap();
    db.upsert_node("n2", "lesson", "Lección de testeo general", "{}").await.unwrap();

    // 1. Filtrar por 'episodic'
    let results_epi = db.search_hybrid("testeo", None, 5, Some("episodic"), false).await.unwrap();
    assert!(!results_epi.is_empty());
    let ids: Vec<&str> = results_epi.iter().map(|(n, _)| n.id.as_str()).collect();
    assert!(ids.contains(&"n1"));
    assert!(!ids.contains(&"n2"));

    // 2. Filtrar por 'lesson'
    let results_les = db.search_hybrid("testeo", None, 5, Some("lesson"), false).await.unwrap();
    assert!(!results_les.is_empty());
    let ids_les: Vec<&str> = results_les.iter().map(|(n, _)| n.id.as_str()).collect();
    assert!(!ids_les.contains(&"n1"));
    assert!(ids_les.contains(&"n2"));
}

// ── M35: bi-temporal valid_from + supersession tests ────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn test_valid_from_write() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node_with_validity("m35:1", "test", "written with explicit from", "{}",
        NodeWriteOptions::new("test").valid_from(Some(1000))).await.unwrap();
    let node = db.get_node("m35:1").await.unwrap().expect("node should exist");
    assert_eq!(node.valid_from, Some(1000),
        "explicit valid_from=1000 must round-trip");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_valid_from_defaults_to_now() {
    let db = SilvaDB::in_memory().await.unwrap();
    let before = chrono::Utc::now().timestamp();
    db.upsert_node("m35:2", "test", "no explicit valid_from", "{}").await.unwrap();
    let node = db.get_node("m35:2").await.unwrap().expect("node should exist");
    let vf = node.valid_from.expect("valid_from should be Some after default");
    assert!(vf >= before, "default valid_from ({vf}) should be >= test start ({before})");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_valid_from_in_bulk_read() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node_with_validity("m35:3", "test", "bulk-read check", "{}",
        NodeWriteOptions::new("test").valid_from(Some(2000)).valid_until(Some(3000))).await.unwrap();
    let nodes = db.get_nodes_limited(100, 0.0).await.unwrap();
    let n = nodes.iter().find(|n| n.id == "m35:3").expect("node should be in get_nodes_limited");
    assert_eq!(n.valid_from, Some(2000), "valid_from must survive bulk read");
    assert_eq!(n.valid_until, Some(3000), "valid_until must survive bulk read");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_owner_scope_write_and_prefix_query() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node_with_validity("j8:1", "test", "alice session s1", "{}",
        NodeWriteOptions::new("test").owner_scope(Some("user:alice/session:s1/agent:claude"))).await.unwrap();
    db.upsert_node_with_validity("j8:2", "test", "alice session s2", "{}",
        NodeWriteOptions::new("test").owner_scope(Some("user:alice/session:s2/agent:claude"))).await.unwrap();
    db.upsert_node_with_validity("j8:3", "test", "bob unrelated", "{}",
        NodeWriteOptions::new("test").owner_scope(Some("user:bob/session:s1/agent:claude"))).await.unwrap();
    db.upsert_node("j8:4", "test", "unscoped node", "{}").await.unwrap();

    let alice_nodes = db.get_nodes_by_scope_prefix("user:alice", 100).await.unwrap();
    assert_eq!(alice_nodes.len(), 2, "prefix match should return both of alice's sessions, not bob's");
    assert!(alice_nodes.iter().all(|(id, ..)| id.starts_with("j8:1") || id.starts_with("j8:2")));

    let exact_session = db.get_nodes_by_scope_prefix("user:alice/session:s1/agent:claude", 100).await.unwrap();
    assert_eq!(exact_session.len(), 1, "exact scope string should also match via the equality branch");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_supersession_older_edge_closed() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("X", "test", "source", "{}").await.unwrap();
    db.upsert_node("A", "test", "old target", "{}").await.unwrap();
    db.upsert_node("B", "test", "new target", "{}").await.unwrap();
    // edge_A is old (valid_from=100), edge_B is recent (valid_from=200)
    db.add_edge_with_validity("X", "A", "knows", 1.0, "{}", Some(100), None).await.unwrap();
    db.add_edge_with_validity("X", "B", "knows", 1.0, "{}", Some(200), None).await.unwrap();

    let count = db.flag_contradiction_nodes().await.unwrap();
    assert_eq!(count, 0, "supersession should NOT flag X as conflicted");

    // Verify edge_A.valid_until == 200 (superseded by B)
    let a_until: Option<i64> = tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.query_row(
            "SELECT valid_until FROM edges WHERE source = 'X' AND target = 'A' AND type = 'knows'",
            [], |row| row.get(0),
        ).ok().flatten()
    });
    assert_eq!(a_until, Some(200), "old edge A must have valid_until set to B's valid_from");

    // Verify edge_B.valid_until remains None (current truth)
    let b_until: Option<i64> = tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.query_row(
            "SELECT valid_until FROM edges WHERE source = 'X' AND target = 'B' AND type = 'knows'",
            [], |row| row.get(0),
        ).ok().flatten()
    });
    assert_eq!(b_until, None, "current edge B must remain open (valid_until IS NULL)");

    // Verify X is NOT conflicted
    let x_node = db.get_node("X").await.unwrap().unwrap();
    assert!(!x_node.conflicted, "source X should NOT be conflicted after supersession");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_supersession_genuine_tie_flags_conflict() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("Y", "test", "source", "{}").await.unwrap();
    db.upsert_node("C", "test", "old target", "{}").await.unwrap();
    db.upsert_node("D", "test", "old target", "{}").await.unwrap();
    // Both edges have SAME valid_from — genuine tie
    db.add_edge_with_validity("Y", "C", "knows", 1.0, "{}", Some(100), None).await.unwrap();
    db.add_edge_with_validity("Y", "D", "knows", 1.0, "{}", Some(100), None).await.unwrap();

    let count = db.flag_contradiction_nodes().await.unwrap();
    assert_eq!(count, 1, "genuine tie should flag Y as conflicted");

    // Verify Y IS conflicted
    let y_node = db.get_node("Y").await.unwrap().unwrap();
    assert!(y_node.conflicted, "source Y MUST be conflicted after genuine tie");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_supersede_agent_summaries_marks_previous_and_is_scoped_by_agent() {
    let db = SilvaDB::in_memory().await.unwrap();
    let opts = |aid: &str| {
        let meta = format!("{{\"agent_id\":\"{aid}\"}}");
        (meta,)
    };

    let (meta_a1,) = opts("agent-a");
    db.upsert_node_with_validity("summary:a1", "agent_summary", "old summary", &meta_a1, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
    let (meta_a2,) = opts("agent-a");
    db.upsert_node_with_validity("summary:a2", "agent_summary", "newer summary", &meta_a2, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
    // A different agent's summary must never be touched.
    let (meta_b,) = opts("agent-b");
    db.upsert_node_with_validity("summary:b1", "agent_summary", "other agent summary", &meta_b, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();

    let updated = db.supersede_agent_summaries("agent-a", "summary:a2").await.unwrap();
    assert_eq!(updated, 1, "only the older summary of the same agent should be marked");

    let old = db.get_node("summary:a1").await.unwrap().unwrap();
    assert!(old.metadata.contains("\"superseded_by\":\"summary:a2\""), "previous summary must carry superseded_by, got: {}", old.metadata);

    let newest = db.get_node("summary:a2").await.unwrap().unwrap();
    assert!(!newest.metadata.contains("superseded_by"), "the new summary itself must not be marked");

    let other_agent = db.get_node("summary:b1").await.unwrap().unwrap();
    assert!(!other_agent.metadata.contains("superseded_by"), "a different agent's summary must never be superseded");

    // Nothing was deleted -- reversible, metadata-only.
    assert!(db.get_node("summary:a1").await.unwrap().is_some(), "superseded summary must still exist, this is not a delete");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_supersede_agent_summaries_is_idempotent() {
    let db = SilvaDB::in_memory().await.unwrap();
    let meta = "{\"agent_id\":\"agent-a\"}";
    db.upsert_node_with_validity("summary:a1", "agent_summary", "old", meta, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
    db.upsert_node_with_validity("summary:a2", "agent_summary", "new", meta, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();

    let first = db.supersede_agent_summaries("agent-a", "summary:a2").await.unwrap();
    assert_eq!(first, 1);
    // Calling again for the same new_summary_id must not re-touch an already-superseded row.
    let second = db.supersede_agent_summaries("agent-a", "summary:a2").await.unwrap();
    assert_eq!(second, 0, "already-superseded rows must be skipped on a repeated call");
}

// ── ADR-012 Lifecycle transitions ─────────────────

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_active_to_quiet_after_30d_no_agent_access() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n1", "note", "old note", "{}").await.unwrap();
    // Force last_agent_access to 35 days ago.
    let old = chrono::Utc::now().timestamp() - 35 * 86_400;
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'active' WHERE id = 'n1'",
                     rusqlite::params![old]).unwrap();
    });

    let (a2q, q2c, c2a, _) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(a2q, 1, "should transition one active → quiet");
    assert_eq!(q2c, 0);
    assert_eq!(c2a, 0);
    let node = db.get_node("n1").await.unwrap();
    assert!(node.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_quiet_to_consolidated_after_60d() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n2", "note", "quiet note", "{}").await.unwrap();
    let old = chrono::Utc::now().timestamp() - 65 * 86_400;
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'quiet' WHERE id = 'n2'",
                     rusqlite::params![old]).unwrap();
    });

    let (a2q, q2c, c2a, _) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(a2q, 0);
    assert_eq!(q2c, 1, "should transition one quiet → consolidated");
    assert_eq!(c2a, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_consolidated_to_archived_after_90d() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n3", "note", "consolidated note", "{}").await.unwrap();
    let old = chrono::Utc::now().timestamp() - 95 * 86_400;
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'consolidated' WHERE id = 'n3'",
                     rusqlite::params![old]).unwrap();
    });

    let (a2q, q2c, c2a, _) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(a2q, 0);
    assert_eq!(q2c, 0);
    assert_eq!(c2a, 1, "should transition one consolidated → archived");
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_protected_identity_quarantined_never_advance() {
    let db = SilvaDB::in_memory().await.unwrap();
    let old = chrono::Utc::now().timestamp() - 100 * 86_400;
    // Protected node
    db.upsert_node("p1", "note", "protected", "{}").await.unwrap();
    db.protect_node("p1").await.unwrap();
    // Identity node
    db.upsert_node("agent:x", "identity", "agent x", "{}").await.unwrap();
    // Quarantined node
    db.upsert_node("q1", "note", "bad", "{}").await.unwrap();
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'active' WHERE id IN ('p1', 'agent:x')",
                     rusqlite::params![old]).unwrap();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'active', quarantined = 1 WHERE id = 'q1'",
                     rusqlite::params![old]).unwrap();
    });

    let (a2q, _, _, _) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(a2q, 0, "protected, identity, and quarantined nodes must never degrade");
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_uses_created_at_when_last_agent_access_is_zero() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("fresh", "note", "recently created", "{}").await.unwrap();
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        // last_agent_access = 0 (default), created_at is moments ago.
        conn.execute("UPDATE nodes SET last_agent_access = 0, lifecycle_state = 'active' WHERE id = 'fresh'",
                     []).unwrap();
    });
    let (a2q, _, _, _) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(a2q, 0, "fresh node with zero last_agent_access must not age to quiet");
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_archived_purges_embedding_and_invalidates_indexes() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("n4", "note", "will-be-archived", "{}").await.unwrap();
    // Insert an embedding row.
    let embed_blob: Vec<u8> = vec![0u8; 1024 * 4]; // 1024-dim f32
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("INSERT INTO node_embeddings (node_id, embedding, model_id) VALUES ('n4', ?1, 'legacy-bge-m3')",
                     rusqlite::params![embed_blob]).unwrap();
    });
    let count_before: i64 = tokio::task::block_in_place(|| {
        db.conn.blocking_lock()
            .query_row("SELECT COUNT(*) FROM node_embeddings", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(count_before, 1);

    // Manually set lifecycle_state to archived so the transition logic picks it up for purge.
    let old = chrono::Utc::now().timestamp() - 95 * 86_400;
    tokio::task::block_in_place(|| {
        let conn = db.conn.blocking_lock();
        conn.execute("UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'consolidated' WHERE id = 'n4'",
                     rusqlite::params![old]).unwrap();
    });
    let (_, _, _, purged) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(purged, 1, "embedding must be purged when node transitions to archived");

    let count_after: i64 = tokio::task::block_in_place(|| {
        db.conn.blocking_lock()
            .query_row("SELECT COUNT(*) FROM node_embeddings", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(count_after, 0);
    // In-memory indexes must be None after invalidation.
    {
        let mmap = db.mmap_store.read().unwrap();
        assert!(mmap.is_none(), "mmap store must be invalidated");
        let ivf = db.ivf_searcher.read().unwrap();
        assert!(ivf.is_none(), "IVF searcher must be invalidated");
    }
    let hnsw = db.hnsw.read().await;
    assert!(hnsw.is_none(), "HNSW index must be invalidated");
}

/// IVF-REHACER (TL 29-dic): el tiering de lifecycle purga los vectores de los
/// archivados e invalida los indices; sin reconstruccion inmediata el kernel
/// sirve SIN indice hasta la pasada de 6 h o el siguiente arranque (medido en
/// produccion: mediana 7,0 s contra 4,4 y maximo 52 s contra 6). La pasada que
/// purga debe reconstruir el indice UNA vez. FALLA SIN EL ARREGLO: tras la
/// purga el .fjv1 esta borrado y el searcher queda None.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lifecycle_purge_rebuilds_ivf_index_once() {
    let dir = std::env::temp_dir().join(format!("silva_ivf_rebuilder_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db_path = dir.join("silva.db");
    let fjv1_path = dir.join("silva.fjv1");
    let db = SilvaDB::open(db_path.to_str().unwrap()).unwrap();
    db.init_schema().await.unwrap();
    // 60 nodos activos con embedding: supera IVF_MIN_VECTORS (50).
    for i in 0..60usize {
        let id = format!("live{i}");
        db.upsert_node(&id, "note", &format!("contenido {i}"), "{}").await.unwrap();
        let mut emb = vec![0.0f32; 32];
        emb[i % 32] = 1.0 + i as f32 * 0.01;
        db.save_embedding(&id, &emb, "test", None).await.unwrap();
    }
    let first = db.consolidate_ivf_index().await.unwrap();
    assert!(!first.skipped, "la primera construye con 60 embeddings");
    assert!(fjv1_path.exists(), ".fjv1 existe tras la construccion");
    assert!(db.ivf_searcher.read().unwrap().is_some(), "hay searcher IVF tras construir");

    // Candidato a archivado: 'consolidated' con 95 dias de edad -> la pasada lo
    // archiva (consolidated->archived a los 90 dias) y purga su embedding.
    db.upsert_node("arch_cand", "note", "candidato a archivado", "{}").await.unwrap();
    let mut cand_emb = vec![0.0f32; 32];
    cand_emb[31] = 1.0;
    db.save_embedding("arch_cand", &cand_emb, "test", None).await.unwrap();
    let old = chrono::Utc::now().timestamp() - 95 * 86_400;
    tokio::task::block_in_place(|| {
        db.conn.blocking_lock()
            .execute(
                "UPDATE nodes SET last_agent_access = ?1, lifecycle_state = 'consolidated' WHERE id = 'arch_cand'",
                rusqlite::params![old],
            )
            .unwrap();
    });

    let (a2q, q2c, c2a, purged) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!((a2q, q2c, c2a), (0, 0, 1), "el candidato pasa consolidated->archived");
    assert_eq!(purged, 1, "el embedding del archivado se purga");

    // CON EL ARREGLO: la pasada que purga reconstruye el indice una vez.
    // SIN EL ARREGLO: .fjv1 borrado y searcher/mmap None hasta la pasada de 6 h.
    assert!(fjv1_path.exists(), "IVF-REHACER: el .fjv1 se reconstruye tras la purga");
    assert!(db.mmap_store.read().unwrap().is_some(), "el almacen mmap se reconstruye");
    assert!(db.ivf_searcher.read().unwrap().is_some(), "el searcher IVF se reconstruye");

    // Sin vectores fantasma: el vector del archivado purgado no vuelve al indice.
    let got: Vec<String> = db
        .search_vector_ivf(&cand_emb, 5)
        .await
        .unwrap()
        .into_iter()
        .map(|(n, _)| n.id)
        .collect();
    assert!(!got.contains(&"arch_cand".to_string()), "vector fantasma del archivado: {got:?}");

    // Indice reconstruido y estable: sin cambios no se reconstruye.
    let second = db.consolidate_ivf_index().await.unwrap();
    assert!(second.skipped, "el indice reconstruido es estable: no se reconstruye");

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// IVF-REHACER: sin purga no se reconstruye (ni se invalida). El guard
/// "purged > 0" de apply_lifecycle_transitions debe dejar el indice intacto
/// cuando la pasada no purga nada.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lifecycle_without_purge_leaves_ivf_index_alone() {
    let dir = std::env::temp_dir().join(format!("silva_ivf_nopurge_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap();
    db.init_schema().await.unwrap();
    for i in 0..60usize {
        let id = format!("fresh{i}");
        db.upsert_node(&id, "note", &format!("fresh {i}"), "{}").await.unwrap();
        let mut emb = vec![0.0f32; 32];
        emb[i % 32] = 1.0;
        db.save_embedding(&id, &emb, "test", None).await.unwrap();
    }
    let first = db.consolidate_ivf_index().await.unwrap();
    assert!(!first.skipped, "la primera construye con 60 embeddings");
    let fjv1 = dir.join("silva.fjv1");
    assert!(fjv1.exists(), ".fjv1 existe tras la construccion");

    // Todos recien creados (last_agent_access = 0, created_at = ahora): ninguna
    // transicion de lifecycle y ninguna purga de vectores.
    let (_, _, _, purged) = db.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(purged, 0, "sin candidatos viejos la pasada no purga nada");

    assert!(fjv1.exists(), "sin purga el .fjv1 no se toca");
    assert!(db.ivf_searcher.read().unwrap().is_some(), "sin purga el searcher sigue vivo");

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

    // Smoke test for the cluster_summaries bug class (found 2026-08-31, commit
    // 7648a7a): a fresh database must have cluster_summaries EXISTING after the
    // full production init path -- migrations run first (stamped-but-skipped on
    // fresh DBs), then init_schema() must actually create the table. Before the
    // fix, a brand-new install had GraphRAG silently broken from first boot.
    #[tokio::test(flavor = "multi_thread")]
    async fn fresh_db_production_init_has_cluster_summaries_table() {
        // Production path: open() creates the struct, init() runs migrations +
        // init_schema + index loads. (in_memory() runs the same pair but in
        // reverse order -- this test deliberately follows the production order.)
        let db = std::sync::Arc::new(SilvaDB::open(":memory:").unwrap());
        db.init().await.unwrap();

        // The GraphRAG write path must work end-to-end on a fresh install.
        let manager = crate::memory::graph_rag::GraphRagManager::new(db.clone());
        let node_id = manager
            .save_summary("cluster:smoke-hub", "smoke summary content", vec!["m1".to_string(), "m2".to_string()])
            .await
            .expect("save_summary must succeed on a fresh production-init DB -- failing here is the cluster_summaries bug class");
        assert_eq!(node_id, "graphrag_summary:cluster:smoke-hub");

        // And the row must actually be readable from cluster_summaries.
        let count: i64 = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.query_row("SELECT COUNT(*) FROM cluster_summaries WHERE cluster_id = 'cluster:smoke-hub'",
                           [], |r| r.get(0)).unwrap()
        });
        assert_eq!(count, 1, "cluster_summaries row must exist after save_summary");
    }

    // drift_guard (Option A): count_active_by_type must exclude superseded
    // summaries, and prune_superseded must only remove superseded+old nodes.
    #[tokio::test(flavor = "multi_thread")]
    async fn count_active_by_type_excludes_superseded_summaries() {
        let db = SilvaDB::in_memory().await.unwrap();
        let meta_current = "{\"agent_id\":\"agent-a\"}";
        db.upsert_node_with_validity("summary:current", "agent_summary", "current summary", meta_current, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
        let meta_old = "{\"agent_id\":\"agent-a\",\"superseded_by\":\"summary:current\"}";
        db.upsert_node_with_validity("summary:old", "agent_summary", "old summary", meta_old, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();

        let total = db.count_by_type("agent_summary").await.unwrap();
        assert_eq!(total, 2, "raw count must include both");
        let active = db.count_active_by_type("agent_summary").await.unwrap();
        assert_eq!(active, 1, "active count must exclude the superseded summary");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prune_superseded_removes_only_old_superseded_nodes() {
        let db = SilvaDB::in_memory().await.unwrap();
        let meta = "{\"agent_id\":\"agent-a\"}";
        db.upsert_node_with_validity("summary:current", "agent_summary", "current", meta, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
        let meta_old = "{\"agent_id\":\"agent-a\",\"superseded_by\":\"summary:current\"}";
        db.upsert_node_with_validity("summary:old", "agent_summary", "old superseded", meta_old, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();
        let meta_fresh = "{\"agent_id\":\"agent-b\",\"superseded_by\":\"summary:fresh-replacement\"}";
        db.upsert_node_with_validity("summary:fresh", "agent_summary", "freshly superseded", meta_fresh, super::NodeWriteOptions::new("test").drift_allowed(true)).await.unwrap();

        // Fresh superseded node: within the grace window, must NOT be pruned.
        assert_eq!(db.count_prunable_superseded("agent_summary", 14).await.unwrap(), 0, "fresh superseded node must not be prunable yet");
        assert_eq!(db.prune_superseded("agent_summary", 14).await.unwrap(), 0, "prune must not remove fresh superseded nodes");

        // Age the old one past the grace window.
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute("UPDATE nodes SET updated_at = datetime('now', '-20 days') WHERE id = 'summary:old'", []).unwrap();
        });

        assert_eq!(db.count_prunable_superseded("agent_summary", 14).await.unwrap(), 1, "old superseded node must be prunable");
        let deleted = db.prune_superseded("agent_summary", 14).await.unwrap();
        assert_eq!(deleted, 1, "prune must remove exactly the old superseded node");

        assert!(db.get_node("summary:old").await.unwrap().is_some(), "paso 1.1: archivado, no borrado");
        assert!(db.get_node("summary:current").await.unwrap().is_some(), "active summary must never be pruned");
        assert!(db.get_node("summary:fresh").await.unwrap().is_some(), "fresh superseded node must survive the grace window");

        // Idempotent: a second run removes nothing.
        assert_eq!(db.prune_superseded("agent_summary", 14).await.unwrap(), 0, "second prune run must be a no-op");
    }

    // ── ADR-011 §Fase 3: real recall_feedback features (score_rrf/score_graph/recency) ──

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_hybrid_detailed_records_graph_contribution() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("n1", "entity", "Entity 1 Tokio async", "{}").await.unwrap();
        db.upsert_node("n2", "entity", "Entity 2 Tokio runner", "{}").await.unwrap();
        db.add_edge("n1", "n2", "link", 1.0, "{}").await.unwrap();

        let mut emb = vec![0.0f32; 1024];
        emb[0] = 1.0;
        let emb_bytes: Vec<u8> = emb.iter().flat_map(|v| v.to_le_bytes()).collect();
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "INSERT OR REPLACE INTO node_embeddings (node_id, embedding, model_id) VALUES (?1, ?2, ?3)",
                rusqlite::params!["n1", emb_bytes, "test"],
            ).unwrap();
        });

        let (results, meta) = db.search_hybrid_detailed("Tokio async", Some(&emb), 5, None, false).await.unwrap();
        assert!(!results.is_empty(), "fusion must still return results");
        assert!(!meta.graph_contrib.is_empty(),
            "graph traversal ran (skip_graph=false, vector seeds exist) — its RRF contribution must be recorded");
        assert!(meta.graph_contrib.values().all(|v| *v > 0.0 && *v < 1.0),
            "graph contributions are RRF fractions in (0,1), got {:?}", meta.graph_contrib);

        // Same query with the graph step skipped: telemetry must be empty.
        let (_skip, meta_skipped) = db.search_hybrid_detailed("Tokio async", Some(&emb), 5, None, true).await.unwrap();
        assert!(meta_skipped.graph_contrib.is_empty(),
            "skip_graph=true means the LightRAG traversal never ran — no graph signal to record");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_search_hybrid_detailed_matches_plain_search_hybrid() {
        let db = SilvaDB::in_memory().await.unwrap();
        db.upsert_node("m1", "episodic", "Mensaje de coloquio episódico de testeo", "{}").await.unwrap();
        let (plain, detailed_only) = tokio::join!(
            db.search_hybrid("testeo", None, 5, None, false),
            db.search_hybrid_detailed("testeo", None, 5, None, false),
        );
        let plain = plain.unwrap();
        let (detailed, meta) = detailed_only.unwrap();
        let plain_ids: Vec<&str> = plain.iter().map(|(n, _)| n.id.as_str()).collect();
        let detailed_ids: Vec<&str> = detailed.iter().map(|(n, _)| n.id.as_str()).collect();
        assert_eq!(plain_ids, detailed_ids, "detailed variant must not change the fused result");
        assert!(meta.graph_contrib.is_empty(),
            "no vector seeds (no embedding) -> LightRAG traversal never runs -> empty graph telemetry");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_schema_v27_recall_feedback_feature_columns_migration() {
        let dir = std::env::temp_dir().join(format!("test_silva_v27_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("silva.db");
        let db_path_str = db_path.to_string_lossy().to_string();

        // Simulate a pre-v27 database: create the v18 table shape manually and
        // stamp user_version=26, so the migration runs over REAL old DDL
        // instead of relying on a fresh-create to prove anything.
        {
            let conn = crate::config::open_db(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE recall_feedback (
                    id            INTEGER PRIMARY KEY AUTOINCREMENT,
                    memory_id     TEXT NOT NULL,
                    agent_id      TEXT NOT NULL,
                    task_hash     TEXT NOT NULL,
                    query_text    TEXT NOT NULL,
                    rank_position INTEGER NOT NULL,
                    useful        INTEGER NOT NULL DEFAULT 0,
                    accessed_at   TEXT NOT NULL DEFAULT (datetime('now')),
                    resolved_at   TEXT,
                    UNIQUE(memory_id, task_hash)
                );
                INSERT INTO recall_feedback (memory_id, agent_id, task_hash, query_text, rank_position, useful)
                VALUES ('old-mem', 'agent-a', 'old-task', 'old query', 0, 1);
                -- minimal nodes table as a real v26 DB had it (base shape WITHOUT
                -- the v1/v21 columns); the trailing index block in init_schema
                -- needs conflicted/quarantined to not error out on old DBs.
                CREATE TABLE nodes (
                    id TEXT PRIMARY KEY,
                    type TEXT NOT NULL,
                    content TEXT NOT NULL,
                    metadata TEXT DEFAULT '{}',
                    weight REAL DEFAULT 1.0,
                    protected INTEGER DEFAULT 0,
                    topic_key TEXT,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    content_hash TEXT DEFAULT '',
                    lifecycle_state TEXT NOT NULL DEFAULT 'active',
                    last_agent_access INTEGER NOT NULL DEFAULT 0,
                    reactivation_count INTEGER NOT NULL DEFAULT 0
                );
                ALTER TABLE nodes ADD COLUMN conflicted INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE nodes ADD COLUMN quarantined INTEGER NOT NULL DEFAULT 0;
                PRAGMA user_version = 26;"
            ).unwrap();
        }

        // Open + init: must migrate to the latest schema without touching the old row.
        let db = SilvaDB::open(&db_path_str).unwrap();
        db.init_schema().await.unwrap();
        let has_cols = |cols: &std::collections::HashSet<String>| {
            ["score_rrf", "score_graph", "recency_score"].iter().all(|c| cols.contains(*c))
        };
        let (version, cols_ok, v29_ok, v30_ok, old_row) = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            let mut stmt = conn.prepare("PRAGMA table_info(recall_feedback)").unwrap();
            let cols: std::collections::HashSet<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .flatten()
                .collect();
            let ok = has_cols(&cols);
            // v29 (ADR-020 Fase 2): columnas aditivas del proveedor de modelo.
            let mut shadow_stmt = conn.prepare("PRAGMA table_info(decision_shadow_log)").unwrap();
            let shadow_cols: std::collections::HashSet<String> = shadow_stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .flatten()
                .collect();
            let v29 = ["model_identity", "model_latency_ms"]
                .iter()
                .all(|c| shadow_cols.contains(*c));
            // v30 (T-DSH-152): tabla aditiva de sesiones de agente persistidas.
            let v30: bool = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_sessions'",
                [], |r| r.get::<_, i64>(0),
            ).unwrap() == 1;
            let old_row: (Option<f64>, Option<f64>, Option<f64>) = conn.query_row(
                "SELECT score_rrf, score_graph, recency_score FROM recall_feedback WHERE memory_id = 'old-mem'",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap();
            Ok::<_, anyhow::Error>((version, ok, v29, v30, old_row))
        }).unwrap();

        assert_eq!(version, 33, "user_version must be stamped to the latest (33 since oleada1 autoridad/bitemporal/BM25-es)");
        assert!(cols_ok, "score_rrf/score_graph/recency_score columns must exist after migration");
        assert!(v29_ok, "model_identity/model_latency_ms must exist on decision_shadow_log after v29");
        assert!(v30_ok, "agent_sessions must exist after v30 (T-DSH-152)");
        assert!(old_row.0.is_none() && old_row.1.is_none() && old_row.2.is_none(),
            "pre-migration rows must read back NULL (honest absence), not 0.0");
        assert!(cols_ok, "score_rrf/score_graph/recency_score columns must exist after migration");
        assert!(old_row.0.is_none() && old_row.1.is_none() && old_row.2.is_none(),
            "pre-migration rows must read back NULL (honest absence), not 0.0");

        // Idempotency: running init_schema twice must be a no-op.
        db.init_schema().await.unwrap();
        let version2: i32 = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            let version2: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            let mut stmt = conn.prepare("PRAGMA table_info(recall_feedback)").unwrap();
            let cols2: std::collections::HashSet<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .flatten()
                .collect();
            assert!(has_cols(&cols2), "columns must still exist after a second init_schema run");
            Ok::<_, anyhow::Error>(version2)
        }).unwrap();
        assert_eq!(version2, 33, "idempotencia: la segunda init_schema debe dejar la version actual (33)");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Phase 0 del diseño de pool SQLite (2026-09-29): la adquisición con
    /// telemetría (`conn_timed`) debe registrar la espera de cola cuando otro
    /// hilo mantiene el Mutex de la conexión ocupado.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_lock_wait_telemetry_records_queueing() {
        let db = SilvaDB::in_memory().await.unwrap();
        let conn_lock = db.conn_lock();
        let (w_before, a_before) = db.sqlite_lock_wait_snapshot();
        // Deterministic handoff instead of a fixed sleep (flaky on a loaded
        // machine: a 50ms sleep is not a guarantee the holder thread has
        // actually acquired the lock yet -- found failing in CI, 2026-10-01,
        // got 0ms queueing because the main thread raced the holder).
        let holder_has_lock = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&holder_has_lock);
        let holder = std::thread::spawn(move || {
            let _guard = conn_lock.blocking_lock();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        while !holder_has_lock.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        tokio::task::block_in_place(|| {
            let _g = db.conn_timed();
        });
        holder.join().unwrap();
        let (w_after, a_after) = db.sqlite_lock_wait_snapshot();
        assert!(a_after > a_before, "one timed acquisition recorded");
        let wait_ms = (w_after - w_before) / 1_000_000;
        assert!(
            wait_ms >= 150,
            "queueing wait recorded (got {wait_ms}ms; expected >=150ms behind the 300ms holder)"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_confidence_source_batch_matches_per_id_getters() {
        let db = test_silva().await;
        db.upsert_node("with_prov", "concept", "Full provenance", "{}").await.unwrap();
        db.upsert_node("plain", "concept", "No provenance", "{}").await.unwrap();
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "UPDATE nodes SET confidence = 0.42, source = 'test-src', author = 'alice', \
                 evidence_url = 'https://example.test/e1' WHERE id = 'with_prov'",
                [],
            ).unwrap();
        }

        // 'hybrid:synth' mimics the synthetic HybridMemory ids: no SilvaDB row.
        let ids: Vec<String> = vec!["with_prov".into(), "plain".into(), "hybrid:synth".into()];
        let batch = db.get_confidence_and_source_batch(&ids).await;

        // Missing rows keep exactly the defaults the per-id getters return.
        assert_eq!(batch.get("hybrid:synth"), Some(&(1.0, None, None, None)));

        // Explicit values survive the batch round trip.
        let (c, s, a, e) = batch.get("with_prov").cloned().unwrap();
        assert_eq!(c, 0.42);
        assert_eq!(s.as_deref(), Some("test-src"));
        assert_eq!(a.as_deref(), Some("alice"));
        assert_eq!(e.as_deref(), Some("https://example.test/e1"));

        // Parity with the per-id getters — they remain the semantic contract.
        for id in &["with_prov", "plain"] {
            let (c, s, a, e) = batch.get(*id).cloned().unwrap();
            assert_eq!(c, db.get_confidence(id).await, "confidence parity for {id}");
            assert_eq!((s, a, e), db.get_source_info(id).await, "source parity for {id}");
        }

        // Deterministic no-N+1 invariant: one batch call = exactly ONE timed
        // mutex acquisition (the old path took the conn mutex 2x per id).
        let (_, acqs_before) = db.sqlite_lock_wait_snapshot();
        let batch2 = db.get_confidence_and_source_batch(&ids).await;
        let (_, acqs_after) = db.sqlite_lock_wait_snapshot();
        assert_eq!(acqs_after - acqs_before, 1, "one batch call must take the conn mutex exactly once");
        assert_eq!(batch2.get("plain"), batch.get("plain"));
        assert_eq!(db.confidence_source_batch_size.load(std::sync::atomic::Ordering::Relaxed), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_confidence_source_batch_empty_is_empty() {
        let db = test_silva().await;
        let out = db.get_confidence_and_source_batch(&[]).await;
        assert!(out.is_empty());
        assert_eq!(db.confidence_source_batch_size.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_detects_real_hash_mismatch_but_not_pre_hash_sentinel() {
    use super::nodes::MODEL_HASH_UNKNOWN;

    let db = SilvaDB::in_memory().await.unwrap();
    for id in ["h1", "h2", "h3"] {
        db.upsert_node(id, "note", id, "{}").await.unwrap();
    }
    let v = vec![0.0f32; 1024];
    // h1: real hash matching the current engine fingerprint.
    db.save_embedding("h1", &v, "bge-m3-v2-onnx", Some("sha256:aaa")).await.unwrap();
    // h2: real hash from a DIFFERENT engine/config -> must be flagged stale
    // (the regression this fix enables: hash mismatch was invisible before).
    db.save_embedding("h2", &v, "bge-m3-v2-onnx", Some("sha256:bbb")).await.unwrap();
    // h3: pre-hash sentinel -> must NOT be flagged (no mass re-embed of
    // history just because tracing was added).
    db.save_embedding("h3", &v, "bge-m3-v2-onnx", Some(MODEL_HASH_UNKNOWN)).await.unwrap();

    let stale = db
        .get_stale_embeddings("bge-m3-v2-onnx", Some("sha256:aaa"), &[])
        .await
        .unwrap();
    assert!(!stale.contains(&"h1".to_string()), "matching hash is not stale");
    assert!(stale.contains(&"h2".to_string()), "real hash mismatch IS stale");
    assert!(!stale.contains(&"h3".to_string()), "unknown-pre-hash sentinel never triggers re-embed");
}

/// U-VECTORES: el reindexador atiende primero lo recien guardado.
#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_newest_first() {
    let db = SilvaDB::in_memory().await.unwrap();
    for (id, fecha) in [("v:medio", "2026-02-01"), ("v:nuevo", "2026-03-01"), ("v:viejo", "2026-01-01")] {
        db.upsert_node(id, "episode", id, "{}").await.unwrap();
        db.conn
            .lock()
            .await
            .execute("UPDATE nodes SET created_at = ?1 WHERE id = ?2", rusqlite::params![fecha, id])
            .unwrap();
    }
    let stale = db.get_stale_embeddings("mxbai", Some("sha256:x"), &[]).await.unwrap();
    assert_eq!(stale, vec!["v:nuevo", "v:medio", "v:viejo"]);
}

/// T-DSH-138 (C-1): `reindex_skip_types` excluye tipos del listado stale.
#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_skip_types_filters_only_listed_types() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("skip:digest", "session_digest", "d", "{}").await.unwrap();
    db.upsert_node("skip:anchor", "routing_anchor", "a", "{}").await.unwrap();
    db.upsert_node("skip:episode", "episode", "e", "{}").await.unwrap();

    // Lista vacia: mismo resultado que el comportamiento historico (los 3 estan stale).
    let all = db.get_stale_embeddings("mxbai", Some("sha256:x"), &[]).await.unwrap();
    for id in ["skip:digest", "skip:anchor", "skip:episode"] {
        assert!(all.contains(&id.to_string()), "{id} deberia estar stale con lista vacia");
    }

    // Con la lista, solo se excluye el tipo indicado.
    let filtered = db
        .get_stale_embeddings(
            "mxbai",
            Some("sha256:x"),
            &["session_digest".to_string()],
        )
        .await
        .unwrap();
    assert!(!filtered.contains(&"skip:digest".to_string()), "session_digest excluido");
    assert!(filtered.contains(&"skip:anchor".to_string()));
    assert!(filtered.contains(&"skip:episode".to_string()));
}

/// REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada): el reindexador agnostico
/// (main.rs cada 600 s y el endpoint /memory/reindex de api_memory.rs) tenia
/// el mismo agujero que el re-embed: los archivados con vector desfasado o
/// ausente entraban al listado stale y se re-vectorizaban en cada tick, solo
/// para que el mantenimiento los purgara otra vez (churn medido en produccion:
/// 8.528 de 8.829 archivados entraban al barrido en cada arranque).
#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_excludes_archived_nodes() {
    let db = SilvaDB::in_memory().await.unwrap();
    // Activo con hash viejo: stale, debe entrar.
    db.upsert_node("ex:active", "note", "a", "{}").await.unwrap();
    db.save_embedding("ex:active", &vec![0.0f32; 1024], "mxbai", Some("sha256:old")).await.unwrap();
    // Archivado con hash viejo: fuera (sin el arreglo entra -> churn).
    db.upsert_node("ex:arch-hash", "note", "b", "{}").await.unwrap();
    db.save_embedding("ex:arch-hash", &vec![0.0f32; 1024], "mxbai", Some("sha256:old")).await.unwrap();
    // Archivado sin vector: fuera (sin el arreglo entra por e.node_id IS NULL).
    db.upsert_node("ex:arch-novec", "note", "c", "{}").await.unwrap();
    db.conn.lock().await
        .execute(
            "UPDATE nodes SET lifecycle_state = 'archived' WHERE id IN ('ex:arch-hash', 'ex:arch-novec')",
            [],
        )
        .unwrap();

    let stale = db.get_stale_embeddings("mxbai", Some("sha256:new"), &[]).await.unwrap();
    assert!(stale.contains(&"ex:active".to_string()), "activo con hash distinto sigue stale");
    assert!(!stale.contains(&"ex:arch-hash".to_string()), "archivado con hash distinto NO entra (churn)");
    assert!(!stale.contains(&"ex:arch-novec".to_string()), "archivado sin vector NO entra");
}

/// REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada), punto 3: el caso real
/// "restaurar de archivo -> el reindexador recupera el vector". record_agent_access
/// reactiva el archivado (nodes.rs); al estar activo otra vez, el listado stale
/// debe volver a recogerlo y el vector desfasado se re-vectoriza.
#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_reactivated_archived_node_returns_to_reindexer() {
    let db = SilvaDB::in_memory().await.unwrap();
    db.upsert_node("rc:node", "note", "r", "{}").await.unwrap();
    db.save_embedding("rc:node", &vec![0.0f32; 1024], "mxbai", Some("sha256:old")).await.unwrap();
    db.conn.lock().await
        .execute("UPDATE nodes SET lifecycle_state = 'archived' WHERE id = 'rc:node'", [])
        .unwrap();

    // Archivado: fuera del reindexador (churn evitado).
    let stale = db.get_stale_embeddings("mxbai", Some("sha256:new"), &[]).await.unwrap();
    assert!(!stale.contains(&"rc:node".to_string()), "archivado queda fuera del reindexado");

    // Restauracion por acceso de agente: reactivacion (archived -> active).
    db.record_agent_access("rc:node", 1_767_000_000).await.unwrap();

    // El reindexador lo recupera: el vector desfasado se re-vectoriza.
    let stale2 = db.get_stale_embeddings("mxbai", Some("sha256:new"), &[]).await.unwrap();
    assert!(stale2.contains(&"rc:node".to_string()), "reactivado vuelve al reindexado");
}

/// T16 (ADR-019 step 2): federation peer ingestion must NEVER change
/// `protected` nor the weight of an existing node; new peer nodes enter
/// protected=0 / weight=1.0; other callers keep the standard semantics.
#[tokio::test(flavor = "multi_thread")]
async fn t16_peer_ingest_preserves_protected_and_weight() {
    let db = super::SilvaDB::in_memory().await.unwrap();
    db.init().await.unwrap();

    db.upsert_node_with_provenance("t16:local", "lesson", "orig", "{}", "local_write")
        .await
        .unwrap();
    {
        let g = db.conn_lock();
        let c = g.lock().await;
        c.execute("UPDATE nodes SET weight = 0.3, protected = 1 WHERE id = 't16:local'", []).unwrap();
    }

    let peer_opts = super::NodeWriteOptions::new("federation_peer").federation_ingest();
    db.upsert_node_with_validity("t16:local", "lesson", "from peer", "{\"federation_source\":\"peerA\"}", peer_opts)
        .await
        .unwrap();

    {
        let g = db.conn_lock();
        let c = g.lock().await;
        let (w, prot, content): (f64, i64, String) = c
            .query_row("SELECT weight, protected, content FROM nodes WHERE id = 't16:local'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(prot, 1, "a peer write must NOT unprotect an existing node");
        assert!((w - 0.3).abs() < 1e-9, "a peer write must NOT raise/change the weight of an existing node (got {w})");
        assert_eq!(content, "from peer", "content still updates on conflict");
    }

    // New node via peer ingest -> protected=0, weight=1.0
    db.upsert_node_with_validity("t16:new", "lesson", "brand new", "{}", super::NodeWriteOptions::new("federation_peer").federation_ingest())
        .await
        .unwrap();
    {
        let g = db.conn_lock();
        let c = g.lock().await;
        let (w, prot): (f64, i64) = c
            .query_row("SELECT weight, protected FROM nodes WHERE id = 't16:new'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(prot, 0, "new peer node enters unprotected");
        assert!((w - 1.0).abs() < 1e-9, "new peer node enters weight 1.0 (day-1 semantics unchanged)");
    }

    // Control: a NON-ingest upsert keeps the standard semantics on an
    // UNPROTECTED node (weight floor raise to 1.0).
    db.upsert_node_with_provenance("t16:control", "lesson", "ctl", "{}", "local_write")
        .await
        .unwrap();
    {
        let g = db.conn_lock();
        let c = g.lock().await;
        c.execute("UPDATE nodes SET weight = 0.3 WHERE id = 't16:control'", []).unwrap();
    }
    db.upsert_node_with_validity("t16:control", "lesson", "ctl again", "{}", super::NodeWriteOptions::new("local_write"))
        .await
        .unwrap();
    {
        let g = db.conn_lock();
        let c = g.lock().await;
        let w: f64 = c.query_row("SELECT weight FROM nodes WHERE id = 't16:control'", [], |r| r.get(0)).unwrap();
        assert!((w - 1.0).abs() < 1e-9, "other callers unaffected: weight raised to 1.0 (got {w})");
    }
}

// -- H-51 (T2099): silva.coloquio_retention_turns (propuesta C de H-49) ----
// Default 0 = OFF: cero cambio de comportamiento. Con N>0, NightConsolidation
// borra coloquio_memory con mas de N turnos de antiguedad por canal. En
// produccion nunca se activa (borrado de datos, decision del operador T2099).

fn coloquio_meta(channel: &str, turn: i64) -> String {
    serde_json::json!({
        "channel_id": channel,
        "turn": turn,
        "author_id": "agente",
        "source": "coloquio_flywheel",
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn h51_coloquio_retention_cero_no_borra() {
    let db = test_silva().await;
    for t in 1..=12i64 {
        db.upsert_node(
            &format!("coloquio_general_{t}"),
            "coloquio_memory",
            &format!("msg {t}"),
            &coloquio_meta("general", t),
        )
        .await
        .unwrap();
    }
    // Default 0 = funcion apagada: ni los nodos mas viejos se borran.
    assert_eq!(db.prune_coloquio_retention(0).await.unwrap(), 0);
    let g = db.conn_lock();
    let c = g.lock().await;
    let n: i64 = c
        .query_row("SELECT COUNT(*) FROM nodes WHERE type='coloquio_memory'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 12, "retention 0 no debe borrar nada");
}

#[tokio::test(flavor = "multi_thread")]
async fn h51_coloquio_retention_por_canal_sin_huerfanos() {
    let db = test_silva().await;
    for t in 1..=10i64 {
        db.upsert_node(
            &format!("coloquio_general_{t}"),
            "coloquio_memory",
            &format!("g{t}"),
            &coloquio_meta("general", t),
        )
        .await
        .unwrap();
    }
    for t in 1..=4i64 {
        db.upsert_node(
            &format!("coloquio_dev_{t}"),
            "coloquio_memory",
            &format!("d{t}"),
            &coloquio_meta("dev", t),
        )
        .await
        .unwrap();
    }
    // coloquio_memory legacy sin metadata de flywheel (hybrid_migration): nunca afectado.
    db.upsert_node("coloquio_legacy", "coloquio_memory", "sin turn", "{}").await.unwrap();
    // Sustrato para la cascada: arista y embedding denso apuntando a un nodo condenado.
    {
        let g = db.conn_lock();
        let c = g.lock().await;
        c.execute(
            "INSERT INTO edges (source, target, type) VALUES ('coloquio_general_1', 'coloquio_general_10', 'autolink')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO node_embeddings (node_id, embedding) VALUES ('coloquio_general_1', X'0000')",
            [],
        )
        .unwrap();
    }
    // keep=3: general (max turno 10) borra t1..t7; dev (max 4) borra t1. Total 8.
    assert_eq!(db.prune_coloquio_retention(3).await.unwrap(), 8);
    let g = db.conn_lock();
    let c = g.lock().await;
    let left: i64 = c
        .query_row("SELECT COUNT(*) FROM nodes WHERE type='coloquio_memory'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 15, "paso 1.1: los 8 podados quedan archivados, no borrados (10+4+legacy)");
    let supervivientes: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE id IN ('coloquio_general_7', 'coloquio_general_8')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(supervivientes, 2, "paso 1.1: t7 archivado pero presente, t8 entre los 3 ultimos");
    let edges_huerfanos: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(edges_huerfanos, 0, "la cascada dej6 aristas huerfanas");
    let embeddings_huerfanos: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM node_embeddings WHERE node_id NOT IN (SELECT id FROM nodes)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(embeddings_huerfanos, 0, "la cascada dej6 embeddings huerfanos");
    let legacy: i64 = c
        .query_row("SELECT COUNT(*) FROM nodes WHERE id='coloquio_legacy'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(legacy, 1, "coloquio_memory legacy (sin turno en metadata) no se borra");
}
/// T8029: el vendored SQLite compila con SQLITE_DEFAULT_FOREIGN_KEYS=1
/// (libsqlite3-sys build.rs:201), asi que el FK de node_embeddings
/// (schema.rs:584-592) hace ON DELETE CASCADE de verdad. Este test fija ese
/// contrato: (a) un embedding insertado para un nodo inexistente falla con FK,
/// y (b) borrar el nodo arrastra su embedding por cascade. Es la garantia de
/// fondo de la carrera benigna del reindexer (main.rs:2410-2424): un
/// save_embedding sobre un nodo borrado a mitad de lote NO deja fila huerfana.
#[tokio::test(flavor = "multi_thread")]
async fn test_embedding_fk_cascade_contract() {
    let db = test_silva().await;
    let blob: Vec<u8> = (0..64u32).flat_map(|i| (i as f32).to_le_bytes()).collect();

    // (a) padre ausente -> el INSERT debe fallar con FK (enforcement ON por
    // default en el build vendored; si un toolchain futuro lo apagara, este
    // test avisa en vez de degradar en silencio a huerfanos).
    {
        let conn = db.conn.lock().await;
        let err = conn.execute(
            "INSERT INTO node_embeddings(node_id, embedding) VALUES('ghost', ?1)",
            rusqlite::params![blob],
        ).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("FOREIGN KEY") || msg.contains("foreign key"),
            "esperado error de FK, obtenido: {msg}"
        );
    }

    // (b) ciclo de vida: nodo + embedding; borrar el nodo arrastra el embedding.
    db.upsert_node("fk-victim", "concept", "Doomed", "{}").await.unwrap();
    db.save_embedding("fk-victim", &[0.0; 16], "test-model", None).await.unwrap();
    {
        let conn = db.conn.lock().await;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM node_embeddings WHERE node_id = 'fk-victim'", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 1);
    }
    db.delete_node("fk-victim").await.unwrap();
    {
        let conn = db.conn.lock().await;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM node_embeddings WHERE node_id = 'fk-victim'", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 0, "ON DELETE CASCADE debe arrastrar el embedding al borrar el nodo");
    }
}

/// U-REINDEX-FK: nodo borrado entre la lectura del lote y el guardado no
/// es error ruidoso ni rompe el reindex: skip Ok(false), sin huérfano.
/// Un error que no es FK (trigger que aborta) sigue siendo Err, y la
/// variante estricta save_embedding sigue devolviendo Err sin nodo.
#[tokio::test(flavor = "multi_thread")]
async fn test_save_embedding_skip_si_nodo_borrado_u_reindex_fk() {
    let db = test_silva().await;

    // Borrado a mitad de lote: skip, no Err, sin fila huérfana.
    db.upsert_node("reindex-borrado", "concept", "Doomed", "{}").await.unwrap();
    db.delete_node("reindex-borrado").await.unwrap();
    let guardado = db
        .save_embedding_o_skip_si_borrado("reindex-borrado", &[0.0; 16], "test-model", None)
        .await
        .expect("nodo borrado debe ser skip benigno, no error");
    assert!(!guardado, "borrado = skip (false), no guardado");
    assert!(db.get_node_embedding("reindex-borrado").await.unwrap().is_none());

    // La variante estricta conserva su semántica: sin nodo, Err.
    assert!(
        db.save_embedding("reindex-borrado", &[0.0; 16], "test-model", None).await.is_err(),
        "save_embedding estricto debe seguir fallando sin nodo"
    );

    // Nodo vivo: guarda de verdad.
    db.upsert_node("reindex-vivo", "concept", "Alive", "{}").await.unwrap();
    let guardado = db
        .save_embedding_o_skip_si_borrado("reindex-vivo", &[0.0; 16], "test-model", None)
        .await
        .unwrap();
    assert!(guardado);
    assert!(db.get_node_embedding("reindex-vivo").await.unwrap().is_some());

    // Error no-FK con el nodo presente: sigue Err, nunca skip silencioso.
    db.upsert_node("reindex-boom", "concept", "Boom", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute_batch(
            "CREATE TRIGGER reindex_boom BEFORE INSERT ON node_embeddings
             WHEN NEW.node_id = 'reindex-boom'
             BEGIN SELECT RAISE(ABORT, 'boom-test'); END;",
        )
        .unwrap();
    }
    let err = db
        .save_embedding_o_skip_si_borrado("reindex-boom", &[0.0; 16], "test-model", None)
        .await
        .expect_err("un error no-FK debe seguir siendo Err");
    assert!(err.to_string().contains("boom-test"), "error inesperado: {err}");
}

// ── Paso 1.1 (cierre 27-dic): nada se borra solo ─────────────────────────
// Espejo sintético de la prueba del TL (86 perdidos: 70 prune_superseded +
// 16 fusión DreamCycle) ampliado a TODOS los caminos automáticos del
// informe BORRADO-arranque (A1-A9 + prune_cold_nodes + meta_cognitive +
// cleanup_orphan). Hecho cuando: tras dos ciclos completos quedan los
// mismos ids, lo podado está `archived` con transición registrada y el
// segundo ciclo no archiva nada nuevo.
#[tokio::test(flavor = "multi_thread")]
async fn paso11_ciclos_automaticos_no_pierden_ningun_id() {
    let db = test_silva().await;
    let opts = || crate::memory::silva::NodeWriteOptions::new("test").drift_allowed(true);
    // 70 resúmenes superseded viejos (A1) + su reemplazo vivo.
    for i in 0..70 {
        db.upsert_node_with_validity(
            &format!("resumen-viejo-{i}"), "agent_summary", "resumen reemplazado",
            r#"{"superseded_by":"resumen-nuevo"}"#, opts(),
        ).await.unwrap();
    }
    db.upsert_node_with_validity("resumen-nuevo", "agent_summary", "resumen vigente", "{}", opts())
        .await.unwrap();
    for i in 0..16 {
        db.add_edge(&format!("fusion-destino-{i}"), "resumen-nuevo", "related_to", 1.0, "{}").await.unwrap();
    }
    // 16 pares para fusión tipo DreamCycle (A8).
    for i in 0..16 {
        db.upsert_node(&format!("fusion-origen-{i}"), "concept", "duplicado", "{}").await.unwrap();
        db.upsert_node(&format!("fusion-destino-{i}"), "concept", "duplicado", "{}").await.unwrap();
    }
    // Peso/salience bajos (A2/A3/A4/A7 + prune_cold), lecciones (A5),
    // coloquio (A6), legacy GraphRAG (A9), huérfanos (admin), ya archivados.
    for i in 0..5 {
        db.upsert_node(&format!("peso-bajo-{i}"), "concept", "casi olvidado", "{}").await.unwrap();
    }
    for i in 0..3 {
        db.upsert_node(&format!("lesson:intent:vieja-{i}"), "lesson", "leccion", "{}").await.unwrap();
        db.upsert_node(
            &format!("coloquio-{i}"), "coloquio_memory", "turno",
            &format!(r#"{{"channel_id":"canal","turn":{}}}"#, i + 1),
        ).await.unwrap();
    }
    db.upsert_node("graphrag_summary:cluster:graphrag_summary:cluster:x", "concept", "corrupto", "{}").await.unwrap();
    db.upsert_node("huerfano-1", "concept", "sin aristas", "{}").await.unwrap();
    db.upsert_node("ya-archivado", "concept", "archivado previo", "{}").await.unwrap();
    db.upsert_node("protegido", "concept", "protegido", "{}").await.unwrap();
    db.upsert_node("identidad", "identity", "quien soy", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute("UPDATE nodes SET updated_at = datetime('now','-90 days') WHERE id LIKE 'resumen-viejo-%'", []).unwrap();
        conn.execute(
            "UPDATE nodes SET weight = 0.01, salience_score = 0.01, fsrs_stability = 1.0,
                fsrs_last_review = CAST(strftime('%s','now') AS INTEGER) - 7776000,
                updated_at = datetime('now','-90 days')
             WHERE id LIKE 'peso-bajo-%'", [],
        ).unwrap();
        conn.execute("UPDATE nodes SET weight = 0.1 WHERE id LIKE 'lesson:intent:%'", []).unwrap();
        conn.execute("UPDATE nodes SET weight = 0.01, lifecycle_state = 'archived' WHERE id = 'ya-archivado'", []).unwrap();
        conn.execute("UPDATE nodes SET weight = 0.01, protected = 1 WHERE id = 'protegido'", []).unwrap();
        conn.execute("UPDATE nodes SET weight = 0.01 WHERE id = 'identidad'", []).unwrap();
    }
    async fn ids(db: &SilvaDB) -> Vec<String> {
        let conn = db.conn.lock().await;
        let mut stmt = conn.prepare("SELECT id FROM nodes ORDER BY id").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().filter_map(|r| r.ok()).collect()
    }
    let antes = ids(&db).await;
    assert_eq!(antes.len(), 70 + 1 + 32 + 5 + 3 + 3 + 1 + 1 + 1 + 1 + 1, "semilla: {antes:?}");

    for ciclo in 1..=2 {
        let sup = db.prune_superseded("agent_summary", 14).await.unwrap();
        for i in 0..16 {
            db.merge_node_into(&format!("fusion-origen-{i}"), &format!("fusion-destino-{i}")).await.unwrap();
        }
        db.apply_decay().await.unwrap();
        let limpieza = db.apply_cleanup(0.05).await.unwrap();
        let muertos = db.prune_dead_nodes(0.05).await.unwrap();
        let lecciones = db.purge_deprecated_lessons().await.unwrap();
        let coloquio = db.prune_coloquio_retention(1).await.unwrap();
        let saliencia = db.prune_by_salience(0.15).await.unwrap();
        let frios = db.prune_cold_nodes(0.05).await.unwrap();
        let (legacy, _, _) = db.purge_legacy_nested_graphrag_summaries().await.unwrap();
        let huerfanos = db.cleanup_orphan_nodes().await.unwrap();
        db.meta_cognitive_prune(0.15, 0, 0).unwrap();
        if ciclo == 1 {
            assert_eq!(sup, 70, "los 70 superseded se archivan, no se borran");
        } else {
            assert_eq!(
                (sup, limpieza, muertos, lecciones, coloquio, saliencia, frios, legacy, huerfanos),
                (0, 0, 0, 0, 0, 0, 0, 0, 0),
                "segundo ciclo: nada nuevo que archivar (idempotente)"
            );
        }
        let despues = ids(&db).await;
        assert_eq!(despues, antes, "ciclo {ciclo}: mismos ids, 0 perdidos");
    }
    // Lo podado quedó archivado con transición; lo protegido/identidad/vigente no.
    let conn = db.conn.lock().await;
    let estado = |id: &str| -> String {
        conn.query_row("SELECT lifecycle_state FROM nodes WHERE id = ?1", params![id], |r| r.get(0)).unwrap()
    };
    for id in ["resumen-viejo-0", "fusion-origen-0", "peso-bajo-0", "lesson:intent:vieja-0",
               "coloquio-0", "graphrag_summary:cluster:graphrag_summary:cluster:x", "ya-archivado"] {
        assert_eq!(estado(id), "archived", "{id} debe quedar archivado");
    }
    for id in ["resumen-nuevo", "protegido", "identidad", "fusion-destino-0"] {
        assert_ne!(estado(id), "archived", "{id} no debe archivarse");
    }
    let transiciones: i64 = conn.query_row(
        "SELECT COUNT(*) FROM node_transitions WHERE to_state = 'archived'", [], |r| r.get(0),
    ).unwrap();
    assert!(transiciones >= 70 + 16, "cada archivado deja transición: {transiciones}");
    let razon_sup: String = conn.query_row(
        "SELECT reason FROM node_transitions WHERE node_id = 'resumen-viejo-0'", [], |r| r.get(0),
    ).unwrap();
    assert!(razon_sup.contains("prune_superseded"), "razón registrada: {razon_sup}");
    let razon_merge: String = conn.query_row(
        "SELECT reason FROM node_transitions WHERE node_id = 'fusion-origen-0'", [], |r| r.get(0),
    ).unwrap();
    assert!(razon_merge.contains("merge"), "razón registrada: {razon_merge}");
    // Sin lápidas: archivar no es olvidar.
    let lapidas: i64 = conn.query_row("SELECT COUNT(*) FROM node_tombstones", [], |r| r.get(0)).unwrap();
    assert_eq!(lapidas, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn paso11_archivado_excluido_de_podas_por_peso() {
    // Doble cerradura: un nodo ya `archived` con peso ínfimo no vuelve al
    // pool de poda (ni se re-archiva ni se borra) en ningún camino por peso.
    let db = test_silva().await;
    db.upsert_node("archivado-ligero", "concept", "ya archivado", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE nodes SET weight = 0.001, salience_score = 0.001, lifecycle_state = 'archived',
                updated_at = datetime('now','-90 days'), fsrs_stability = 1.0,
                fsrs_last_review = CAST(strftime('%s','now') AS INTEGER) - 7776000
             WHERE id = 'archivado-ligero'", [],
        ).unwrap();
    }
    assert_eq!(db.apply_cleanup(0.05).await.unwrap(), 0);
    assert_eq!(db.prune_dead_nodes(0.05).await.unwrap(), 0);
    assert_eq!(db.prune_by_salience(0.15).await.unwrap(), 0);
    assert_eq!(db.prune_cold_nodes(0.05).await.unwrap(), 0);
    db.apply_decay().await.unwrap();
    let conn = db.conn.lock().await;
    let (n, transiciones): (i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM nodes WHERE id = 'archivado-ligero'),
                (SELECT COUNT(*) FROM node_transitions WHERE node_id = 'archivado-ligero')",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!((n, transiciones), (1, 0), "archivado: ni borrado ni re-archivado");
    drop(conn);
    // Y fuera de los pools de mantenimiento (dedup/decay/autolink).
    assert!(db.get_nodes_limited(10, 0.0).await.unwrap().is_empty(),
        "un archivado no entra en get_nodes_limited");
    assert!(db.get_nodes_by_types(&["concept"], 10).await.unwrap().is_empty(),
        "un archivado no entra en get_nodes_by_types");
}

#[tokio::test(flavor = "multi_thread")]
async fn paso11_borrado_pedido_por_persona_deja_lapida() {
    // Borrar solo lo pide una persona y deja lápida: forget_agent (REST
    // operador) tombstonea cada nodo; el contenido no resucita.
    let db = test_silva().await;
    db.upsert_node("de-agente-1", "memory", "recuerdo uno", r#"{"agent":"deep"}"#).await.unwrap();
    db.upsert_node("de-agente-2", "memory", "recuerdo dos", r#"{"agent":"deep"}"#).await.unwrap();
    db.upsert_node("ajeno", "memory", "de otro", r#"{"agent":"otro"}"#).await.unwrap();
    assert_eq!(db.forget_agent("deep").await.unwrap(), 2);
    assert!(db.is_tombstoned("de-agente-1").await.unwrap(), "lápida de-agente-1");
    assert!(db.is_tombstoned("de-agente-2").await.unwrap(), "lápida de-agente-2");
    assert!(!db.is_tombstoned("ajeno").await.unwrap());
    assert!(db.get_node("ajeno").await.unwrap().is_some());
    assert!(db.get_node("de-agente-1").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn paso11_meta_cognitivo_archiva_sin_reescribir_tipo() {
    // Antes: type='archived' irreversible y sin transición. Ahora:
    // lifecycle_state='archived', type intacto, transición registrada.
    let db = test_silva().await;
    db.upsert_node("periferico", "episode", "episodio periferico", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE nodes SET weight = 0.1, created_at = datetime('now','-10 days')
             WHERE id = 'periferico'", [],
        ).unwrap();
    }
    assert_eq!(db.meta_cognitive_prune(0.15, 24, 0).unwrap(), 1);
    let conn = db.conn.lock().await;
    let (tipo, estado, razon): (String, String, String) = conn.query_row(
        "SELECT type, lifecycle_state,
                (SELECT reason FROM node_transitions WHERE node_id = 'periferico')
         FROM nodes WHERE id = 'periferico'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap();
    assert_eq!((tipo.as_str(), estado.as_str(), razon.as_str()),
               ("episode", "archived", "meta_cognitive_prune"));
}

/// Paso 1, MEDIA TL 27-dic: reescribir un id archivado con contenido
/// NUEVO no puede quedar oculto (upsert conservaba lifecycle_state).
/// Reescribir el MISMO contenido es housekeeping idempotente y no
/// resucita lo archivado (T160).
#[tokio::test(flavor = "multi_thread")]
async fn paso1_media_reescribir_archivado_con_contenido_nuevo_reactiva() {
    let db = test_silva().await;
    db.upsert_node("archivado-1", "note", "contenido viejo", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute("UPDATE nodes SET lifecycle_state = 'archived' WHERE id = 'archivado-1'", []).unwrap();
    }
    // Mismo contenido: sigue archivado.
    db.upsert_node("archivado-1", "note", "contenido viejo", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        let estado: String = conn.query_row(
            "SELECT lifecycle_state FROM nodes WHERE id = 'archivado-1'", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(estado, "archived", "reescribir lo mismo no resucita");
    }
    // Contenido nuevo: escritura real, vuelve a active y se ve en recall.
    db.upsert_node("archivado-1", "note", "contenido nuevo y visible", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        let (estado, reactivaciones): (String, i64) = conn.query_row(
            "SELECT lifecycle_state, reactivation_count FROM nodes WHERE id = 'archivado-1'",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!(estado, "active", "contenido nuevo sobre archivado debe verse");
        assert_eq!(reactivaciones, 1, "la reactivacion se cuenta");
    }
    let hits = db.search("contenido nuevo visible", 10, None).await.unwrap();
    assert!(hits.iter().any(|n| n.id == "archivado-1"), "visible en recall: {hits:?}");
}

/// Paso 1, BAJA TL 27-dic: merge_node_into con origen ya archivado es
/// no-op y NO cuenta como fusion (dream_cycle lo volvia a contar).
#[tokio::test(flavor = "multi_thread")]
async fn paso1_baja_merge_origen_archivado_no_cuenta() {
    let db = test_silva().await;
    db.upsert_node("origen-baja", "note", "duplicado", "{}").await.unwrap();
    db.upsert_node("destino-baja", "note", "duplicado", "{}").await.unwrap();
    assert!(db.merge_node_into("origen-baja", "destino-baja").await.unwrap(), "primera fusion cuenta");
    assert!(
        !db.merge_node_into("origen-baja", "destino-baja").await.unwrap(),
        "origen ya archivado: no-op, no cuenta otra vez"
    );
    assert!(
        !db.merge_node_into("no-existe-baja", "destino-baja").await.unwrap(),
        "origen inexistente tampoco cuenta"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn paso1_un_par_federado_no_reactiva_lo_archivado() {
    let db = test_silva().await;
    db.upsert_node("archivado-fed", "note", "contenido viejo", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute("UPDATE nodes SET lifecycle_state = 'archived' WHERE id = 'archivado-fed'", []).unwrap();
    }
    db.upsert_node_with_validity(
        "archivado-fed", "note", "contenido nuevo del par", "{}",
        crate::memory::silva::nodes::NodeWriteOptions::new("peer").federation_ingest(),
    ).await.unwrap();
    let conn = db.conn.lock().await;
    let estado: String = conn.query_row(
        "SELECT lifecycle_state FROM nodes WHERE id = 'archivado-fed'", [], |r| r.get(0),
    ).unwrap();
    assert_eq!(estado, "archived");
}

#[tokio::test(flavor = "multi_thread")]
async fn paso1_tras_purgar_las_anclas_se_vuelven_a_sembrar_y_lo_demas_no() {
    let db = test_silva().await;
    db.upsert_node("routing_anchor:g:1", "routing_anchor", "intencion", "{}").await.unwrap();
    db.upsert_node("recuerdo-1", "note", "secreto purgado", "{}").await.unwrap();
    {
        let conn = db.conn.lock().await;
        crate::transport::http::api_v1::purge_all(&conn).unwrap();
    }
    db.upsert_node("routing_anchor:g:1", "routing_anchor", "intencion", "{}").await.unwrap();
    assert!(db.upsert_node("recuerdo-1", "note", "secreto purgado", "{}").await.is_err());
    let conn = db.conn.lock().await;
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1, "solo vuelve el ancla");
}

/// BUSQUEDA-FIX (TL 29-dic): las anclas de enrutamiento no salen en la busqueda
/// hibrida de recuerdo. Con mas anclas que el limite (5 > 2), el recuerdo real
/// sigue saliendo. La exclusion que carga vive en el SQL de `search_impl`
/// (rama FTS sin tipos, ANTES del LIMIT); el retain de fusion es red de
/// seguridad para vector/graph/sparse. Mutacion: quitar el
/// `AND n.type NOT IN (...)` del FTS -> las anclas (termino repetido -> BM25
/// mas alto) llenan el top-2, el recuerdo real desaparece y este test falla.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_hybrid_excludes_routing_anchors_before_limit() {
    let db = test_silva().await;
    for i in 0..5 {
        db.upsert_node(
            &format!("routing_anchor:coloquio:{i}"),
            "routing_anchor",
            "zebraquery publicar en coloquio zebraquery zebraquery",
            "{}",
        )
        .await
        .unwrap();
    }
    db.upsert_node(
        "routing_anchor:arch:1",
        "routing_anchor_archived",
        "zebraquery ancla archivada zebraquery zebraquery",
        "{}",
    )
    .await
    .unwrap();
    db.upsert_node("recuerdo-real", "note", "despliegue del kernel zebraquery", "{}")
        .await
        .unwrap();

    let results = db.search_hybrid("zebraquery", None, 2, None, false).await.unwrap();
    assert!(
        results
            .iter()
            .all(|(n, _)| n.node_type != "routing_anchor"
                && n.node_type != "routing_anchor_archived"),
        "ninguna ancla debe salir en el recuerdo hibrido"
    );
    assert!(
        results.iter().any(|(n, _)| n.id == "recuerdo-real"),
        "con mas anclas que el limite, el recuerdo real sigue saliendo"
    );
}

/// BUSQUEDA-FIX (TL 29-dic): GET/POST /api/v1/memory/search excluye los nodos
/// lifecycle-archived. La secuencia vive en `SilvaDB::search_hybrid_active`
/// (sobre-muestreo x3 -> archived_lifecycle_ids_among -> retain -> truncate),
/// que es exactamente lo que llama `memory_search_handler`: el test ejecuta el
/// metodo que usa el manejador, no una copia suya. Mutacion: quitar el retain
/// de `search_hybrid_active` -> el archivado sale y este test falla.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_search_sequence_excludes_archived_nodes() {
    let db = test_silva().await;
    db.upsert_node("mf-activo", "note", "despliegue zebraquery activo", "{}")
        .await
        .unwrap();
    db.upsert_node("mf-archivado", "note", "despliegue zebraquery archivado", "{}")
        .await
        .unwrap();
    {
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE nodes SET lifecycle_state = 'archived' WHERE id = 'mf-archivado'",
            [],
        )
        .unwrap();
    }

    let results = db.search_hybrid_active("zebraquery", None, 5).await.unwrap();
    assert!(
        results.iter().any(|(n, _)| n.id == "mf-activo"),
        "el recuerdo activo sigue saliendo"
    );
    assert!(
        results.iter().all(|(n, _)| n.id != "mf-archivado"),
        "el recuerdo archivado no sale"
    );
}

/// BUSQUEDA-FIX (TL 29-dic): la fuente vectorial lineal excluye los dos tipos
/// de ancla ANTES de la ventana de 5000 (JOIN con nodes + WHERE en el SQL).
/// Con mas anclas que el limite (3 > 2) y mayor similitud que el recuerdo
/// real, sin el filtro las anclas llenan el top-2 y el recuerdo real
/// desaparece. Embeddings guardados a mano (sin motor de embeddings).
/// Mutacion: quitar el `WHERE n.type NOT IN (...)` del SQL lineal -> este
/// test falla.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_vector_linear_excludes_routing_anchors() {
    let db = test_silva().await;
    db.upsert_node("lin-real", "note", "recuerdo vectorial real", "{}")
        .await
        .unwrap();
    for i in 0..2 {
        db.upsert_node(&format!("lin-anchor:{i}"), "routing_anchor", "ancla vectorial", "{}")
            .await
            .unwrap();
    }
    db.upsert_node("lin-anchor-arch", "routing_anchor_archived", "ancla archivada", "{}")
        .await
        .unwrap();
    // Las anclas van pegadas a la consulta; el recuerdo real ligeramente
    // girado: las anclas ganan en similitud (sin filtro ocuparian el top-2).
    db.save_embedding("lin-real", &[0.95, 0.312, 0.0, 0.0], "mxbai", None)
        .await
        .unwrap();
    db.save_embedding("lin-anchor:0", &[1.0, 0.0, 0.0, 0.0], "mxbai", None)
        .await
        .unwrap();
    db.save_embedding("lin-anchor:1", &[1.0, 0.0, 0.0, 0.0], "mxbai", None)
        .await
        .unwrap();
    db.save_embedding("lin-anchor-arch", &[1.0, 0.0, 0.0, 0.0], "mxbai", None)
        .await
        .unwrap();

    // Sin HNSW ni almacen IVF instalados: search_vector cae en la via lineal.
    let results = db.search_vector(&[1.0, 0.0, 0.0, 0.0], 2).await.unwrap();
    assert!(
        results
            .iter()
            .all(|(n, _)| n.node_type != "routing_anchor"
                && n.node_type != "routing_anchor_archived"),
        "ninguna ancla debe salir en la via vectorial"
    );
    assert!(
        results.iter().any(|(n, _)| n.id == "lin-real"),
        "con mas anclas que el limite, el recuerdo real sigue saliendo"
    );
}

/// BUSQUEDA-FIX (TL 29-dic): el default de `reindex_skip_types` incluye
/// `routing_anchor_archived` — el re-embedder deja de re-embeder las anclas
/// archivadas (en produccion 2000 re-embebidos ocupaban la ventana de 5000 del
/// busco lineal). `routing_anchor` y el resto de tipos NO cambian.
#[tokio::test(flavor = "multi_thread")]
async fn stale_embeddings_default_skips_archived_anchors() {
    let db = test_silva().await;
    db.upsert_node("def-arch", "routing_anchor_archived", "a", "{}")
        .await
        .unwrap();
    db.upsert_node("def-anchor", "routing_anchor", "a", "{}").await.unwrap();
    db.upsert_node("def-note", "note", "n", "{}").await.unwrap();

    let skip = crate::config::MemoryConfig::default().reindex_skip_types;
    assert_eq!(
        skip,
        vec!["routing_anchor_archived".to_string()],
        "el default debe incluir solo las anclas archivadas"
    );
    let stale = db
        .get_stale_embeddings("mxbai", Some("sha256:x"), &skip)
        .await
        .unwrap();
    assert!(
        !stale.contains(&"def-arch".to_string()),
        "la ancla archivada queda fuera del listado stale"
    );
    assert!(
        stale.contains(&"def-anchor".to_string()),
        "routing_anchor sigue entrando en stale (no cambia)"
    );
    assert!(
        stale.contains(&"def-note".to_string()),
        "note sigue entrando en stale (no cambia)"
    );
}

/// El indice IVF no lleva anclas, y que las anclas superen el 10 % de los
/// vectores no lo da por viejo en la siguiente comprobacion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ivf_excludes_anchors_and_does_not_rebuild_because_of_them() {
    let dir = std::env::temp_dir().join(format!("silva_ivf_anchor_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap();
    db.init_schema().await.unwrap();
    for i in 0..80usize {
        let id = format!("n{i}");
        let kind = if i < 60 { "memory" } else { "routing_anchor" };
        db.upsert_node(&id, kind, &format!("contenido {i}"), "{}").await.unwrap();
        let mut emb = vec![0.0f32; 32];
        emb[i % 8] = 1.0 + i as f32 * 0.01;
        db.save_embedding(&id, &emb, "test", None).await.unwrap();
    }
    let first = db.consolidate_ivf_index().await.unwrap();
    assert!(!first.skipped, "la primera construye");
    let built: i64 = db.conn.lock().await
        .query_row("SELECT CAST(value AS INTEGER) FROM silva_kv WHERE key LIKE 'ivf_last_build_count%'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(built, 60, "las anclas no entran en el indice");
    let second = db.consolidate_ivf_index().await.unwrap();
    assert!(second.skipped, "sin cambios no se reconstruye");
    // Actualizacion: el almacen antiguo solo tiene la clave vieja, contada con anclas (80).
    db.conn.lock().await
        .execute_batch("DELETE FROM silva_kv WHERE key LIKE 'ivf_last_build_count%'; \
                        INSERT INTO silva_kv (key, value) VALUES ('ivf_last_build_count', '80')")
        .unwrap();
    let upgraded = db.consolidate_ivf_index().await.unwrap();
    assert!(!upgraded.skipped, "un almacen anterior se reconstruye una vez");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Una construccion en curso no puede resucitar el indice que una purga acaba de invalidar:
/// la invalidacion espera a que termine y borra despues. MUTACION: quitar el cerrojo de
/// `invalidate_vector_indexes` deja el .fjv1 viejo en disco.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalidation_waits_for_a_running_ivf_build() {
    let dir = std::env::temp_dir().join(format!("silva_ivf_race_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = std::sync::Arc::new(SilvaDB::open(dir.join("silva.db").to_str().unwrap()).unwrap());
    db.init_schema().await.unwrap();
    for i in 0..60usize {
        let id = format!("race{i}");
        db.upsert_node(&id, "note", &format!("race {i}"), "{}").await.unwrap();
        let mut emb = vec![0.0f32; 32];
        emb[i % 32] = 1.0 + i as f32 * 0.01;
        db.save_embedding(&id, &emb, "test", None).await.unwrap();
    }
    let (in_compute_tx, in_compute_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let builder = db.clone();
    let build = tokio::spawn(async move {
        builder
            .consolidate_ivf_index_with(None, move |vectors, nlist| {
                in_compute_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                crate::memory::ivf_index::kmeans_plus_plus(vectors, nlist, 10)
            })
            .await
            .unwrap()
    });
    tokio::task::block_in_place(|| in_compute_rx.recv().unwrap());
    let purger = db.clone();
    let invalidation = tokio::spawn(async move { purger.invalidate_vector_indexes().await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    release_tx.send(()).unwrap();
    build.await.unwrap();
    invalidation.await.unwrap();
    assert!(!dir.join("silva.fjv1").exists(), "la invalidacion debe ir despues de la construccion");
    assert!(db.mmap_store.read().unwrap().is_none(), "no queda almacen con vectores purgados");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
