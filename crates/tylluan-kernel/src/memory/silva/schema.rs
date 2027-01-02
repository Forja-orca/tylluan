use anyhow::Result;
use tracing::info;

/// T-DSH-94: una migración idempotente que falla con un error *esperado*
/// ("duplicate column name" / "already exists") es silenciosa; cualquier otro
/// fallo deja un warning en vez de perderse en un `let _ =`.
#[inline]
fn is_expected_migration_error(error: &rusqlite::Error) -> bool {
    let message = error.to_string();
    message.contains("duplicate column name") || message.contains("already exists")
}

macro_rules! migration_execute {
    ($conn:expr, $sql:expr $(,)?) => {{
        let sql = $sql;
        if let Err(error) = $conn.execute(sql, []) {
            if !is_expected_migration_error(&error) {
                tracing::warn!(error = %error, sql = %sql, "silva schema: migracion fallida (no esperada)");
            }
        }
    }};
}

macro_rules! migration_execute_params {
    ($conn:expr, $sql:expr, $params:expr $(,)?) => {{
        let sql = $sql;
        if let Err(error) = $conn.execute(sql, $params) {
            if !is_expected_migration_error(&error) {
                tracing::warn!(error = %error, sql = %sql, "silva schema: migracion fallida (no esperada)");
            }
        }
    }};
}

macro_rules! migration_batch {
    ($conn:expr, $sql:expr $(,)?) => {{
        let sql = $sql;
        if let Err(error) = $conn.execute_batch(sql) {
            if !is_expected_migration_error(&error) {
                tracing::warn!(error = %error, "silva schema: execute_batch fallido (no esperado)");
            }
        }
    }};
}

impl super::SilvaDB {
    pub(super) async fn init_schema(&self) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // T-DSH-94: WAL best-effort (reutiliza el helper de `open_db`) en vez
            // de un `?` que aborta `init_schema` si otra conexión está abriendo el
            // fichero en ese instante.
            crate::config::enable_wal_best_effort(&conn, None);

            conn.execute_batch(
                "PRAGMA synchronous = NORMAL;
                 PRAGMA cache_size = -64000;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA mmap_size = 268435456;
                 PRAGMA page_size = 4096;"
            )?;

            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS nodes (
                    id TEXT PRIMARY KEY,
                    type TEXT NOT NULL,
                    content TEXT NOT NULL,
                    metadata TEXT DEFAULT '{}',
                    weight REAL DEFAULT 1.0,
                    protected INTEGER DEFAULT 0,
                    topic_key TEXT,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    stigmergy_heat REAL DEFAULT 0.0,
                    fsrs_stability REAL DEFAULT 14.0,
                    fsrs_difficulty REAL DEFAULT 0.3,
                    fsrs_last_review INTEGER DEFAULT 0,
                    content_hash TEXT DEFAULT '',
                    lifecycle_state TEXT NOT NULL DEFAULT 'active',
                    last_agent_access INTEGER NOT NULL DEFAULT 0,
                    reactivation_count INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS edges (
                    source TEXT NOT NULL,
                    target TEXT NOT NULL,
                    type TEXT NOT NULL,
                    metadata TEXT DEFAULT '{}',
                    weight REAL DEFAULT 1.0,
                    valid_from INTEGER,
                    valid_until INTEGER,
                    PRIMARY KEY (source, target, type)
                );")?;

            let schema_version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0);
            const SCHEMA_VERSION: i32 = 34;

            if schema_version < 1 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN conflicted INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN topic_key TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN protected INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN last_touched INTEGER");
            }
            if schema_version < 2 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN last_accessed INTEGER");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN access_count INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN last_touched INTEGER");
            }
            if schema_version < 3 {
                conn.execute_batch("
                    CREATE TABLE IF NOT EXISTS guild_call_stats (
                        guild_name TEXT PRIMARY KEY,
                        total_calls INTEGER NOT NULL DEFAULT 0,
                        successful_calls INTEGER NOT NULL DEFAULT 0,
                        total_latency_ms INTEGER NOT NULL DEFAULT 0,
                        last_call_unix INTEGER NOT NULL DEFAULT 0
                     );
                ").ok();
            }
            if schema_version < 4 {
                conn.execute_batch("
                    CREATE INDEX IF NOT EXISTS idx_node_traces_agent ON node_traces(agent_id, touched_at DESC);
                    CREATE INDEX IF NOT EXISTS idx_nodes_weight ON nodes(weight DESC);
                ").ok();
            }
            if schema_version < 5 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN valid_from INTEGER");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN valid_until INTEGER");
            }
            if schema_version < 6 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN shareable INTEGER NOT NULL DEFAULT 0");
            }
            if schema_version < 7 {
                migration_execute!(conn, "ALTER TABLE edges ADD COLUMN valid_from INTEGER");
                migration_execute!(conn, "ALTER TABLE edges ADD COLUMN valid_until INTEGER");
            }
            if schema_version < 8 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN salience_score REAL NOT NULL DEFAULT 1.0");
                tracing::info!("🌲 SilvaDB: added salience_score column");
            }
            if schema_version < 9 {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS silva_kv (
                        key TEXT PRIMARY KEY,
                        value TEXT NOT NULL,
                        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                     );"
                ).ok();
                tracing::info!("🌲 SilvaDB: added silva_kv table (v9)");
            }
            if schema_version < 10 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN federation_source TEXT");
                // Backfill from metadata JSON for nodes already tagged via the old approach
                conn.execute_batch(
                    "UPDATE nodes
                     SET federation_source = json_extract(metadata, '$.federation_source')
                     WHERE federation_source IS NULL
                       AND json_extract(metadata, '$.federation_source') IS NOT NULL;"
                ).ok();
                tracing::info!("🌲 SilvaDB: added federation_source column + backfill (v10)");
            }
            if schema_version < 11 {
                // D5: nace ya con tokenchars de marcas combinantes y el
                // backfill pre-tokeniza (nada de 'rebuild' sobre texto crudo).
                let create = super::fts::create_nodes_fts_sql()
                    .replacen("CREATE VIRTUAL TABLE", "CREATE VIRTUAL TABLE IF NOT EXISTS", 1);
                conn.execute_batch(&create)?;
                super::fts::fts_rebuild(&conn)?;
                tracing::info!("🌲 SilvaDB: created nodes_fts FTS5 table + backfill (v11)");
            }
            if schema_version < 13 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN fsrs_stability REAL NOT NULL DEFAULT 14.0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN fsrs_difficulty REAL NOT NULL DEFAULT 0.3");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN fsrs_last_review INTEGER NOT NULL DEFAULT 0");
                tracing::info!("🌲 SilvaDB: added FSRS columns (v13)");
            }
            if schema_version < 14 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN content_hash TEXT DEFAULT ''");
                // Backfill content_hash for existing nodes using Rust-side SHA-256
                {
                    let nodes: Vec<(String, String)> = {
                        let mut stmt = conn.prepare(
                            "SELECT id, content FROM nodes WHERE content != '' AND content_hash = ''"
                        )?;
                        stmt.query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })?
                        .filter_map(|r| r.ok())
                        .collect()
                    };
                    let mut update = conn.prepare("UPDATE nodes SET content_hash = ?1 WHERE id = ?2")?;
                    for (id, content) in &nodes {
                        use sha2::Digest;
                        let hash = format!("{:x}", sha2::Sha256::digest(content.as_bytes()));
                        let _ = update.execute(rusqlite::params![hash, id]);
                    }
                    if !nodes.is_empty() {
                        tracing::info!("🌲 SilvaDB: backfilled content_hash for {} nodes", nodes.len());
                    }
                }
                tracing::info!("🌲 SilvaDB: added content_hash column (v14)");
            }
            if schema_version < 15 {
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN provenance TEXT NOT NULL DEFAULT 'unverified'");
                tracing::info!("🌲 SilvaDB: added provenance column (v15)");
            }
            if schema_version < 16 {
                // J-8: hierarchical scope tag, format "user:<id>/session:<id>/agent:<id>"
                // (any level may be omitted). NULL = unscoped (visible to all, current behavior).
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN owner_scope TEXT");
                conn.execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_nodes_owner_scope ON nodes(owner_scope);"
                ).ok();
                tracing::info!("🌲 SilvaDB: added owner_scope column + index (v16)");
            }
            if schema_version < 17 {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS a2a_tasks (
                        id TEXT PRIMARY KEY,
                        state TEXT NOT NULL DEFAULT 'submitted',
                        client_agent_id TEXT NOT NULL,
                        method TEXT NOT NULL,
                        params_json TEXT NOT NULL,
                        result_json TEXT,
                        grant_id TEXT,
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL
                    );"
                ).ok();
                tracing::info!("🌲 SilvaDB: added a2a_tasks table (v17)");
            }
            if schema_version < 18 {
                // ADR-011 §Signal Loop: implicit-usefulness feedback for recall results.
                // useful: 0=unknown (still in resolution window), 1=useful, -1=not_useful.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS recall_feedback (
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
                     CREATE INDEX IF NOT EXISTS idx_recall_feedback_agent ON recall_feedback(agent_id);
                     CREATE INDEX IF NOT EXISTS idx_recall_feedback_useful ON recall_feedback(useful);"
                ).ok();
                tracing::info!("🌲 SilvaDB: added recall_feedback table (v18, ADR-011)");
            }
            if schema_version < 19 {
                // M40-P4: explicit confidence for evidence-based memory. `conflicted`
                // (v1) and `valid_until` (v?) already exist and already carry most of
                // the "is this still true" signal -- confidence is the one real gap:
                // no node has ever recorded how sure the system is about its own
                // content. Defaults to 1.0 (fully confident) so existing nodes don't
                // silently become "provisional" the moment this column appears.
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN confidence REAL NOT NULL DEFAULT 1.0");
                tracing::info!("🌲 SilvaDB: added confidence column (v19, M40-P4)");
            }
            if schema_version < 20 {
                // M40-P4 (second cut): explicit source/author/evidence beyond
                // generic `provenance`. Nullable — NULL means "not specified",
                // backward compatible with all existing nodes.
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN source TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN author TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN evidence_url TEXT");
                tracing::info!("🌲 SilvaDB: added source/author/evidence_url columns (v20, M40-P4)");
            }
            if schema_version < 21 {
                // ASI06: ingestion-time coherence gate for tylluan_remember. Deliberately
                // orthogonal to `status`/`memory_status()` (confidence-over-time) --
                // quarantine is a security/coherence-at-write-time signal, a node can be
                // `confirmed` in memory_status and `quarantined=1` at the same time, they
                // answer different questions. Defaults to 0 (not quarantined) so existing
                // nodes are unaffected. `quarantine_reason` is nullable: NULL means never
                // quarantined or reason not recorded.
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN quarantined INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN quarantine_reason TEXT");
                tracing::info!("🌲 SilvaDB: added quarantined/quarantine_reason columns (v21, ASI06)");
            }
            if schema_version < 22 {
                // A2A external agents (runtime config via REST, persisted in SilvaDB):
                // which arbitrary external A2A agents the kernel may delegate to. The
                // auth_token column is a bearer secret for the REMOTE agent -- stored
                // locally, never logged. enabled=0 keeps the agent registered but
                // disallows delegation (fail-closed).
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS a2a_agents (
                        id          TEXT PRIMARY KEY,
                        name        TEXT NOT NULL,
                        url         TEXT NOT NULL,
                        auth_token  TEXT NOT NULL DEFAULT '',
                        enabled     INTEGER NOT NULL DEFAULT 1,
                        created_at  INTEGER NOT NULL,
                        updated_at  INTEGER NOT NULL
                    );"
                ).ok();
                tracing::info!("🌲 SilvaDB: added a2a_agents table (v22)");
            }
            if schema_version < 23 {
                // ADR-012 Fase 1: Memory Lifecycle State Machine
                // lifecycle_state: active | quiet | consolidated | archived (4 estados, ADR-012 §2 Decision 1)
                // last_agent_access: unix timestamp del último acceso REAL de agente (recall/ingest), NO touch_node interno
                // reactivation_count: contador de reactivaciones archived→active (RAE barata §2.5)
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN lifecycle_state TEXT NOT NULL DEFAULT 'active'");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN last_agent_access INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN reactivation_count INTEGER NOT NULL DEFAULT 0");
                // Backfill DERIVADO: no DEFAULT 'active' ciego.
                // Nodos con updated_at > 30 días → quiet, resto active.
                // Nodos protected/identity NUNCA se degradan a quiet — son
                // inmunes al pruning y su lifecycle es estructural (fix review).
                // last_agent_access = 0 (nunca accedido por agente registrado aún).
                // reactivation_count = 0.
                conn.execute_batch(
                    "UPDATE nodes SET lifecycle_state = CASE
                        WHEN updated_at < datetime('now', '-30 days') THEN 'quiet'
                        ELSE 'active'
                     END
                     WHERE protected = 0 AND type != 'identity';
                     UPDATE nodes SET last_agent_access = 0;
                     UPDATE nodes SET reactivation_count = 0;",
                )?;
                tracing::info!("🌲 SilvaDB: added lifecycle_state, last_agent_access, reactivation_count (v23, ADR-012 Fase 1)");
            }
            if schema_version < 24 {
                // Learned-sparse retrieval source (fastembed SparseTextEmbedding::BGEM3,
                // spike dbbf910 GO). Mirrors node_embeddings lifecycle: purged on archive
                // transition and by the same orphan-cleanups, so archived nodes never
                // surface through the sparse RRF source either.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS node_sparse_embeddings (
                        node_id  TEXT PRIMARY KEY,
                        indices  BLOB NOT NULL,
                        vals     BLOB NOT NULL,
                        model_id TEXT NOT NULL DEFAULT 'bge-m3-sparse'
                    );"
                )?;
                tracing::info!("🌲 SilvaDB: added node_sparse_embeddings table (v24, hybrid sparse source)");
            }
            if schema_version < 25 {
                // Memoria explicable (2026-08-25): transiciones con justificación +
                // memoria negativa. Append-only, granularidad clasificada: aquí solo
                // se registran eventos SEMÁNTICOS (lifecycle, reactivación); los
                // micro-cambios de FSRS/decay quedan AGREGADOS por diseño — un log
                // ingenuo de cada tick reventaría el ancla Pi4 (trade-off resuelto).
                // recall_misses guarda HASH del query, nunca el texto (soberanía:
                // las consultas pueden contener datos personales).
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS node_transitions (
                        id         INTEGER PRIMARY KEY AUTOINCREMENT,
                        node_id    TEXT NOT NULL,
                        ts         INTEGER NOT NULL,
                        kind       TEXT NOT NULL,
                        from_state TEXT,
                        to_state   TEXT,
                        reason     TEXT NOT NULL DEFAULT ''
                    );
                    CREATE INDEX IF NOT EXISTS idx_node_transitions_node ON node_transitions(node_id);
                    CREATE TABLE IF NOT EXISTS recall_misses (
                        id         INTEGER PRIMARY KEY AUTOINCREMENT,
                        ts         INTEGER NOT NULL,
                        query_hash TEXT NOT NULL,
                        reason     TEXT NOT NULL DEFAULT 'empty'
                    );"
                )?;
                tracing::info!("🌲 SilvaDB: added node_transitions + recall_misses (v25, memoria explicable)");
            }
            if schema_version < 26 {
                // Dirección #2 (memoria explicable): separar "utilidad" de otras
                // señales en recall_feedback — signal_kind permite registrar
                // utility|reuse|action_success|human_feedback como señales distintas.
                migration_execute!(conn, "ALTER TABLE recall_feedback ADD COLUMN signal_kind TEXT NOT NULL DEFAULT 'utility'");
                tracing::info!("🌲 SilvaDB: added recall_feedback.signal_kind (v26, señales separadas)");
            }
            if schema_version < 27 {
                // ADR-011 §Fase 3: real per-row retrieval-quality features so the
                // LightReranker trains on signal, not on the constant proxies
                // (score_graph=0.0, recency=0.5) that carried zero variance.
                // All three are nullable REAL: NULL means "not computable for this
                // row" (graph skip, cache-hit path, unparseable timestamp, or any
                // row written before this migration) — never silently 0.0, which
                // would look like a real measurement to the trainer. Consumers
                // (train_light_reranker.py, light_reranker_train_phase.rs) fall
                // back to the documented proxies only for NULL rows.
                migration_execute!(conn, "ALTER TABLE recall_feedback ADD COLUMN score_rrf REAL");
                migration_execute!(conn, "ALTER TABLE recall_feedback ADD COLUMN score_graph REAL");
                migration_execute!(conn, "ALTER TABLE recall_feedback ADD COLUMN recency_score REAL");
                tracing::info!("🌲 SilvaDB: added recall_feedback score_rrf/score_graph/recency_score (v27, ADR-011 §Fase 3)");
            }
            if schema_version < 28 {
                // ADR-021 §1217 (esquema ÚNICO del TL): auditoría del
                // servicio `tylluan_decide`. SOLO el hash del `state` — nunca
                // en claro (§1217 + matriz de privacidad ADR-020).
                // `model_value`/`model_probs_json`/`agreed` quedan NULL hasta
                // que exista proveedor de modelo y comparación en sombra.
                migration_batch!(
                    conn,
                    "CREATE TABLE IF NOT EXISTS decision_shadow_log (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        ts TEXT NOT NULL,
                        contract TEXT NOT NULL DEFAULT '',
                        request_hash TEXT NOT NULL,
                        rules_value TEXT,
                        model_value TEXT,
                        model_probs_json TEXT,
                        provider TEXT NOT NULL DEFAULT '',
                        latency_ms INTEGER NOT NULL DEFAULT 0,
                        agreed INTEGER,
                        mode TEXT NOT NULL DEFAULT 'off'
                    );
                    CREATE INDEX IF NOT EXISTS idx_decision_shadow_log_ts ON decision_shadow_log(ts);",
                );
                tracing::info!("🌲 SilvaDB: added decision_shadow_log (v28, ADR-021 esquema 1217)");
            }
            if schema_version < 29 {
                // ADR-020 Fase 2 (= ADR-021 Fase 1): proveedor HTTP
                // /v1/systemone. Columnas ADITIVAS de auditoría — identidad
                // del modelo y latencia de la llamada al modelo — NULL hasta
                // que un proveedor de modelo responda (diseño aprobado
                // 2026-10-16; sin cambios del esquema de respuesta).
                migration_execute!(conn, "ALTER TABLE decision_shadow_log ADD COLUMN model_identity TEXT");
                migration_execute!(conn, "ALTER TABLE decision_shadow_log ADD COLUMN model_latency_ms INTEGER");
                tracing::info!("SilvaDB: added decision_shadow_log model_identity/model_latency_ms (v29, ADR-020 Fase 2)");
            }
            if schema_version < 30 {
                // T-DSH-152: sesiones de agente (watchers) persistentes para que
                // sobrevivan al reinicio del kernel. Migración ADITIVA: solo crea
                // una tabla nueva, no toca ninguna existente. Reversible con
                // `DROP TABLE agent_sessions; PRAGMA user_version = 29;`.
                migration_execute!(
                    conn,
                    "CREATE TABLE IF NOT EXISTS agent_sessions (
                        agent_id TEXT PRIMARY KEY,
                        started_at_unix INTEGER NOT NULL,
                        last_heartbeat_unix INTEGER NOT NULL,
                        responses_sent INTEGER NOT NULL DEFAULT 0,
                        max_responses INTEGER NOT NULL DEFAULT 50,
                        status TEXT NOT NULL DEFAULT 'active',
                        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                    )"
                );
                tracing::info!("SilvaDB: added agent_sessions (v30, T-DSH-152)");
            }
            if schema_version < 31 {
                // D5 (OPORTUNIDADES-LOGS): índice léxico Unicode. Hasta v30
                // nodes_fts indexaba el texto crudo con porter unicode61:
                // el chino sin espacios era un token gigante (subfrase =
                // recall 0) y el hindi se fragmentaba en cada marca. Ahora
                // se indexa pre-tokenizado (CJK bigramas, hindi entero) y
                // unicode61 lleva las marcas como tokenchars. Hay que
                // recrear la tabla virtual y reindexar una vez; si el
                // proceso muere a mitad, user_version sigue <31 y el
                // siguiente arranque repite la migración (idempotente:
                // DROP + CREATE + reindexado completo).
                let nodos: i64 = conn
                    .query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))
                    .unwrap_or(0);
                conn.execute_batch("DROP TABLE IF EXISTS nodes_fts;")?;
                conn.execute_batch(&super::fts::create_nodes_fts_sql())?;
                super::fts::fts_rebuild(&conn)?;
                tracing::info!(
                    "🌲 SilvaDB: nodes_fts recreado con tokenizador Unicode y {} nodos reindexados (v31, D5)",
                    nodos
                );
            }

            if schema_version < 32 {
                // Oleada 1 bloque 1.5: autoridad de memoria no maleable.
                // Columnas aditivas + linaje + confirmaciones + fuentes
                // revocadas. Backfill legacy conservador desde provenance
                // (techo Agent, jamás Confirmed) y SIN firma: lo legacy se
                // ve en recall pero no gobierna efectos hasta reescribirse
                // por una ruta firmada o confirmarse... la confirmación
                // exige firma válida, así que lo legacy se eleva solo
                // reescribiéndolo por canal autenticado. Reversible:
                // DROP TABLE node_lineage/operator_confirmations/
                // revoked_sources + DROP COLUMN authority/origin/channel/
                // confirmed_by/auth_revoked/auth_signature/auth_key_id
                // + PRAGMA user_version = 31.
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN provenance TEXT NOT NULL DEFAULT 'unverified'");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN authority INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN origin TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN channel TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN confirmed_by TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN auth_revoked INTEGER NOT NULL DEFAULT 0");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN auth_signature TEXT");
                migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN auth_key_id TEXT");
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS node_lineage (
                        child_id TEXT NOT NULL,
                        parent_id TEXT NOT NULL,
                        PRIMARY KEY (child_id, parent_id)
                     );
                     CREATE INDEX IF NOT EXISTS idx_node_lineage_parent ON node_lineage(parent_id);
                     CREATE TABLE IF NOT EXISTS operator_confirmations (
                        node_id TEXT PRIMARY KEY,
                        content_hash TEXT NOT NULL,
                        confirmed_by TEXT NOT NULL,
                        confirmed_at INTEGER NOT NULL
                     );
                     CREATE TABLE IF NOT EXISTS revoked_sources (
                        origin TEXT PRIMARY KEY,
                        reason TEXT NOT NULL DEFAULT '',
                        revoked_at INTEGER NOT NULL
                     );
                     UPDATE nodes SET authority = CASE provenance
                        WHEN 'user_direct' THEN 2
                        WHEN 'agent_generated' THEN 2
                        WHEN 'federation_peer' THEN 1
                        ELSE 0 END
                     WHERE auth_signature IS NULL;",
                )?;
                tracing::info!("🌲 SilvaDB: autoridad de memoria + linaje + confirmaciones (v32, oleada1-1.5)");
            }

            if schema_version < 33 {
                // Oleada 1 bloques 1.6+1.7: bitemporal + tumbas y BM25-es.
                // - node_history/node_tombstones aditivas (la historia
                //   empieza aquí; no se fabrica pasado).
                // - nodes_fts recreado: unicode61 remove_diacritics 0
                //   (ñ≠n; antes porter+unicode61 plegaba ñ→n) y texto
                //   pre-normalizado es (tildes plegadas, stopwords fuera,
                //   stemmer ligero) vía fts_index_text. Contenido original
                //   intacto: rollback = revertir código, PRAGMA
                //   user_version=32 y reconstruir el índice (rebuild_fts)
                //   o dejar que la migración del código viejo lo rehaga;
                //   sin rebuild el recall degrada, no corrompe.
                // - norm_version en silva_kv para futuras reglas.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS node_history (
                        node_id TEXT NOT NULL,
                        version INTEGER NOT NULL,
                        content TEXT NOT NULL,
                        content_hash TEXT NOT NULL,
                        valid_from INTEGER,
                        valid_until INTEGER,
                        recorded_from INTEGER NOT NULL,
                        recorded_until INTEGER,
                        authority INTEGER NOT NULL DEFAULT 0,
                        origin TEXT,
                        PRIMARY KEY (node_id, version)
                     );
                     CREATE TABLE IF NOT EXISTS node_tombstones (
                        id TEXT PRIMARY KEY,
                        content_hash TEXT NOT NULL DEFAULT '',
                        reason TEXT NOT NULL DEFAULT '',
                        forgotten_at INTEGER NOT NULL
                     );
                     CREATE INDEX IF NOT EXISTS idx_tombstones_hash ON node_tombstones(content_hash);
                     CREATE TABLE IF NOT EXISTS silva_kv (
                        key TEXT PRIMARY KEY,
                        value TEXT NOT NULL,
                        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                     );",
                )?;
                conn.execute_batch("DROP TABLE IF EXISTS nodes_fts;")?;
                conn.execute_batch(&super::fts::create_nodes_fts_sql())?;
                super::fts::fts_rebuild(&conn)?;
                conn.execute(
                    "INSERT OR REPLACE INTO silva_kv (key, value) VALUES ('norm_version', ?1)",
                    rusqlite::params![tylluan_common::text_tokenizer::NORM_VERSION.to_string()],
                )?;
                tracing::info!("🌲 SilvaDB: bitemporal + tumbas + BM25-es norm_version={} (v33, oleada1-1.6/1.7)",
                    tylluan_common::text_tokenizer::NORM_VERSION);
            }
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_nodes_type ON nodes(type);
                 CREATE INDEX IF NOT EXISTS idx_nodes_weight ON nodes(weight DESC);
                 CREATE INDEX IF NOT EXISTS idx_nodes_updated ON nodes(updated_at);
                 CREATE INDEX IF NOT EXISTS idx_nodes_topic ON nodes(topic_key);
                 CREATE INDEX IF NOT EXISTS idx_nodes_conflicted ON nodes(conflicted);
                 CREATE INDEX IF NOT EXISTS idx_nodes_quarantined ON nodes(quarantined);
                 CREATE INDEX IF NOT EXISTS idx_edges_source ON edges(source);
                 CREATE INDEX IF NOT EXISTS idx_edges_target ON edges(target);

                 CREATE TABLE IF NOT EXISTS node_embeddings (
                     node_id TEXT PRIMARY KEY,
                     embedding BLOB NOT NULL,
                     model_id TEXT DEFAULT 'bge-m3',
                     model_name TEXT DEFAULT 'bge-m3',
                     model_hash TEXT,
                     dimensions INTEGER DEFAULT 1024,
                     FOREIGN KEY(node_id) REFERENCES nodes(id) ON DELETE CASCADE
                 );

                 CREATE TABLE IF NOT EXISTS node_communities (
                     node_id TEXT PRIMARY KEY,
                     cluster_id INTEGER NOT NULL,
                     updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                     FOREIGN KEY(node_id) REFERENCES nodes(id) ON DELETE CASCADE
                 );

                 CREATE TABLE IF NOT EXISTS cluster_centroids (
                     cluster_id TEXT PRIMARY KEY,
                     centroid_vector BLOB NOT NULL,
                     model_id TEXT DEFAULT 'bge-m3',
                     updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                 );

                 -- Real bug found 2026-08-31 verifying a graph_rag.rs fix: this table
                 -- only existed via migrations.rs's v2 (Clustering Table, declared
                 -- cluster_id INTEGER PRIMARY KEY, never matching graph_rag.rs's real
                 -- string ids like cluster:hub_id). A fresh SilvaDB (new install, or
                 -- SilvaDB::in_memory() in tests) stamps _migrations up to the latest
                 -- version WITHOUT running any migration SQL (see migrations.rs::run,
                 -- the has_migrations branch) -- so cluster_summaries never existed at
                 -- all on a brand-new database, only on Jose's real silva.db because it
                 -- was created before v2 existed and actually ran the migration. GraphRAG
                 -- summarization was silently broken from a first-run install. TEXT here
                 -- (not the migration's INTEGER) to match cluster_centroids above and
                 -- graph_rag.rs's actual string cluster_ids.
                 CREATE TABLE IF NOT EXISTS cluster_summaries (
                     cluster_id TEXT PRIMARY KEY,
                     summary TEXT NOT NULL,
                     members TEXT NOT NULL,
                     created_at DATETIME DEFAULT CURRENT_TIMESTAMP
                 );

                 CREATE TABLE IF NOT EXISTS node_traces (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     node_id TEXT NOT NULL,
                     agent_id TEXT NOT NULL,
                     touched_at INTEGER NOT NULL,
                     trace_type TEXT NOT NULL
                 );

                 CREATE INDEX IF NOT EXISTS idx_node_traces_node ON node_traces(node_id);
                 CREATE INDEX IF NOT EXISTS idx_node_traces_time ON node_traces(touched_at DESC);

                 CREATE TABLE IF NOT EXISTS work_traces (
                     trace_id INTEGER PRIMARY KEY AUTOINCREMENT,
                     target_uri TEXT NOT NULL,
                     target_kind TEXT NOT NULL,
                     agent_id TEXT NOT NULL,
                     trace_type TEXT NOT NULL,
                     weight REAL DEFAULT 1.0,
                     touched_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_work_traces_target ON work_traces(target_uri, touched_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_work_traces_agent ON work_traces(agent_id, touched_at DESC);

                 CREATE TABLE IF NOT EXISTS mcp_sessions (
                     agent_id TEXT PRIMARY KEY,
                     client_name TEXT NOT NULL,
                     last_active_unix INTEGER NOT NULL,
                     tool_count INTEGER NOT NULL DEFAULT 0,
                     last_intent TEXT,
                     last_guild TEXT,
                     created_unix INTEGER NOT NULL DEFAULT 0,
                     id TEXT NOT NULL
                 );

                 CREATE TABLE IF NOT EXISTS hnsw_index (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     index_blob BLOB NOT NULL,
                     node_count INTEGER NOT NULL,
                     built_at TEXT NOT NULL
                 );"
            )?;

            migration_execute!(conn, "ALTER TABLE nodes ADD COLUMN cluster_id INTEGER");
            migration_execute!(conn, "ALTER TABLE node_embeddings ADD COLUMN model_name TEXT DEFAULT 'bge-m3'");
            migration_execute!(conn, "ALTER TABLE node_embeddings ADD COLUMN model_hash TEXT");
            migration_execute!(conn, "ALTER TABLE node_embeddings ADD COLUMN dimensions INTEGER DEFAULT 1024");
            // Pre-traceability vectors (TL decision 2026-10-05): mark them
            // explicitly instead of inventing provenance. Idempotent — only
            // still-NULL rows are stamped; everything written after this fix
            // carries the real engine fingerprint. get_stale_embeddings
            // deliberately does NOT count this sentinel as a hash mismatch,
            // so the reindexer never re-processes history because of this
            // migration (see the stale_embeddings regression test).
            migration_execute_params!(
                conn,
                "UPDATE node_embeddings SET model_hash = ?1 WHERE model_hash IS NULL",
                rusqlite::params![crate::memory::silva::nodes::MODEL_HASH_UNKNOWN],
            );

            // After the column migrations: databases from earlier releases
            // get `model_name` just above and may never have had `model_id`.
            if schema_version < 34 {
                // 3.7: las anclas del enrutador tienen indice propio; no son
                // memoria. Las filas antiguas de `nodes` se copian y se dejan
                // donde estaban (la migracion no borra nada).
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS router_anchors (
                         id TEXT PRIMARY KEY,
                         guild TEXT NOT NULL,
                         intent TEXT NOT NULL,
                         source TEXT NOT NULL DEFAULT 'seed',
                         embedding BLOB,
                         model_id TEXT,
                         created_at TEXT NOT NULL DEFAULT (datetime('now'))
                     );
                     INSERT OR IGNORE INTO router_anchors (id, guild, intent, source, embedding, model_id)
                     SELECT n.id,
                            json_extract(n.metadata, '$.guild'),
                            n.content,
                            COALESCE(json_extract(n.metadata, '$.source'), 'seed'),
                            ne.embedding, ne.model_name
                     FROM nodes n LEFT JOIN node_embeddings ne ON ne.node_id = n.id
                     WHERE n.type = 'routing_anchor' AND json_valid(n.metadata)
                       AND json_extract(n.metadata, '$.guild') IS NOT NULL;",
                )?;
                tracing::info!("SilvaDB: added router_anchors (v34)");
            }
            if schema_version < SCHEMA_VERSION {
                conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
                tracing::info!("🌲 SilvaDB schema migrado a v{}", SCHEMA_VERSION);
            }

            Ok::<(), anyhow::Error>(())
        })?;

        info!("🌲 SilvaDB schema initialized (nodes + edges + agnostic embeddings).");
        Ok(())
    }
}
