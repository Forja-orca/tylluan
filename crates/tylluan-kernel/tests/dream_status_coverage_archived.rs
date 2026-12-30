//! REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada), punto 2: la cobertura de
//! dream_status debe cuadrar con embedding_coverage por construccion (misma
//! funcion) y no debe arrastrar los archivados.
//!
//! Rojo sin el arreglo de api_monitor.rs: la formula vieja dividia por todos
//! los nodos (total_nodes de get_detailed_stats incluye archivados), asi que
//! con 1 activo con vector + 1 archivado sin vector daba 50 %; la nueva da
//! 100 % y coincide con embedding_coverage.

mod support;

use axum::extract::State;
use axum::response::IntoResponse;
use std::sync::Arc;
use tylluan_kernel::transport::http::api_v1::api_monitor::dream_status_handler;
use tylluan_kernel::transport::http::HttpState;

#[tokio::test(flavor = "multi_thread")]
async fn dream_status_coverage_excluye_archivados_y_cuadra_con_embedding_coverage() {
    let state: Arc<HttpState> = support::test_state("reembed2_monitor").await;

    // Activo con vector.
    state
        .silva
        .upsert_node("m:active", "note", "a", "{}")
        .await
        .unwrap();
    state
        .silva
        .save_embedding("m:active", &vec![0.0f32; 1024], "mxbai", Some("sha256:x"))
        .await
        .unwrap();

    // Nodo viejo: acceso de agente con marca de hace 100 dias y transiciones
    // de lifecycle -> archivado (el mantenimiento purga su vector; aqui no lo
    // tiene, como la mayoria de los 8.829 archivados de produccion).
    state
        .silva
        .upsert_node("m:arch", "note", "b", "{}")
        .await
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    state
        .silva
        .record_agent_access("m:arch", now - 100 * 86_400)
        .await
        .unwrap();
    let (_, _, archived, _) = state.silva.apply_lifecycle_transitions().await.unwrap();
    assert_eq!(archived, 1, "m:arch debe quedar archivado");

    // Numero de referencia: la misma funcion que usa el endpoint de re-embed.
    let skip_types = state
        .config
        .try_read()
        .map(|c| c.memory.reindex_skip_types.clone())
        .unwrap_or_default();
    let cov = state.silva.embedding_coverage(&skip_types).await.unwrap();
    assert_eq!(cov.total, 1, "el archivado queda fuera del recuento de cobertura");
    let expected = (100 * cov.con_vector).checked_div(cov.total).unwrap_or(0);

    // Llamada real al handler del dashboard.
    let resp = dream_status_handler(State(state.clone())).await.into_response();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    let got = v["graph"]["embedding_coverage"].as_u64().unwrap_or(u64::MAX);
    assert_eq!(
        got,
        expected as u64,
        "la cobertura del dashboard debe cuadrar con embedding_coverage ({got} vs {expected})"
    );
    assert_eq!(
        got, 100,
        "con 1 activo con vector la cobertura es 100 % (sin el arreglo: 50 % por dividir entre todos los nodos)"
    );
    assert_eq!(
        v["canary_assertions"]["embedding_coverage_ok"].as_bool(),
        Some(true),
        "el canary deja de fallar por los archivados"
    );
}
