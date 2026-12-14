//! U-RT-NODOS (T7439): `GET /api/v1/silva/node/{id}` — la ruta que el E2E v4
//! de codex encontro muerta (22/23): el handler `silva_node_detail_handler`
//! existia en api_silva.rs pero NUNCA se registro en routes.rs, asi que el GET
//! devolvia 404 de router (no de negocio). Este fichero afirma el ciclo real:
//! POST /silva/node -> GET /silva/node/{id} 200 con detalle; id desconocido ->
//! 404 de negocio ("nodo no encontrado").

mod support;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use tower::ServiceExt;

async fn post_node(app: &axum::Router, content: &str, node_type: &str) -> (StatusCode, serde_json::Value) {
    let payload = serde_json::json!({
        "content": content,
        "node_type": node_type,
        "metadata": serde_json::json!({ "agent_id": "rt-nodos-test" }).to_string(),
    });
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/v1/silva/node")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    req.extensions_mut().insert(support::loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test(flavor = "multi_thread")]
async fn get_silva_node_id_devuelve_detalle_del_nodo_creado() {
    let state = support::test_state("rt-nodos").await;
    let app = support::build_test_app(state);

    let marker = format!("rt-nodos-{}", std::process::id());
    let (status, created) = post_node(&app, &format!("contenido de prueba {marker}"), "document").await;
    assert_eq!(status, StatusCode::CREATED, "el POST de creacion debe funcionar: {created}");
    assert_eq!(created["ok"], true, "{created}");
    let node_id = created["id"].as_str().expect("POST devuelve id").to_string();

    let mut req = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/silva/node/{node_id}"))
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(support::loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "U-RT-NODOS: el GET de detalle debe estar registrado (antes: 404 de router)"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let detail: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(detail["id"], node_id.as_str(), "{detail}");
    assert_eq!(detail["kind"], "document", "{detail}");
    assert!(!detail["label"].as_str().unwrap_or_default().is_empty(), "label generado: {detail}");
    assert!(
        detail["content"].as_str().unwrap_or_default().contains(&marker),
        "content presente: {detail}"
    );
    assert!(
        detail["edges_count"].is_i64() || detail["edges_count"].is_u64(),
        "edges_count numerico: {detail}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn get_silva_node_id_desconocido_da_404_de_negocio() {
    let state = support::test_state("rt-nodos-404").await;
    let app = support::build_test_app(state);

    let mut req = Request::builder()
        .method("GET")
        .uri("/api/v1/silva/node/document__0000000000000000000000000000000")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(support::loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let body = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        body.contains("nodo no encontrado"),
        "404 de NEGOCIO (json con error), no el 404 vacio del router: {body}"
    );
}
