//! Ronda6-21: `GET /api/v1/runtime/me` entrega el paquete del puesto
//! (prompt/normas ofrecidos) y va con `Cache-Control: no-store`.
//! Este test fija la cabecera contra el router real: quitarla en
//! `runtime_me_handler` debe ponerlo en rojo (mutacion pedida por el
//! TL; antes ningun test la fijaba y la mutacion sobrevivio).

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

const MASTER: &str = "token-maestro-de-prueba-ronda6-21";

#[tokio::test(flavor = "multi_thread")]
async fn runtime_me_no_se_cachea() {
    let state = support::test_state_custom(
        "runtime-me-cache",
        Some(MASTER.to_string()),
        false,
    )
    .await;
    let app = tylluan_kernel::transport::http::build_router(state);
    // Operador humano: /me responde 200 sin paquete (no ocupa puesto).
    let res = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/runtime/me")
                .header("authorization", format!("Bearer {MASTER}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("router no panica");
    assert_eq!(res.status(), StatusCode::OK, "runtime/me del operador");
    let cache = res
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    assert_eq!(cache.as_deref(), Some("no-store"),
        "runtime/me con paquete ofrecido no cacheable");
}
