//! RUNTIME-CARDS pieza 1 + U-RT-ALTA: integracion HTTP de /api/v1/agent-cards y
//! /api/v1/runtime/posts (contrato PLAN_RUNTIME_CARDS.md + reglas TL T7150).
//! Kernel de prueba (support::test_state_custom); NUNCA el puerto 47004.
//! Tokens: MASTER = admin/operador sin binding; alice/bob = agentes con binding;
//! sinbinding = agente sin identidad ACL (escritura => 401).

mod support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::middleware;
use serde_json::{json, Value};
use tower::ServiceExt;

use tylluan_kernel::transport::http::api_v1::api_v1_routes;
use tylluan_kernel::transport::http::auth;
use tylluan_kernel::transport::http::HttpState;

const MASTER: &str = "test-master-token-urt";
const ALICE: &str = "agent-token-alice";
const BOB: &str = "agent-token-bob";
const SINBINDING: &str = "agent-token-sinbinding";

fn test_data_dir() -> &'static std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("tylluan_urt_test_data_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &d) };
        unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", d.join("guild_audit_test.db")) };
        d
    })
}

static CFG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn state_enabled() -> (Arc<HttpState>, tokio::sync::MutexGuard<'static, ()>) {
    test_data_dir();
    let guard = CFG_LOCK.lock().await;
    let st = support::test_state_custom("urt", Some(MASTER.to_string()), false).await;
    {
        let mut cfg = st.config.write().await;
        // Rol de agente (no operador: no es "admin").
        cfg.security.acl.roles.insert("agent".to_string(), vec!["*".to_string()]);
        for (token, agent) in [(ALICE, "alice"), (BOB, "bob")] {
            cfg.security.acl.tokens.insert(token.to_string(), "agent".to_string());
            cfg.security.acl.token_agent_bindings.insert(token.to_string(), agent.to_string());
        }
        cfg.security.acl.tokens.insert(SINBINDING.to_string(), "agent".to_string());
    }
    (st, guard)
}

fn build_app(state: Arc<HttpState>) -> axum::Router {
    axum::Router::new()
        .merge(api_v1_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::bearer_auth_middleware,
        ))
        .with_state(state)
}

fn authed_as(token: &str, req: Request<Body>, body: &Value) -> Request<Body> {
    let mut req = req;
    req.headers_mut().insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    req.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    *req.body_mut() = Body::from(serde_json::to_vec(body).unwrap());
    req
}

async fn call(app: axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

fn enroll_as(token: &str, harness: &str, name: &str, agent_id: Option<&str>) -> Request<Body> {
    let mut body = json!({"harness": harness, "name": name, "context": {"where": "test", "intent": "e2e"}});
    if let Some(a) = agent_id {
        body["agent_id"] = json!(a);
    }
    authed_as(
        token,
        Request::builder().method("POST").uri("/api/v1/agent-cards/enroll").body(Body::empty()).unwrap(),
        &body,
    )
}

fn get_as(token: &str, uri: &str) -> Request<Body> {
    authed_as(token, Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap(), &Value::Null)
}

fn session_start_as(token: &str, agent_id: &str) -> Request<Body> {
    authed_as(
        token,
        Request::builder().method("POST").uri("/api/v1/agents/session/start").body(Body::empty()).unwrap(),
        &json!({"agent_id": agent_id}),
    )
}

fn session_stop_as(token: &str, agent_id: &str) -> Request<Body> {
    authed_as(
        token,
        Request::builder().method("POST").uri("/api/v1/agents/session/stop").body(Body::empty()).unwrap(),
        &json!({"agent_id": agent_id}),
    )
}

fn patch_as(token: &str, card: &str, name: &str) -> Request<Body> {
    authed_as(
        token,
        Request::builder().method("PATCH").uri(format!("/api/v1/agent-cards/{card}")).body(Body::empty()).unwrap(),
        &json!({"name": name}),
    )
}

fn put_post(post_id: &str, card_id: Option<&str>) -> Request<Body> {
    authed_as(
        MASTER,
        Request::builder().method("PUT").uri(format!("/api/v1/runtime/posts/{post_id}")).body(Body::empty()).unwrap(),
        &json!({"card_id": card_id}),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn enroll_http_idempotente_y_cross_harness() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    let (s1, a) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-A", None)).await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(a["created"], json!(true));
    let card_a = a["card_id"].as_str().unwrap().to_string();
    let (s2, b) = call(app.clone(), enroll_as(MASTER, "opencode", "deep-a ", None)).await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b["created"], json!(false), "re-enroll no crea");
    assert_eq!(b["card_id"], json!(card_a));
    let (s3, c) = call(app.clone(), enroll_as(MASTER, "codex", "Deep-A", None)).await;
    assert_eq!(s3, StatusCode::OK);
    assert_ne!(c["card_id"].as_str().unwrap(), card_a, "otro arnes = otra card");
    let (s4, list) = call(app, get_as(MASTER, "/api/v1/agent-cards")).await;
    assert_eq!(s4, StatusCode::OK);
    let cards = list.as_array().unwrap();
    assert!(cards.iter().any(|c| c["card_id"] == json!(card_a)));
}

#[tokio::test(flavor = "multi_thread")]
async fn sesiones_se_acumulan_en_la_card() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    // Operador (MASTER) liga dos agent_ids a la misma card (agent_id en body).
    let (_, a) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-B", Some("urt-b1"))).await;
    let card = a["card_id"].as_str().unwrap().to_string();
    let (_, b) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-B", Some("urt-b2"))).await;
    assert_eq!(b["card_id"].as_str().unwrap(), card);
    let (s1, _) = call(app.clone(), session_start_as(MASTER, "urt-b1")).await;
    assert_eq!(s1, StatusCode::OK);
    let (s2, _) = call(app.clone(), session_start_as(MASTER, "urt-b2")).await;
    assert_eq!(s2, StatusCode::OK);
    let (_, detail) = call(app.clone(), get_as(MASTER, &format!("/api/v1/agent-cards/{card}"))).await;
    assert_eq!(detail["sessions_count"], json!(2), "2 sesiones del mismo arnes+nombre");
    assert_eq!(detail["sessions"].as_array().unwrap().len(), 2);
    assert!(detail["memory"]["nodes_count"].is_number());
    let (s3, _) = call(app.clone(), session_stop_as(MASTER, "urt-b1")).await;
    assert_eq!(s3, StatusCode::OK);
    let (_, detail2) = call(app, get_as(MASTER, &format!("/api/v1/agent-cards/{card}"))).await;
    let sessions = detail2["sessions"].as_array().unwrap();
    let closed = sessions.iter().find(|s| s["session_id"] == json!("urt-b1")).unwrap();
    assert!(closed["ended_at"].is_number(), "stop cierra ended_at");
    let open = sessions.iter().find(|s| s["session_id"] == json!("urt-b2")).unwrap();
    assert!(open["ended_at"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn renombrado_puestos_y_404() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    let (_, a) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-C", None)).await;
    let card = a["card_id"].as_str().unwrap().to_string();
    let (sp, _) = call(app.clone(), patch_as(MASTER, &card, "Deep-C2")).await;
    assert_eq!(sp, StatusCode::OK);
    let (_, detail) = call(app.clone(), get_as(MASTER, &format!("/api/v1/agent-cards/{card}"))).await;
    assert_eq!(detail["card_id"].as_str().unwrap(), card, "renombrar conserva card_id");
    assert_eq!(detail["name"], json!("deep-c2"));
    let (s1, posts) = call(app.clone(), get_as(MASTER, "/api/v1/runtime/posts")).await;
    assert_eq!(s1, StatusCode::OK);
    assert!(posts.as_array().unwrap().len() >= 2, "puestos sembrados");
    // E2.1: un agente puede ocupar varios puestos sin moverse (ya no hay "mover").
    let (s2, _) = call(app.clone(), put_post("coordinador", Some(&card))).await;
    assert_eq!(s2, StatusCode::OK);
    let (s3, _) = call(app.clone(), put_post("ejecutor", Some(&card))).await;
    assert_eq!(s3, StatusCode::OK);
    let (_, list) = call(app.clone(), get_as(MASTER, "/api/v1/agent-cards")).await;
    let mine: Vec<_> = list.as_array().unwrap().iter().filter(|c| c["card_id"] == json!(card)).collect();
    assert_eq!(mine.len(), 1, "la card no se duplica en el listado por ocupar dos puestos");
    assert_eq!(mine[0]["post_id"], json!("coordinador"), "el listado muestra el menor id de sus puestos");
    let (_, posts2) = call(app.clone(), get_as(MASTER, "/api/v1/runtime/posts")).await;
    for id in ["coordinador", "ejecutor"] {
        let p = posts2.as_array().unwrap().iter().find(|p| p["post_id"] == json!(id)).unwrap();
        assert_eq!(p["card_id"], json!(card), "{id} sigue ocupado por la misma card (no se mueve)");
    }
    let (s4, _) = call(app.clone(), put_post("coordinador", Some("card-inexistente"))).await;
    assert_eq!(s4, StatusCode::NOT_FOUND);
    let (s5, _) = call(app.clone(), put_post("puesto-inexistente", None)).await;
    assert_eq!(s5, StatusCode::NOT_FOUND);
    let (s6, nodes) = call(app.clone(), get_as(MASTER, &format!("/api/v1/agent-cards/{card}/nodes"))).await;
    assert_eq!(s6, StatusCode::OK);
    assert!(nodes.is_array());
    let (s7, _) = call(app, get_as(MASTER, "/api/v1/agent-cards/card-inexistente/nodes")).await;
    assert_eq!(s7, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn otro_agente_no_reutiliza_ni_renombra_ni_anexa_sesion() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    let (s1, a) = call(app.clone(), enroll_as(ALICE, "opencode", "Deep-D", None)).await;
    assert_eq!(s1, StatusCode::OK);
    let card = a["card_id"].as_str().unwrap().to_string();
    // Suplantacion: mismo arnes+nombre con el token de bob => 403.
    let (s2, _) = call(app.clone(), enroll_as(BOB, "opencode", "Deep-D", None)).await;
    assert_eq!(s2, StatusCode::FORBIDDEN, "otro owner no reutiliza la card");
    // Alice si re-enrola (idempotente).
    let (s3, b) = call(app.clone(), enroll_as(ALICE, "opencode", "Deep-D", None)).await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(b["created"], json!(false));
    // Renombrar como bob => 403; como alice => 200 y conserva card_id.
    let (s4, _) = call(app.clone(), patch_as(BOB, &card, "Deep-D2")).await;
    assert_eq!(s4, StatusCode::FORBIDDEN);
    let (s5, _) = call(app.clone(), patch_as(ALICE, &card, "Deep-D2")).await;
    assert_eq!(s5, StatusCode::OK);
    // Sesion: bob intenta anexar a la card de alice SIN sesion activa previa => 403 (owner).
    let (s6, _) = call(app.clone(), session_start_as(BOB, "alice")).await;
    assert_eq!(s6, StatusCode::FORBIDDEN, "bob no anexa sesiones a la card de alice");
    // Alice abre la suya (owner) => 200. Bob repite ahora con sesion activa: el
    // owner check salta ANTES del 409 duplicado, asi que bob siempre recibe 403.
    let (s7, _) = call(app.clone(), session_start_as(ALICE, "alice")).await;
    assert_eq!(s7, StatusCode::OK);
    let (s8, _) = call(app.clone(), session_start_as(BOB, "alice")).await;
    assert_eq!(s8, StatusCode::FORBIDDEN, "owner antes que duplicado: siempre 403");
    let (_, detail) = call(app.clone(), get_as(MASTER, &format!("/api/v1/agent-cards/{card}"))).await;
    assert_eq!(detail["owner_agent_id"], json!("alice"));
    assert_eq!(detail["sessions_count"], json!(1), "la sesion de bob no se anexo");
    assert_eq!(detail["name"], json!("deep-d2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_id_en_body_solo_operador() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    // Un token de agente NO puede poner agent_id en el body (T7150 regla 1).
    let (s1, _) = call(app.clone(), enroll_as(ALICE, "opencode", "Deep-E", Some("otro-agente"))).await;
    assert_eq!(s1, StatusCode::FORBIDDEN);
    // El operador si (cubierto en sesiones_se_acumulan_en_la_card).
    let (s2, _) = call(app, enroll_as(MASTER, "opencode", "Deep-E", Some("otro-agente"))).await;
    assert_eq!(s2, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn escritura_sin_identidad_es_401_y_sin_token_es_401() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    // Token de agente SIN binding: no hay identidad ACL => 401 en escritura.
    let (s1, _) = call(app.clone(), enroll_as(SINBINDING, "opencode", "Deep-F", None)).await;
    assert_eq!(s1, StatusCode::UNAUTHORIZED, "sin binding y no operador = 401");
    let (s2, _) = call(app.clone(), patch_as(SINBINDING, "cualquier-card", "x")).await;
    assert_eq!(s2, StatusCode::UNAUTHORIZED);
    // Sin token en absoluto: 401 del middleware.
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/agent-cards/enroll")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&json!({"harness": "x", "name": "y"})).unwrap()))
        .unwrap();
    let (s3, _) = call(app.clone(), req).await;
    assert_eq!(s3, StatusCode::UNAUTHORIZED, "sin token = 401");
    let req2 = Request::builder().method("GET").uri("/api/v1/agent-cards").body(Body::empty()).unwrap();
    let (s4, _) = call(app, req2).await;
    assert_eq!(s4, StatusCode::UNAUTHORIZED);
}
#[tokio::test(flavor = "multi_thread")]
async fn owner_vacio_solo_operador_y_reglas_f2_f4() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    // F1: MASTER (operador) crea una card SIN duenio; alice no puede adoptarla ni renombrarla.
    let (_, a) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-G", None)).await;
    let card = a["card_id"].as_str().unwrap().to_string();
    let (s1, _) = call(app.clone(), enroll_as(ALICE, "opencode", "Deep-G", None)).await;
    assert_eq!(s1, StatusCode::FORBIDDEN, "owner vacio solo operador");
    let (s2, _) = call(app.clone(), patch_as(ALICE, &card, "Deep-G2")).await;
    assert_eq!(s2, StatusCode::FORBIDDEN);
    // El operador si re-enrola (idempotente) y renombra.
    let (s3, b) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-G", None)).await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(b["created"], serde_json::json!(false));
    let (s4, _) = call(app.clone(), patch_as(MASTER, &card, "Deep-G2")).await;
    assert_eq!(s4, StatusCode::OK);
    // F2: bob abre sesion como "alice" (alice sin card ligada) => 403 por identidad del body.
    let (s5, _) = call(app.clone(), session_start_as(BOB, "alice")).await;
    assert_eq!(s5, StatusCode::FORBIDDEN, "agent_id del body != token de bob");
    // F4: alice (no operador) no puede asignar puestos.
    let put = authed_as(
        ALICE,
        Request::builder().method("PUT").uri("/api/v1/runtime/posts/tl").body(Body::empty()).unwrap(),
        &serde_json::json!({"card_id": card}),
    );
    let (s6, _) = call(app, put).await;
    assert_eq!(s6, StatusCode::FORBIDDEN, "asignar puestos es clase operador");
}
#[tokio::test(flavor = "multi_thread")]
async fn limites_de_entrada_enroll_y_patch() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    // harness de 41 chars => 400
    let (s1, _) = call(app.clone(), enroll_as(MASTER, &"h".repeat(41), "Deep-H", None)).await;
    assert_eq!(s1, StatusCode::BAD_REQUEST, "harness >40 rechazado");
    // name de 81 => 400
    let (s2, _) = call(app.clone(), enroll_as(MASTER, "opencode", &"n".repeat(81), None)).await;
    assert_eq!(s2, StatusCode::BAD_REQUEST, "name >80 rechazado");
    // context.where de 501 => 400
    let long_where = "w".repeat(501);
    let req = authed_as(
        MASTER,
        Request::builder().method("POST").uri("/api/v1/agent-cards/enroll").body(Body::empty()).unwrap(),
        &serde_json::json!({"harness": "opencode", "name": "Deep-H", "context": {"where": long_where, "intent": "x"}}),
    );
    let (s3, _) = call(app.clone(), req).await;
    assert_eq!(s3, StatusCode::BAD_REQUEST, "context.where >500 rechazado");
    // name con caracter de control (\n) => 400
    let (s4, _) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep\nH", None)).await;
    assert_eq!(s4, StatusCode::BAD_REQUEST, "control character rechazado");
    // enroll valido pasa
    let (_, a) = call(app.clone(), enroll_as(MASTER, "opencode", "Deep-H", None)).await;
    let card = a["card_id"].as_str().unwrap().to_string();
    // patch con control => 400
    let (s5, _) = call(app.clone(), patch_as(MASTER, &card, "Deep\nH2")).await;
    assert_eq!(s5, StatusCode::BAD_REQUEST, "patch con control rechazado");
    // patch valido pasa
    let (s6, _) = call(app, patch_as(MASTER, &card, "Deep-H2")).await;
    assert_eq!(s6, StatusCode::OK);
}

// ===========================================================================
// U-AUD-ADVERSARIAL (codex, 16-dic-2026): adversarios con DOS identidades.
// La entrega del 14-dic (bateria HTTP de 36 sondas, INFORME.md de este
// directorio) NO cubrio estos dos criterios de la tarea:
//   T1: el alta NO puede responder OK si attach_agent falla.
//   T2: un agente NO lee las cards de otro agente (lectura cruzada).
// ===========================================================================

/// Localiza el fichero del store que contiene esta card. El harness usa
/// `temp_dir/tylluan_agent_cards_test_<pid>_<n>.db`; varios stores pueden
/// coexistir en el mismo proceso, asi que se identifica POR el card_id.
fn store_db_containing(card_id: &str) -> Option<std::path::PathBuf> {
    let tmp = std::env::temp_dir();
    let prefix = format!("tylluan_agent_cards_test_{}_", std::process::id());
    let mut hits: Vec<std::path::PathBuf> = Vec::new();
    for entry in std::fs::read_dir(&tmp).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".db") {
            continue;
        }
        let Ok(conn) = tylluan_kernel::config::open_db(&path) else {
            continue;
        };
        let tiene = conn
            .query_row("SELECT 1 FROM agent_cards WHERE card_id = ?1", [card_id], |_| Ok(()))
            .is_ok();
        if tiene {
            hits.push(path);
        }
    }
    hits.into_iter().next()
}

/// T1: si `attach_agent` falla, el alta NO puede responder 200.
/// Forzamos un fallo REAL de persistencia (no un mock): dropeamos la tabla de
/// enlaces `agent_card_agents` en el store de este test.
#[tokio::test(flavor = "multi_thread")]
async fn attach_agent_fallido_no_devuelve_ok() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state.clone());
    let harness = format!("adv-attach-{}", std::process::id());

    // Control: el alta normal SI engancha el agente a la card.
    let (s0, a) = call(app.clone(), enroll_as(MASTER, &harness, "Attach-A", Some("adv-agent-1"))).await;
    assert_eq!(s0, StatusCode::OK, "alta normal: 200");
    let card = a["card_id"].as_str().unwrap().to_string();
    assert_eq!(
        state.agent_cards.card_for_agent("adv-agent-1").unwrap().as_deref(),
        Some(card.as_str()),
        "alta normal: el agente queda enganchado a la card"
    );

    // Roto SOLO la persistencia del enlace (tabla agent_card_agents).
    let db = store_db_containing(&card).expect("store con esta card");
    {
        let conn = tylluan_kernel::config::open_db(&db).expect("abrir agent_cards.db");
        conn.execute_batch("DROP TABLE agent_card_agents")
            .expect("dropear la tabla de enlaces");
    }

    // Alta con otro agent_id: attach_agent revienta en SQL.
    let (s1, b) = call(app.clone(), enroll_as(MASTER, &harness, "Attach-B", Some("adv-agent-2"))).await;
    assert_ne!(s1, StatusCode::OK, "attach fallido no puede responder OK (body: {b})");
    assert!(s1.is_server_error(), "fallo de persistencia = 5xx, no 4xx (fue {s1})");
}

/// T2: un agente NO lee las cards de otro agente (fuga de identidad: card,
/// sesiones y summary del otro). El operador conserva la vision de flota.
#[tokio::test(flavor = "multi_thread")]
async fn agente_no_lee_las_cards_de_otro_agente() {
    let (state, _guard) = state_enabled().await;
    let app = build_app(state);
    let harness = format!("adv-lee-{}", std::process::id());

    // Alice y Bob crean cards propias.
    let (s0, a) = call(app.clone(), enroll_as(ALICE, &harness, "Lee-A", None)).await;
    assert_eq!(s0, StatusCode::OK);
    let card_alice = a["card_id"].as_str().unwrap().to_string();
    let (s1, b) = call(app.clone(), enroll_as(BOB, &harness, "Lee-B", None)).await;
    assert_eq!(s1, StatusCode::OK);
    let card_bob = b["card_id"].as_str().unwrap().to_string();

    // CONTROL: cada agente lee la suya.
    let (s2, own) = call(app.clone(), get_as(ALICE, &format!("/api/v1/agent-cards/{card_alice}"))).await;
    assert_eq!(s2, StatusCode::OK, "alice lee su card");
    assert_eq!(own["owner_agent_id"], json!("alice"), "la card de alice es suya");

    // NEGATIVO: alice NO lee la card de bob.
    let (s3, leak) = call(app.clone(), get_as(ALICE, &format!("/api/v1/agent-cards/{card_bob}"))).await;
    assert!(
        s3 == StatusCode::FORBIDDEN || s3 == StatusCode::NOT_FOUND,
        "alice no lee la card de bob (fue {s3}: {leak})"
    );

    // NEGATIVO: el listado de alice NO incluye la card de bob.
    let (s4, list) = call(app.clone(), get_as(ALICE, "/api/v1/agent-cards")).await;
    assert_eq!(s4, StatusCode::OK);
    let cards = list.as_array().unwrap();
    assert!(cards.iter().any(|c| c["card_id"] == json!(card_alice)), "alice ve su card");
    assert!(
        !cards.iter().any(|c| c["card_id"] == json!(card_bob)),
        "la card de bob no aparece en el listado de alice"
    );

    // NEGATIVO: tampoco los nodos de la card de bob.
    let (s5, _) = call(app.clone(), get_as(ALICE, &format!("/api/v1/agent-cards/{card_bob}/nodes"))).await;
    assert!(
        s5 == StatusCode::FORBIDDEN || s5 == StatusCode::NOT_FOUND,
        "alice no lee los nodos de la card de bob (fue {s5})"
    );

    // CONTROL: el operador conserva la vision de flota (la usa el dashboard).
    let (s6, oplist) = call(app.clone(), get_as(MASTER, "/api/v1/agent-cards")).await;
    assert_eq!(s6, StatusCode::OK);
    let ocards = oplist.as_array().unwrap();
    assert!(ocards.iter().any(|c| c["card_id"] == json!(card_bob)), "el operador ve la card de bob");
    let (s7, odetail) = call(app.clone(), get_as(MASTER, &format!("/api/v1/agent-cards/{card_bob}"))).await;
    assert_eq!(s7, StatusCode::OK, "el operador lee el detalle de cualquier card");
    assert_eq!(odetail["owner_agent_id"], json!("bob"));

    // CONTROL: escribir la card de otro sigue prohibido (este patch no lo cambia).
    let (s8, _) = call(app.clone(), patch_as(BOB, &card_alice, "Hack")).await;
    assert_eq!(s8, StatusCode::FORBIDDEN, "bob no renombra la card de alice");
}
