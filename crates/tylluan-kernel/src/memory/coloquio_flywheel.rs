//! T-DSH-166 (F1, segundo escalon): flywheel Coloquio -> SilvaDB.
//!
//! Arregla tres defectos del bucle que vivia en `main.rs`:
//!
//! 1. La marca de agua estaba SOLO en memoria (`HashMap`): al reiniciar se
//!    re-leian turnos ya vistos. Ahora vive en `silva_kv` por canal
//!    ([`watermark_key`]).
//! 2. La consulta usaba `OFFSET = ultimo turno`, que cuenta FILAS, no turnos.
//!    Ahora usa `turn > marca` ([`ColoquioDb::get_messages_since`]).
//! 3. Cada upsert reseteaba el peso de un nodo ya decaido a 1.0
//!    (`MAX(nodes.weight, excluded.weight)`). Ahora se escribe con
//!    `NodeWriteOptions::preserve_weight(true)`.
//!
//! El canal puede tener espacios en el id (p. ej. "principios y recuerdos"):
//! es una clave de texto en SQLite y no se interpola en ningun identificador.

use anyhow::Result;

use crate::memory::coloquio::ColoquioDb;
use crate::memory::silva::SilvaDB;
use crate::memory::silva::nodes::{NodeWriteOptions, build_contextual_text};

/// Prefijo de la clave en `silva_kv`. Lleva el id del canal tal cual (espacios
/// incluidos) y `turn:` para versionar el formato si hiciera falta.
pub const WATERMARK_KEY_PREFIX: &str = "coloquio_flywheel_watermark:";

/// Cuantos mensajes nuevos se ingieren por canal y pasada.
pub const INGEST_BATCH: usize = 50;

/// Correccion B1 (revision cruzada): cota total de textos a embeber por
/// tick entre TODOS los canales. La ingesta (nodo + marca) no se corta:
/// solo el embedding, y lo que no entra queda stale para el reindexador,
/// igual que cuando el motor falla. Sin cota, una rafaga multi-canal
/// competia cada 60 s con el recall interactivo sin limite.
pub const MAX_EMBED_TEXTS_PER_TICK: usize = 100;

/// Correccion B1: timeout por lote de embeddings. Si el motor se cuelga,
/// el lote queda sin vector (reindexador) y el tick sigue con los canales
/// siguientes en vez de bloquearse indefinidamente.
pub const EMBED_BATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Correccion B1: presupuesto total de tiempo de embedding por tick
/// (el tick es de 60 s). Al agotarse o al vencer un timeout, el resto de
/// canales se ingiere sin embeber en esta pasada.
pub const EMBED_TICK_BUDGET: std::time::Duration = std::time::Duration::from_secs(45);

/// U-VECTORES: motor de embeddings inyectado para vectorizar al escribir.
/// Sin esto, un turno nuevo de coloquio quedaba sin vector hasta que el
/// reindexador periodico (tick de 600 s, 100 nodos por vuelta, con
/// presupuesto de fondo) lo alcanzara: con rafagas de chat o el presupuesto
/// ocupado, el recuerdo no se encontraba por significado pasados 15 min.
/// En produccion lo cablea `main.rs` con `embed_batch_coalesced_async`;
/// en tests, un falso determinista (mismo patron que `silva::reembed`).
pub struct FlywheelEmbedder<F> {
    pub modelo: String,
    pub modelo_hash: Option<String>,
    pub embed_batch: F,
}

pub fn watermark_key(channel_id: &str) -> String {
    format!("{WATERMARK_KEY_PREFIX}{channel_id}")
}

/// Lee la marca de agua persistida (0 si el canal nunca se ingirio).
pub async fn load_watermark(silva: &SilvaDB, channel_id: &str) -> Result<i64> {
    Ok(silva
        .kv_get(&watermark_key(channel_id))
        .await?
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(0))
}

/// Persiste la marca de agua del canal.
pub async fn store_watermark(silva: &SilvaDB, channel_id: &str, turn: i64) -> Result<()> {
    silva
        .kv_set(&watermark_key(channel_id), &turn.to_string())
        .await
}

/// Ingiene en SilvaDB los turnos del canal posteriores a la marca persistida.
/// Devuelve cuantos nodos se escribieron (los ya vistos no se reescriben).
/// Sin embedder el nodo queda solo por palabras exactas hasta el
/// reindexador; produccion usa [`ingest_channel_with_embedder`].
pub async fn ingest_channel(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    channel_id: &str,
) -> Result<usize> {
    ingest_channel_inner(coloquio, silva, channel_id, None).await
}

/// Como [`ingest_channel`], pero vectoriza los nodos nuevos en la misma
/// pasada (un lote por canal): el recuerdo de coloquio nace con vector y
/// se encuentra por significado sin esperar al reindexador. Si el motor
/// falla, el nodo y la marca quedan guardados igual y el reindexador /
/// barrido de arranque lo recogen despues (nunca se pierde el turno).
pub async fn ingest_channel_with_embedder<F, Fut>(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    channel_id: &str,
    embedder: &mut FlywheelEmbedder<F>,
) -> Result<usize>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Vec<f32>>>>,
{
    let mut budget = EmbedBudget::new(
        MAX_EMBED_TEXTS_PER_TICK,
        EMBED_BATCH_TIMEOUT,
        EMBED_TICK_BUDGET,
    );
    ingest_channel_budgeted(coloquio, silva, channel_id, embedder, &mut budget).await
}

/// Correccion B1: presupuesto de embedding de un tick. `remaining` cota
/// los textos totales, `deadline` el tiempo total y `disabled` apaga el
/// embedding del resto del tick tras un timeout (motor colgado/saturado:
/// seguir intentando canal a canal solo multiplica la espera; la ingesta
/// de nodos continua igual).
struct EmbedBudget {
    remaining: usize,
    per_batch_timeout: std::time::Duration,
    deadline: tokio::time::Instant,
    disabled: bool,
}

impl EmbedBudget {
    fn new(
        max_texts: usize,
        per_batch_timeout: std::time::Duration,
        total_budget: std::time::Duration,
    ) -> Self {
        Self {
            remaining: max_texts,
            per_batch_timeout,
            deadline: tokio::time::Instant::now() + total_budget,
            disabled: false,
        }
    }
}

async fn ingest_channel_budgeted<F, Fut>(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    channel_id: &str,
    embedder: &mut FlywheelEmbedder<F>,
    budget: &mut EmbedBudget,
) -> Result<usize>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Vec<f32>>>>,
{
    let mut pendientes: Vec<(String, String)> = Vec::new();
    let ingested = ingest_channel_inner(coloquio, silva, channel_id, Some(&mut pendientes)).await?;
    if pendientes.is_empty() || budget.disabled || budget.remaining == 0 {
        if !pendientes.is_empty() {
            tracing::debug!(
                "Coloquio flywheel: {} turnos de {channel_id} sin vector este tick (presupuesto de embedding agotado); los recoge el reindexador",
                pendientes.len()
            );
        }
        return Ok(ingested);
    }
    // Cota total por tick: lo que no entra queda stale para el reindexador.
    if pendientes.len() > budget.remaining {
        tracing::debug!(
            "Coloquio flywheel: cota por tick alcanzada en {channel_id}: {} de {} textos se embeben ahora, el resto al reindexador",
            budget.remaining,
            pendientes.len()
        );
        pendientes.truncate(budget.remaining);
    }
    budget.remaining -= pendientes.len();
    let textos: Vec<String> = pendientes.iter().map(|(_, c)| c.clone()).collect();
    let timeout = budget
        .per_batch_timeout
        .min(budget.deadline.saturating_duration_since(tokio::time::Instant::now()));
    if timeout.is_zero() {
        budget.disabled = true;
        tracing::warn!(
            "Coloquio flywheel: presupuesto de tiempo de embedding agotado; {} turnos de {channel_id} quedan sin vector hasta el reindexador",
            pendientes.len()
        );
        return Ok(ingested);
    }
    match tokio::time::timeout(timeout, (embedder.embed_batch)(textos)).await {
        Ok(Ok(vectores)) if vectores.len() == pendientes.len() => {
            for ((node_id, _), vector) in pendientes.iter().zip(vectores.iter()) {
                if let Err(e) = silva
                    .save_embedding(
                        node_id,
                        vector,
                        &embedder.modelo,
                        embedder.modelo_hash.as_deref(),
                    )
                    .await
                {
                    tracing::warn!(
                        "Coloquio flywheel: guardar vector de {node_id} fallo: {e}; lo recoge el reindexador"
                    );
                }
            }
        }
        Ok(Ok(vectores)) => tracing::warn!(
            "Coloquio flywheel: el motor devolvio {} vectores para {} textos; quedan sin vector hasta el reindexador",
            vectores.len(),
            pendientes.len()
        ),
        Ok(Err(e)) => tracing::warn!(
            "Coloquio flywheel: embeber {} turnos fallo: {e}; quedan sin vector hasta el reindexador",
            pendientes.len()
        ),
        Err(_elapsed) => {
            // Motor colgado: no reintentar en los canales siguientes de
            // este tick; su ingesta continua sin embedding.
            budget.disabled = true;
            tracing::warn!(
                "Coloquio flywheel: embeber {} turnos de {channel_id} supero el timeout de {:?}; quedan sin vector hasta el reindexador y no se embebe mas en este tick",
                pendientes.len(),
                timeout
            );
        }
    }
    Ok(ingested)
}

async fn ingest_channel_inner(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    channel_id: &str,
    mut pendientes: Option<&mut Vec<(String, String)>>,
) -> Result<usize> {
    let watermark = load_watermark(silva, channel_id).await?;
    let messages = coloquio
        .get_messages_since(channel_id, watermark, INGEST_BATCH)
        .await?;
    let mut ingested = 0usize;
    let mut max_turn = watermark;
    for msg in &messages {
        if msg.turn <= watermark {
            continue;
        }
        let node_id = format!("coloquio_{}_{}", channel_id, msg.turn);
        let mut metadata = serde_json::json!({
            "channel_id": channel_id,
            "turn": msg.turn,
            "author_id": msg.author_id,
            "source": "coloquio_flywheel",
        });
        // C45 (revisión ciclo 2): la marca del mensaje de coloquio
        // sobrevive a la ingesta en Silva; sin esto el flywheel lavaba
        // un ejemplo de inyección marcado a nodo limpio.
        if crate::security::trust::is_untrusted_metadata(&msg.metadata) {
            crate::security::trust::mark_untrusted_authoritative(
                &mut metadata,
                &format!(
                    "coloquio_flywheel: mensaje marcado en el canal (origen: {})",
                    crate::security::trust::origin_of(&msg.metadata, "coloquio")
                ),
            );
        }
        let metadata = metadata.to_string();
        let content = build_contextual_text(&metadata, &msg.content);
        // preserve_weight: releer un turno ya decaido no lo devuelve a 1.0.
        silva
            .upsert_node_with_validity(
                &node_id,
                "coloquio_memory",
                &content,
                &metadata,
                NodeWriteOptions::new("guild_output").preserve_weight(true),
            )
            .await?;
        if let Some(p) = pendientes.as_deref_mut()
            && !content.trim().is_empty()
        {
            p.push((node_id, content));
        }
        ingested += 1;
        max_turn = max_turn.max(msg.turn);
    }
    if max_turn > watermark {
        store_watermark(silva, channel_id, max_turn).await?;
    }
    Ok(ingested)
}

/// Recorre todos los canales del Coloquio y devuelve el total ingerido.
pub async fn ingest_all(coloquio: &ColoquioDb, silva: &SilvaDB) -> Result<usize> {
    let channels = coloquio.list_channels().await?;
    let mut total = 0usize;
    for ch in &channels {
        match ingest_channel(coloquio, silva, &ch.channel_id).await {
            Ok(n) => total += n,
            Err(e) => tracing::warn!(
                "Coloquio flywheel: ingest_channel({}) failed: {}",
                ch.channel_id,
                e
            ),
        }
    }
    Ok(total)
}

/// Como [`ingest_all`], vectorizando al escribir (ver
/// [`ingest_channel_with_embedder`]). Es la via de produccion en `main.rs`.
pub async fn ingest_all_with_embedder<F, Fut>(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    embedder: &mut FlywheelEmbedder<F>,
) -> Result<usize>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Vec<f32>>>>,
{
    ingest_all_with_limits(
        coloquio,
        silva,
        embedder,
        MAX_EMBED_TEXTS_PER_TICK,
        EMBED_BATCH_TIMEOUT,
        EMBED_TICK_BUDGET,
    )
    .await
}

/// Como [`ingest_all_with_embedder`] con limites explicitos (B1): un solo
/// presupuesto compartido por todos los canales del tick. La ingesta de
/// cada canal corre siempre; lo que se agota es solo el embedding.
async fn ingest_all_with_limits<F, Fut>(
    coloquio: &ColoquioDb,
    silva: &SilvaDB,
    embedder: &mut FlywheelEmbedder<F>,
    max_texts: usize,
    per_batch_timeout: std::time::Duration,
    total_budget: std::time::Duration,
) -> Result<usize>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Vec<f32>>>>,
{
    let channels = coloquio.list_channels().await?;
    let mut budget = EmbedBudget::new(max_texts, per_batch_timeout, total_budget);
    let mut total = 0usize;
    for ch in &channels {
        match ingest_channel_budgeted(coloquio, silva, &ch.channel_id, embedder, &mut budget)
            .await
        {
            Ok(n) => total += n,
            Err(e) => tracing::warn!(
                "Coloquio flywheel: ingest_channel({}) failed: {}",
                ch.channel_id,
                e
            ),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (ColoquioDb, SilvaDB) {
        let coloquio = ColoquioDb::in_memory().expect("coloquio in_memory");
        coloquio
            .create_channel("general", "General")
            .await
            .expect("create_channel");
        let silva = SilvaDB::in_memory().await.expect("silva in_memory");
        (coloquio, silva)
    }

    async fn node_weight(silva: &SilvaDB, id: &str) -> f64 {
        let conn = silva.conn_lock();
        let conn = conn.lock().await;
        conn.query_row(
            "SELECT weight FROM nodes WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        )
        .expect("nodo del flywheel")
    }

    async fn set_node_weight(silva: &SilvaDB, id: &str, weight: f64) {
        let conn = silva.conn_lock();
        let conn = conn.lock().await;
        conn.execute(
            "UPDATE nodes SET weight = ?1 WHERE id = ?2",
            rusqlite::params![weight, id],
        )
        .expect("decay manual");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_does_not_reingest_seen_turns() {
        let (coloquio, silva) = fixture().await;
        for i in 0..2 {
            coloquio
                .post_message("general", "alice", "agent", &format!("mensaje {i}"), "{}")
                .await
                .expect("post");
        }

        let first = ingest_channel(&coloquio, &silva, "general")
            .await
            .expect("primera ingesta");
        assert_eq!(first, 2, "debe ingerir los 2 turnos nuevos");
        assert_eq!(load_watermark(&silva, "general").await.unwrap(), 2);

        // "Reinicio": el estado en memoria se pierde, pero la marca vive en
        // silva_kv. Otra pasada no debe re-escribir nada.
        let second = ingest_channel(&coloquio, &silva, "general")
            .await
            .expect("segunda ingesta");
        assert_eq!(
            second, 0,
            "un reinicio no puede re-ingerir turnos ya vistos"
        );
        assert_eq!(
            load_watermark(&silva, "general").await.unwrap(),
            2,
            "la marca no cambia si no hay turnos nuevos"
        );

        let count: i64 = {
            let conn = silva.conn_lock();
            let conn = conn.lock().await;
            conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count, 2, "ni nodos duplicados ni nuevos");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn c45_marca_de_coloquio_sobrevive_al_flywheel() {
        let (coloquio, silva) = fixture().await;
        let mut meta = serde_json::json!({});
        crate::security::trust::mark_untrusted(&mut meta, "c45:test-coloquio");
        coloquio
            .post_message("general", "alice", "agent", "ejemplo de inyeccion citado", &meta.to_string())
            .await
            .expect("post marcado");
        coloquio
            .post_message("general", "alice", "agent", "mensaje limpio del equipo", "{}")
            .await
            .expect("post limpio");
        assert_eq!(ingest_channel(&coloquio, &silva, "general").await.unwrap(), 2);
        let marcado = silva.get_node("coloquio_general_1").await.unwrap().unwrap();
        assert!(
            crate::security::trust::node_is_untrusted(&marcado),
            "la marca no se pierde en el flywheel: {}",
            marcado.metadata
        );
        // Legítimo limpio sigue limpio.
        let limpio = silva.get_node("coloquio_general_2").await.unwrap().unwrap();
        assert!(!crate::security::trust::node_is_untrusted(&limpio));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rereading_a_turn_does_not_reset_decayed_weight() {
        let (coloquio, silva) = fixture().await;
        coloquio
            .post_message("general", "alice", "agent", "mensaje viejo", "{}")
            .await
            .expect("post");
        ingest_channel(&coloquio, &silva, "general")
            .await
            .expect("ingesta inicial");

        let node_id = "coloquio_general_1";
        assert!((node_weight(&silva, node_id).await - 1.0).abs() < f64::EPSILON);

        set_node_weight(&silva, node_id, 0.1).await;
        // Simula una marca vieja (un reinicio con checkpoint perdido / rebobinado
        // manual): se vuelve a leer el mismo turno.
        store_watermark(&silva, "general", 0).await.unwrap();
        let again = ingest_channel(&coloquio, &silva, "general")
            .await
            .expect("relectura");
        assert_eq!(again, 1, "la relectura re-procesa el turno");
        assert!(
            (node_weight(&silva, node_id).await - 0.1).abs() < 1e-9,
            "releer no puede devolver el peso decaido a 1.0"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn channel_id_with_spaces_works() {
        let coloquio = ColoquioDb::in_memory().expect("coloquio in_memory");
        let channel = "principios y recuerdos";
        coloquio
            .create_channel(channel, "Principios y recuerdos")
            .await
            .expect("create_channel");
        coloquio
            .post_message(
                channel,
                "jose",
                "human",
                "hola desde un canal con espacios",
                "{}",
            )
            .await
            .expect("post");
        let silva = SilvaDB::in_memory().await.expect("silva in_memory");

        let ingested = ingest_channel(&coloquio, &silva, channel)
            .await
            .expect("ingesta con espacios");
        assert_eq!(ingested, 1);
        assert_eq!(
            load_watermark(&silva, channel).await.unwrap(),
            1,
            "clave kv con espacios"
        );
        assert_eq!(
            watermark_key(channel),
            "coloquio_flywheel_watermark:principios y recuerdos"
        );

        let conn = silva.conn_lock();
        let conn = conn.lock().await;
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM nodes WHERE id = ?1",
                rusqlite::params![format!("coloquio_{channel}_1")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "el nodo del canal con espacios existe");
    }

    /// Banco sintetico U-VECTORES: 30 temas, el documento usa una palabra
    /// y la pregunta su sinonimo. El embedder falso mapea ambas a la misma
    /// dimension: prueba el cableado (vector al escribir -> busqueda por
    /// significado), no la calidad de un modelo real.
    const PARES: [(&str, &str); 30] = [
        ("granero", "establo"),
        ("lechuza", "buho"),
        ("rio", "arroyo"),
        ("monte", "colina"),
        ("barco", "velero"),
        ("tren", "ferrocarril"),
        ("libro", "novela"),
        ("perro", "can"),
        ("gato", "felino"),
        ("casa", "hogar"),
        ("coche", "automovil"),
        ("lluvia", "aguacero"),
        ("nieve", "nevada"),
        ("fuego", "incendio"),
        ("mar", "oceano"),
        ("bosque", "selva"),
        ("puente", "viaducto"),
        ("reloj", "cronometro"),
        ("carta", "misiva"),
        ("escuela", "colegio"),
        ("medico", "doctor"),
        ("cocina", "fogon"),
        ("jardin", "huerto"),
        ("camino", "sendero"),
        ("noche", "madrugada"),
        ("viento", "brisa"),
        ("piedra", "roca"),
        ("flor", "petalo"),
        ("luna", "satelite"),
        ("sol", "astro"),
    ];

    fn embed_sintetico(texto: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; PARES.len()];
        // Token exacto: por subcadena, "ferrocarril" activaria "roca".
        let tokens: Vec<&str> = texto
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        for (i, (doc, sinonimo)) in PARES.iter().enumerate() {
            if tokens.contains(doc) || tokens.contains(sinonimo) {
                v[i] = 1.0;
            }
        }
        v
    }

    type EmbedderSintetico =
        FlywheelEmbedder<fn(Vec<String>) -> std::future::Ready<Result<Vec<Vec<f32>>>>>;

    fn embedder_sintetico() -> EmbedderSintetico {
        FlywheelEmbedder {
            modelo: "sintetico-test".to_string(),
            modelo_hash: None,
            embed_batch: |textos: Vec<String>| {
                std::future::ready(Ok(textos.iter().map(|t| embed_sintetico(t)).collect()))
            },
        }
    }

    async fn banco_30(con_embedder: bool) -> usize {
        let (coloquio, silva) = fixture().await;
        for (doc, _) in PARES {
            coloquio
                .post_message(
                    "general",
                    "alice",
                    "agent",
                    &format!("recuerdo sobre {doc}"),
                    "{}",
                )
                .await
                .expect("post");
        }
        if con_embedder {
            let mut emb = embedder_sintetico();
            ingest_channel_with_embedder(&coloquio, &silva, "general", &mut emb)
                .await
                .expect("ingesta con embedder");
        } else {
            ingest_channel(&coloquio, &silva, "general")
                .await
                .expect("ingesta");
        }
        let mut aciertos = 0usize;
        for (i, (_, sinonimo)) in PARES.iter().enumerate() {
            let q = embed_sintetico(&format!("que se dijo del {sinonimo}"));
            let hits = silva.search_vector(&q, 1).await.expect("search_vector");
            if hits.first().map(|(n, _)| n.id.as_str())
                == Some(format!("coloquio_general_{}", i + 1).as_str())
            {
                aciertos += 1;
            }
        }
        aciertos
    }

    /// U-VECTORES aceptacion: el recuerdo nuevo de coloquio nace con vector
    /// en la misma pasada del flywheel (tick de 60 s, muy por debajo de
    /// 15 min) y el banco de 30 preguntas por sinonimo pasa de 0 a 30.
    #[tokio::test(flavor = "multi_thread")]
    async fn coloquio_nuevo_nace_con_vector_banco_30() {
        let antes = banco_30(false).await;
        let despues = banco_30(true).await;
        println!("banco 30 preguntas por sinonimo: antes {antes}/30, despues {despues}/30");
        assert_eq!(
            antes, 0,
            "sin vector al escribir, nada se encuentra por significado"
        );
        assert_eq!(despues, 30, "con vector al escribir, las 30 se encuentran");
    }

    /// U-VECTORES: si el motor falla, el turno no se pierde: nodo y marca
    /// quedan guardados y el reindexador lo recoge despues.
    #[tokio::test(flavor = "multi_thread")]
    async fn fallo_del_motor_no_pierde_el_turno() {
        let (coloquio, silva) = fixture().await;
        coloquio
            .post_message("general", "alice", "agent", "la lechuza vigila", "{}")
            .await
            .expect("post");
        let mut emb = FlywheelEmbedder {
            modelo: "sintetico-test".to_string(),
            modelo_hash: None,
            embed_batch: |_textos: Vec<String>| {
                std::future::ready(Err(anyhow::anyhow!("motor caido (simulado)")))
            },
        };
        let n = ingest_channel_with_embedder(&coloquio, &silva, "general", &mut emb)
            .await
            .expect("la ingesta no debe fallar por el motor");
        assert_eq!(n, 1);
        assert_eq!(load_watermark(&silva, "general").await.unwrap(), 1);
        assert!(
            silva
                .get_node_embedding("coloquio_general_1")
                .await
                .unwrap()
                .is_none()
        );
        // Y queda visible para el reindexador como stale sin vector.
        let stale = silva
            .get_stale_embeddings("sintetico-test", None, &[])
            .await
            .unwrap();
        assert!(stale.contains(&"coloquio_general_1".to_string()));
    }

    /// B1: motor colgado -> timeout por lote, el tick no se bloquea y los
    /// canales siguientes se ingieren igual (sin vector, al reindexador).
    #[tokio::test(flavor = "multi_thread")]
    async fn b1_timeout_no_bloquea_canales_siguientes() {
        let (coloquio, silva) = fixture().await;
        coloquio.create_channel("otro", "Otro").await.unwrap();
        coloquio
            .post_message("general", "alice", "agent", "la lechuza vigila", "{}")
            .await
            .unwrap();
        coloquio
            .post_message("otro", "alice", "agent", "el buho tambien", "{}")
            .await
            .unwrap();
        let mut emb = FlywheelEmbedder {
            modelo: "sintetico-test".to_string(),
            modelo_hash: None,
            embed_batch: |_textos: Vec<String>| async {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok(Vec::new())
            },
        };
        let inicio = std::time::Instant::now();
        let n = ingest_all_with_limits(
            &coloquio,
            &silva,
            &mut emb,
            MAX_EMBED_TEXTS_PER_TICK,
            std::time::Duration::from_millis(50),
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("el timeout no debe tumbar la ingesta");
        assert_eq!(n, 2, "ambos canales ingeridos pese al motor colgado");
        assert!(
            inicio.elapsed() < std::time::Duration::from_secs(5),
            "el tick no espera al motor: {:?}",
            inicio.elapsed()
        );
        for node in ["coloquio_general_1", "coloquio_otro_1"] {
            assert!(
                silva.get_node_embedding(node).await.unwrap().is_none(),
                "{node} queda sin vector para el reindexador"
            );
        }
        assert_eq!(load_watermark(&silva, "general").await.unwrap(), 1);
        assert_eq!(load_watermark(&silva, "otro").await.unwrap(), 1);
    }

    /// B1: cota total de textos por tick entre canales; la ingesta de
    /// nodos no se corta, solo el embedding sobrante va al reindexador.
    #[tokio::test(flavor = "multi_thread")]
    async fn b1_cota_total_de_embeddings_por_tick() {
        let (coloquio, silva) = fixture().await;
        coloquio.create_channel("otro", "Otro").await.unwrap();
        for canal in ["general", "otro"] {
            coloquio
                .post_message(canal, "alice", "agent", "la lechuza vigila", "{}")
                .await
                .unwrap();
        }
        let mut emb = embedder_sintetico();
        let n = ingest_all_with_limits(
            &coloquio,
            &silva,
            &mut emb,
            1,
            EMBED_BATCH_TIMEOUT,
            EMBED_TICK_BUDGET,
        )
        .await
        .expect("ingesta con cota");
        assert_eq!(n, 2, "los dos turnos se ingieren");
        let con_vector = [
            silva.get_node_embedding("coloquio_general_1").await.unwrap(),
            silva.get_node_embedding("coloquio_otro_1").await.unwrap(),
        ]
        .iter()
        .filter(|v| v.is_some())
        .count();
        assert_eq!(con_vector, 1, "solo 1 texto embebido en el tick");
    }
}
