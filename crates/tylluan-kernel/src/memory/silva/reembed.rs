//! D3 (oportunidades desde logs, 2026-12-16): re-embed por lotes con
//! checkpoint de la memoria antigua sin vector.
//!
//! El dolor: al activar un modelo (p. ej. bge-m3) el re-embed reportaba
//! 0 nodos y los recuerdos antiguos quedaban solo por BM25, sin cobertura
//! medible ni forma de reanudar. El reindexador agnóstico sí ve los nodos
//! sin vector (`get_stale_embeddings`), pero su primer tick llega a los
//! 600 s, procesa un cupo por tick y no deja checkpoint ni cobertura.
//!
//! Aquí: barrido por cursor (`id > ultimo_id`, orden estable) en lotes,
//! checkpoint persistente en `silva_kv` tras cada lote y cobertura
//! (total / con vector / sin vector / %) medida antes y después. Si el
//! proceso muere a mitad, la siguiente pasada reanuda tras el último lote
//! guardado; si un lote falla al embeber, el checkpoint NO avanza y ese
//! lote se reintenta en la reanudación.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::SilvaDB;
use super::nodes::build_contextual_text;

/// Clave del checkpoint en `silva_kv`.
pub const REEMBED_CHECKPOINT_KEY: &str = "reembed_sin_vector_checkpoint_v1";

/// Cobertura vectorial medible de la memoria (tipos excluidos fuera).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingCoverage {
    pub total: usize,
    pub con_vector: usize,
    pub sin_vector: usize,
}

impl EmbeddingCoverage {
    /// Porcentaje con vector; memoria vacía = 100 % (nada que cubrir).
    pub fn porcentaje(&self) -> f64 {
        if self.total == 0 {
            100.0
        } else {
            (self.con_vector as f64 / self.total as f64) * 100.0
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "total": self.total,
            "con_vector": self.con_vector,
            "sin_vector": self.sin_vector,
            "porcentaje": (self.porcentaje() * 10.0).round() / 10.0,
        })
    }
}

/// Checkpoint persistente del barrido. `completado = true` marca un barrido
/// cerrado: la siguiente pasada empieza de cero (recoge nodos nuevos sin
/// vector y reintenta los que fallaron al guardar).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Checkpoint {
    modelo: String,
    ultimo_id: Option<String>,
    guardados: usize,
    fallidos: usize,
    completado: bool,
}

/// Resultado de una pasada de re-embed.
#[derive(Debug, Clone)]
pub struct ReembedReport {
    /// Nodos guardados en esta pasada.
    pub guardados: usize,
    /// Nodos que no se pudieron guardar en esta pasada (contenido vacío o
    /// error de escritura); quedan sin vector y se reintentan en el
    /// siguiente barrido completo.
    pub fallidos: usize,
    pub lotes: usize,
    /// `Some(id)` si la pasada reanudó tras un checkpoint anterior.
    pub reanudado_desde: Option<String>,
    /// `false` si se paró por `max_lotes` con trabajo pendiente.
    pub completado: bool,
    pub cobertura_antes: EmbeddingCoverage,
    pub cobertura_despues: EmbeddingCoverage,
}

fn skip_clause(skip_types: &[String], first_param: usize) -> String {
    if skip_types.is_empty() {
        String::new()
    } else {
        let ph: Vec<String> = (0..skip_types.len())
            .map(|i| format!("?{}", first_param + i))
            .collect();
        format!(" AND n.type NOT IN ({})", ph.join(", "))
    }
}

impl SilvaDB {
    /// Cobertura vectorial actual: cuántos nodos (fuera de `skip_types`)
    /// tienen vector y cuántos no. Es la métrica de aceptación de D3.
    pub async fn embedding_coverage(&self, skip_types: &[String]) -> Result<EmbeddingCoverage> {
        let skip_types = skip_types.to_vec();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // REEMBED-ARCHIVADOS (TL 29-dic): fuera del recuento van los
            // archivados; el mantenimiento purga sus vectores en cada ciclo y
            // contarlos infla la cobertura. COALESCE: un lifecycle_state NULL
            // (el esquema lo prohíbe, NOT NULL DEFAULT 'active') cuenta como
            // activo en vez de perderse con != (logica de tres valores).
            let sql = format!(
                "SELECT COUNT(*), \
                        COALESCE(SUM(CASE WHEN e.node_id IS NOT NULL THEN 1 ELSE 0 END), 0) \
                 FROM nodes n LEFT JOIN node_embeddings e ON e.node_id = n.id \
                 WHERE 1 = 1 AND COALESCE(n.lifecycle_state, '') != 'archived'{}",
                skip_clause(&skip_types, 1)
            );
            let params_ref: Vec<&dyn rusqlite::ToSql> = skip_types
                .iter()
                .map(|t| t as &dyn rusqlite::ToSql)
                .collect();
            let (total, con_vector): (i64, i64) =
                conn.query_row(&sql, params_ref.as_slice(), |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            let total = total.max(0) as usize;
            let con_vector = con_vector.max(0) as usize;
            Ok(EmbeddingCoverage {
                total,
                con_vector,
                sin_vector: total.saturating_sub(con_vector),
            })
        })
    }

    /// Una página de nodos sin vector tras el cursor, en orden de id
    /// estable: (id, contenido, metadata).
    async fn nodes_sin_vector_page(
        &self,
        cursor: Option<&str>,
        skip_types: &[String],
        limit: usize,
    ) -> Result<Vec<(String, String, String)>> {
        let cursor = cursor.unwrap_or("").to_string();
        let skip_types = skip_types.to_vec();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // ?1 = cursor, ?2 = límite, skip_types desde ?3.
            // REEMBED-ARCHIVADOS (TL 29-dic): fuera de la pagina van los
            // archivados sin vector; re-embeberlos es churn (el mantenimiento
            // purga sus vectores en el ciclo siguiente; medido en produccion:
            // 8.528 de 8.829 archivados entraban al barrido en cada arranque).
            // Mismo COALESCE que embedding_coverage para los NULL.
            let sql = format!(
                "SELECT n.id, n.content, n.metadata FROM nodes n \
                 LEFT JOIN node_embeddings e ON e.node_id = n.id \
                 WHERE e.node_id IS NULL AND COALESCE(n.lifecycle_state, '') != 'archived' AND n.id > ?1{} \
                 ORDER BY n.id ASC LIMIT ?2",
                skip_clause(&skip_types, 3)
            );
            let mut stmt = conn.prepare(&sql)?;
            let limit_i = limit as i64;
            let mut all_params: Vec<&dyn rusqlite::ToSql> = vec![&cursor, &limit_i];
            for t in &skip_types {
                all_params.push(t);
            }
            let rows = stmt.query_map(all_params.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    async fn load_checkpoint(&self, modelo: &str) -> Option<Checkpoint> {
        let raw = self.kv_get(REEMBED_CHECKPOINT_KEY).await.ok()??;
        let cp: Checkpoint = serde_json::from_str(&raw).ok()?;
        // Otro modelo u otro barrido ya cerrado: empezar de cero.
        if cp.modelo != modelo || cp.completado {
            None
        } else {
            Some(cp)
        }
    }

    async fn save_checkpoint(&self, cp: &Checkpoint) -> Result<()> {
        self.kv_set(REEMBED_CHECKPOINT_KEY, &serde_json::to_string(cp)?)
            .await
    }
}

/// Barrido por lotes de nodos sin vector con checkpoint tras cada lote.
///
/// `embed_batch` recibe los textos de un lote y devuelve un vector por
/// texto (en producción, `EmbeddingEngine::embed_batch_coalesced_async`;
/// en tests, un falso determinista). Si `embed_batch` falla, la pasada
/// aborta SIN avanzar el checkpoint: la reanudación reintenta ese lote.
/// `max_lotes` acota la pasada (tests de reanudación / presupuestos).
#[allow(clippy::too_many_arguments)]
pub async fn reembed_sin_vector_por_lotes<F, Fut>(
    silva: &SilvaDB,
    modelo: &str,
    modelo_hash: Option<&str>,
    skip_types: &[String],
    batch_size: usize,
    max_lotes: Option<usize>,
    pausa_entre_lotes: std::time::Duration,
    mut embed_batch: F,
) -> Result<ReembedReport>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Vec<f32>>>>,
{
    let batch_size = batch_size.max(1);
    let cobertura_antes = silva.embedding_coverage(skip_types).await?;
    let previo = silva.load_checkpoint(modelo).await;
    let reanudado_desde = previo.as_ref().and_then(|cp| cp.ultimo_id.clone());
    let mut checkpoint = previo.unwrap_or(Checkpoint {
        modelo: modelo.to_string(),
        ultimo_id: None,
        guardados: 0,
        fallidos: 0,
        completado: false,
    });

    let mut guardados = 0usize;
    let mut fallidos = 0usize;
    let mut lotes = 0usize;
    let mut completado = false;

    loop {
        if let Some(max) = max_lotes
            && lotes >= max
        {
            break;
        }
        let page = silva
            .nodes_sin_vector_page(checkpoint.ultimo_id.as_deref(), skip_types, batch_size)
            .await?;
        if page.is_empty() {
            completado = true;
            break;
        }
        lotes += 1;

        // Contenido vacío no se puede embeber: cuenta como fallido y el
        // cursor avanza igual (si no, el barrido se atascaría en él).
        let mut ids: Vec<String> = Vec::new();
        let mut textos: Vec<String> = Vec::new();
        for (id, content, metadata) in &page {
            if content.trim().is_empty() {
                fallidos += 1;
                checkpoint.fallidos += 1;
            } else {
                ids.push(id.clone());
                textos.push(build_contextual_text(metadata, content));
            }
        }

        if !textos.is_empty() {
            // Error de lote = abortar sin avanzar el checkpoint.
            let vectores = embed_batch(textos).await?;
            if vectores.len() != ids.len() {
                bail!(
                    "re-embed: el motor devolvió {} vectores para {} textos",
                    vectores.len(),
                    ids.len()
                );
            }
            for (id, vector) in ids.iter().zip(vectores.iter()) {
                // U-REINDEX-FK: nodo borrado a mitad de lote = skip a
                // debug, ni warn ni fallido (el cursor avanza igual).
                match silva.save_embedding_o_skip_si_borrado(id, vector, modelo, modelo_hash).await {
                    Ok(true) => {
                        guardados += 1;
                        checkpoint.guardados += 1;
                    }
                    Ok(false) => {
                        tracing::debug!("re-embed sin vector: {id} borrado a mitad de lote, skip");
                    }
                    Err(e) => {
                        tracing::warn!("re-embed sin vector: guardar {id} falló: {e}");
                        fallidos += 1;
                        checkpoint.fallidos += 1;
                    }
                }
            }
        }

        checkpoint.ultimo_id = page.last().map(|(id, _, _)| id.clone());
        silva.save_checkpoint(&checkpoint).await?;
        tracing::info!(
            "re-embed sin vector: lote {lotes} hecho (guardados {guardados}, fallidos {fallidos}, cursor {:?})",
            checkpoint.ultimo_id
        );
        if !pausa_entre_lotes.is_zero() {
            tokio::time::sleep(pausa_entre_lotes).await;
        }
    }

    if completado {
        checkpoint.completado = true;
        checkpoint.ultimo_id = None;
        silva.save_checkpoint(&checkpoint).await?;
    }

    let cobertura_despues = silva.embedding_coverage(skip_types).await?;
    Ok(ReembedReport {
        guardados,
        fallidos,
        lotes,
        reanudado_desde,
        completado,
        cobertura_antes,
        cobertura_despues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn db_con_nodos() -> SilvaDB {
        let db = SilvaDB::in_memory().await.unwrap();
        for i in 0..7 {
            db.upsert_node(
                &format!("viejo:{i}"),
                "lesson",
                &format!("recuerdo antiguo número {i} sobre la lechuza que vigila"),
                "{}",
            )
            .await
            .unwrap();
        }
        // Uno ya con vector y uno de tipo excluido: no deben tocarse.
        db.upsert_node("viejo:con-vector", "lesson", "ya tiene vector", "{}")
            .await
            .unwrap();
        db.save_embedding("viejo:con-vector", &[1.0, 0.0], "modelo-test", None)
            .await
            .unwrap();
        db.upsert_node("viejo:excluido", "session_digest", "resumen excluido", "{}")
            .await
            .unwrap();
        db
    }

    fn embed_falso(
        textos_vistos: std::sync::Arc<AtomicUsize>,
    ) -> impl FnMut(Vec<String>) -> std::future::Ready<Result<Vec<Vec<f32>>>> {
        move |textos: Vec<String>| {
            textos_vistos.fetch_add(textos.len(), Ordering::SeqCst);
            std::future::ready(Ok(textos.iter().map(|_| vec![0.5, 0.5]).collect()))
        }
    }

    /// D3 aceptación: cobertura 100 % de la memoria antigua sin vector,
    /// por lotes, sin tocar el que ya tenía vector ni el tipo excluido.
    #[tokio::test(flavor = "multi_thread")]
    async fn d3_cobertura_completa_por_lotes() {
        let db = db_con_nodos().await;
        let skip = vec!["session_digest".to_string()];
        let antes = db.embedding_coverage(&skip).await.unwrap();
        assert_eq!((antes.total, antes.con_vector, antes.sin_vector), (8, 1, 7));

        let vistos = std::sync::Arc::new(AtomicUsize::new(0));
        let report = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            embed_falso(vistos.clone()),
        )
        .await
        .unwrap();

        assert!(report.completado);
        assert_eq!(report.guardados, 7);
        assert_eq!(report.fallidos, 0);
        assert_eq!(report.lotes, 3, "7 nodos en lotes de 3");
        assert_eq!(vistos.load(Ordering::SeqCst), 7);
        assert_eq!(report.cobertura_despues.sin_vector, 0);
        assert_eq!(report.cobertura_despues.porcentaje(), 100.0);
        // El excluido sigue sin vector (fuera de la cobertura por diseño).
        assert!(db.get_node_embedding("viejo:excluido").await.unwrap().is_none());

        // Segunda pasada: nada que hacer, no re-embebe.
        let report2 = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            embed_falso(vistos.clone()),
        )
        .await
        .unwrap();
        assert_eq!(report2.guardados, 0);
        assert_eq!(vistos.load(Ordering::SeqCst), 7);
    }

    /// D3 checkpoint: parar a mitad (max_lotes) y reanudar no re-embebe lo
    /// ya guardado y llega al 100 %.
    #[tokio::test(flavor = "multi_thread")]
    async fn d3_checkpoint_reanuda_sin_repetir() {
        let db = db_con_nodos().await;
        let skip = vec!["session_digest".to_string()];
        let vistos = std::sync::Arc::new(AtomicUsize::new(0));

        let parcial = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            Some(1),
            std::time::Duration::ZERO,
            embed_falso(vistos.clone()),
        )
        .await
        .unwrap();
        assert!(!parcial.completado);
        assert_eq!(parcial.guardados, 3);
        assert_eq!(parcial.cobertura_despues.sin_vector, 4);

        let resto = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            embed_falso(vistos.clone()),
        )
        .await
        .unwrap();
        assert!(resto.completado);
        assert!(resto.reanudado_desde.is_some(), "debe reanudar del checkpoint");
        assert_eq!(resto.guardados, 4);
        assert_eq!(vistos.load(Ordering::SeqCst), 7, "sin re-embeber lo guardado");
        assert_eq!(resto.cobertura_despues.porcentaje(), 100.0);
    }

    /// D3 fallo de lote: el checkpoint no avanza sobre el lote fallido y la
    /// reanudación lo reintenta hasta completar.
    #[tokio::test(flavor = "multi_thread")]
    async fn d3_fallo_de_lote_no_avanza_checkpoint() {
        let db = db_con_nodos().await;
        let skip = vec!["session_digest".to_string()];
        let llamadas = std::sync::Arc::new(AtomicUsize::new(0));
        let llamadas2 = llamadas.clone();
        let resultado = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            move |textos: Vec<String>| {
                let n = llamadas2.fetch_add(1, Ordering::SeqCst);
                std::future::ready(if n == 1 {
                    Err(anyhow::anyhow!("motor caído (simulado)"))
                } else {
                    Ok(textos.iter().map(|_| vec![0.5, 0.5]).collect())
                })
            },
        )
        .await;
        assert!(resultado.is_err(), "el fallo del motor debe propagarse");
        // Solo el primer lote quedó guardado.
        assert_eq!(db.embedding_coverage(&skip).await.unwrap().sin_vector, 4);

        let vistos = std::sync::Arc::new(AtomicUsize::new(0));
        let resto = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            embed_falso(vistos),
        )
        .await
        .unwrap();
        assert!(resto.completado);
        assert_eq!(resto.guardados, 4);
        assert_eq!(resto.cobertura_despues.sin_vector, 0);
    }

    /// REEMBED-ARCHIVADOS (TL 29-dic): los archivados quedan fuera de la pagina
    /// y del recuento. El mantenimiento purga el vector de los archivados en
    /// cada ciclo (maintenance.rs: DELETE FROM node_embeddings WHERE
    /// lifecycle_state = 'archived'), asi que re-embeberlos es churn puro:
    /// en produccion 8.528 de 8.829 archivados entraban al barrido en cada
    /// arranque. lifecycle_state NULL: el esquema es NOT NULL DEFAULT 'active'
    /// (schema.rs), pero COALESCE lo cuenta como activo en vez de perderlo
    /// en silencio (la logica de tres valores de != descartaria las filas NULL).
    #[tokio::test(flavor = "multi_thread")]
    async fn d3_archivados_fuera_de_pagina_y_recuento() {
        let db = db_con_nodos().await;
        let skip = vec!["session_digest".to_string()];
        // Archivar 2 de los 7 sin vector y 1 con vector ya guardado.
        tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.execute(
                "UPDATE nodes SET lifecycle_state = 'archived' WHERE id IN ('viejo:0', 'viejo:1', 'viejo:con-vector')",
                [],
            )
            .unwrap();
        });

        // El recuento excluye los 3 archivados: quedan 5 lesson activos
        // (7 - 2 archivados; con-vector archivado; excluido fuera por tipo).
        let antes = db.embedding_coverage(&skip).await.unwrap();
        assert_eq!((antes.total, antes.con_vector, antes.sin_vector), (5, 0, 5));

        let vistos = std::sync::Arc::new(AtomicUsize::new(0));
        let report = reembed_sin_vector_por_lotes(
            &db,
            "modelo-test",
            None,
            &skip,
            3,
            None,
            std::time::Duration::ZERO,
            embed_falso(vistos.clone()),
        )
        .await
        .unwrap();

        // La pagina solo entrega los 5 activos sin vector: sin churn de archivados.
        assert_eq!(report.guardados, 5);
        assert_eq!(vistos.load(Ordering::SeqCst), 5);
        assert!(report.completado);
        assert_eq!(report.cobertura_despues.sin_vector, 0);
        // Los archivados siguen sin vector (el mantenimiento los purgaria igual).
        for id in ["viejo:0", "viejo:1"] {
            assert!(
                db.get_node_embedding(id).await.unwrap().is_none(),
                "{id} archivado no debe re-embeberse"
            );
        }
    }
}
