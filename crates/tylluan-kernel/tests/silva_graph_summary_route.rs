//! U-SILVA-SUMMARY-RUTA (ronin-2, TL T7381): GET /api/v1/silva/graph/summary
//! debe estar REGISTRADA en api_v1_routes(). El handler silva_graph_summary_handler
//! (U-RT-NODOS pieza 2, api_silva.rs:445) existia sin ruta y la peticion devolvia
//! 404 (hallazgo codex U-RT-E2E v2): sin el registro en routes.rs este test FALLA.
//! Kernel de prueba (support::test_state, dev_mode) — NUNCA el puerto 47004.
//! flavor multi_thread: init_schema (schema.rs) usa block_in_place, que exige
//! runtime multi-threaded (estilo de la casa: runtime_nodes.rs, agent_cards.rs).
mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use tylluan_kernel::transport::http::HttpState;

fn build_app(state: std::sync::Arc<HttpState>) -> axum::Router {
    api_v1_routes().with_state(state)
}

#[tokio::test(flavor = "multi_thread")]
async fn summary_route_registrada_responde_200() {
    let state = support::test_state("silvasum").await;
    let res = build_app(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/silva/graph/summary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "GET /api/v1/silva/graph/summary debe ser 200; 404 = ruta sin registrar (U-SILVA-SUMMARY-RUTA)"
    );
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(v.get("nodes_total").is_some(), "falta nodes_total en el body");
    assert!(v.get("edges_total").is_some(), "falta edges_total en el body");
    assert!(v.get("per_root").is_some(), "falta per_root en el body");
}

#[tokio::test(flavor = "multi_thread")]
async fn silva_graph_hermana_sigue_viva() {
    // Regresion CONTRACT-05: anadir la ruta no puede romper /api/v1/silva/graph.
    let state = support::test_state("silvasum2").await;
    let res = build_app(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/silva/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "/api/v1/silva/graph debe seguir en 200");
}
