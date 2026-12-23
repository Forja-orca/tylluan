//! U-JOBS-LISTA-FABRICA: `GET /api/v1/jobs` lista filas reales de
//! `tylluan_jobs`, no una lista fabricada en el handler.
//!
//! Los tests de unidad preexistentes prueban `JobQueue::list_jobs` y la
//! conversion a `BackgroundJobListItem`, pero ninguno llamaba al handler:
//! volver a hardcodear la respuesta de `background_jobs_list_handler`
//! no ponia ningun test en rojo. Este test recorre la ruta real
//! (`api_v1_routes`) con el harness compartido: cola vacia -> lista
//! vacia; job insertado en la cola del estado -> ese job, y solo ese.

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn get_jobs(
    state: std::sync::Arc<tylluan_kernel::transport::http::HttpState>,
) -> serde_json::Value {
    let app = support::build_test_app(state);
    let res = app
        .oneshot(Request::get("/api/v1/jobs").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_list_is_empty_then_returns_the_inserted_job() {
    let state = support::test_state("ujobs").await;

    // Cola vacia -> lista vacia. Una respuesta hardcodeada fallaria aqui.
    let empty = get_jobs(state.clone()).await;
    assert_eq!(empty["total"], 0, "cola vacia debe dar total 0: {empty}");
    assert_eq!(
        empty["jobs"],
        serde_json::json!([]),
        "cola vacia debe dar []: {empty}"
    );

    // Job insertado en tylluan_jobs -> ese job, y solo ese.
    let job_id = state
        .jobs
        .enqueue(
            "u_jobs_lista_fabrica_probe",
            &serde_json::json!({"secreto_sintetico": "no-debe-salir"}),
        )
        .unwrap();

    let listed = get_jobs(state.clone()).await;
    assert_eq!(
        listed["total"], 1,
        "un job insertado debe dar total 1: {listed}"
    );
    let jobs = listed["jobs"].as_array().expect("jobs debe ser un array");
    assert_eq!(jobs.len(), 1, "debe listar solo el job insertado: {listed}");
    assert_eq!(jobs[0]["id"], job_id, "debe ser el job insertado: {listed}");
    assert_eq!(jobs[0]["task_type"], "u_jobs_lista_fabrica_probe");
    assert_eq!(jobs[0]["status"], "pending");

    // Ni los ids fabricados de la antigua lista hardcodeada, ni el payload
    // (la ruta es AgentRead: el payload no sale).
    let body = listed.to_string();
    assert!(
        !body.contains("bg_night_consolidation"),
        "id hardcodeado en la respuesta: {body}"
    );
    assert!(
        !body.contains("bg_gossip_anti_entropy"),
        "id hardcodeado en la respuesta: {body}"
    );
    assert!(
        jobs[0].get("payload").is_none(),
        "payload no debe salir: {listed}"
    );
    assert!(
        !body.contains("no-debe-salir"),
        "payload filtrado en la respuesta: {body}"
    );
}
