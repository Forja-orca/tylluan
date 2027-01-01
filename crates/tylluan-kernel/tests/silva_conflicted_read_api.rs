//! T1253 — `GET /api/v1/silva/conflicted?limit=N`, de clase OPERADOR: nodos
//! con `conflicted = 1` (`{nodes, total_conflicted, limit}`; excerpt ≤300
//! chars saneados). Gate sobre el router de PRODUCCIÓN.

mod support;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use tower::ServiceExt;

use tylluan_kernel::transport::http::build_router;

const MASTER: &str = "master-test-token";

// ── Helpers ─────────────────────────────────────────────────────────────────

async fn get_json(app: &axum::Router, uri: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET {uri}");
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).expect("valid JSON body")
}

// ── /api/v1/silva/conflicted ────────────────────────────────────────────────

/// Mismo gate de operador que la vista de sombra.
#[tokio::test(flavor = "multi_thread")]
async fn conflicted_requires_operator_master_token() {
    let state = support::test_state_custom(
        "t1253_conflicted_auth",
        Some(MASTER.to_string()),
        false,
    )
    .await;
    let jwt = state.oauth.sign_jwt("t1253-conflicted", 60);
    let app = build_router(state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/silva/conflicted")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/silva/conflicted")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/silva/conflicted")
                .header(header::AUTHORIZATION, format!("Bearer {MASTER}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// Límite duro, total real y excerpt acotado a 300 chars saneados; los nodos
/// NO marcados como conflicted no aparecen.
#[tokio::test(flavor = "multi_thread")]
async fn conflicted_limit_and_excerpt_cap() {
    let state = support::test_state("t1253_conflicted_shape").await;
    state
        .silva
        .upsert_node("t1253_long", "fact", &"x".repeat(500), "{}")
        .await
        .unwrap();
    state.silva.mark_conflicted("t1253_long", true).await.unwrap();
    state
        .silva
        .upsert_node("t1253_short_a", "fact", "alpha", "{}")
        .await
        .unwrap();
    state
        .silva
        .mark_conflicted("t1253_short_a", true)
        .await
        .unwrap();
    state
        .silva
        .upsert_node("t1253_short_b", "fact", "beta", "{}")
        .await
        .unwrap();
    state
        .silva
        .mark_conflicted("t1253_short_b", true)
        .await
        .unwrap();
    state
        .silva
        .upsert_node("t1253_clean", "fact", "clean node", "{}")
        .await
        .unwrap();
    let app = support::build_test_app(state);

    let v = get_json(&app, "/api/v1/silva/conflicted?limit=3").await;
    assert_eq!(v["limit"], 3);
    assert_eq!(v["total_conflicted"], 3, "only conflicted=1 nodes count");
    let nodes = v["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert!(
        nodes.iter().all(|n| n["id"] != "t1253_clean"),
        "a non-conflicted node must never appear"
    );
    let long = nodes
        .iter()
        .find(|n| n["id"] == "t1253_long")
        .expect("long node in the window");
    let excerpt = long["content_excerpt"].as_str().unwrap();
    assert_eq!(
        excerpt.chars().count(),
        300,
        "excerpt capped at 300 Unicode chars"
    );

    let v = get_json(&app, "/api/v1/silva/conflicted?limit=2").await;
    assert_eq!(v["limit"], 2);
    assert_eq!(v["nodes"].as_array().unwrap().len(), 2, "limit respected");
    assert_eq!(v["total_conflicted"], 3, "total independent of the limit");

    let v = get_json(&app, "/api/v1/silva/conflicted").await;
    assert_eq!(v["limit"], 50, "default limit");
    let v = get_json(&app, "/api/v1/silva/conflicted?limit=9999").await;
    assert_eq!(v["limit"], 200, "hard cap at 200");
}

/// T1277-B1: los caracteres Unicode de FORMATO (Cf — zero-width, bidi
/// overrides, BOM) NO sobreviven en el excerpt: pueden ocultar o reordenar
/// texto en el panel de operador. Los de control (Cc) siguen siendo espacio.
#[tokio::test(flavor = "multi_thread")]
async fn conflicted_excerpt_strips_format_chars() {
    let state = support::test_state("t1277_cf_strip").await;
    state
        .silva
        .upsert_node(
            "t1277_bidi",
            "fact",
            "pago\u{202E}GNP.exe\u{202C} ok\u{200B}fin\u{FEFF}",
            "{}",
        )
        .await
        .unwrap();
    state
        .silva
        .mark_conflicted("t1277_bidi", true)
        .await
        .unwrap();
    let app = support::build_test_app(state);

    let v = get_json(&app, "/api/v1/silva/conflicted?limit=50").await;
    let nodes = v["nodes"].as_array().unwrap();
    let node = nodes
        .iter()
        .find(|n| n["id"] == "t1277_bidi")
        .expect("bidi node present");
    let excerpt = node["content_excerpt"].as_str().unwrap();
    for bad in ['\u{202E}', '\u{202C}', '\u{200B}', '\u{FEFF}'] {
        assert!(
            !excerpt.contains(bad),
            "Cf {bad:?} must be stripped: {excerpt:?}"
        );
    }
    assert_eq!(excerpt, "pagoGNP.exe okfin", "Cf removed, visible text intact");
}
