//! S01b/T3 (U-AUD-ADV-PARCHE v2, codex 18-dic-2026; TL T7900): en el flujo
//! OAuth, cuando el claim YA emitió el token y consumió la solicitud, un fallo
//! de persistencia de attach_agent NO puede abortar el alta (fallo FALSO: la
//! credencial es válida y reintentar el alta choca con identity_taken), pero
//! tampoco puede quedarse mudo (`let _ =`): el error queda registrado (warn
//! con contexto + señal `attach_agent_error` en la respuesta).
//!
//! One test per binary (igual que s01): el config path override y la tabla
//! pending son globales. Sin el cambio de api_enroll.rs este test FALLA: la
//! señal de éxito nunca aparece.
mod support;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

use tylluan_kernel::config::TylluanConfig;
use tylluan_kernel::transport::http::auth::resolve_agent_id_for_token;
use tylluan_kernel::transport::http::{build_router, HttpState};

const MASTER: &str = "s01-operator-master";
const HOST: &str = "127.0.0.1:47216";
const LOCAL: &str = "127.0.0.1:50000";

fn temp_config() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tylluan_s01b_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("tylluan.toml");
    std::fs::write(
        &path,
        r#"[nexus]
host = "127.0.0.1"
port = 47216
dev_mode = false
allow_hf_download = false

[security]
encrypt_at_rest = false

[security.acl]
default_role = "admin"

[security.acl.roles]
admin = ["*"]
reader = ["knowledge"]
writer = ["*"]
"#,
    )
    .expect("temp config");
    path
}

async fn call(
    state: &Arc<HttpState>,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    peer: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let mut request = builder.body(Body::from(body.to_string())).unwrap();
    if let Some(addr) = peer {
        let addr: SocketAddr = addr.parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(addr));
    }
    let response = build_router(state.clone()).oneshot(request).await.expect("router");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap_or_default();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

/// El store agent_cards de este proceso: support::build_state lo crea como
/// `tylluan_agent_cards_test_<pid>_<n>.db` bajo temp_dir; este binario solo
/// construye UN estado, así que hay exactamente uno.
fn agent_cards_test_db() -> PathBuf {
    let tmp = std::env::temp_dir();
    let prefix = format!("tylluan_agent_cards_test_{}_", std::process::id());
    let mut hits: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(&tmp).expect("leer temp_dir") {
        let path = entry.expect("entry").path();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".db") {
            hits.push(path);
        }
    }
    assert_eq!(hits.len(), 1, "un solo store agent_cards de este proceso: {hits:?}");
    hits.pop().unwrap()
}

/// Flujo OAuth completo (solicitud -> aprobacion del operador -> claim) hasta
/// la emisión del token; devuelve (status, body) del claim.
async fn oauth_flujo(state: &Arc<HttpState>, agent: &str) -> (StatusCode, serde_json::Value) {
    let ask = r#"{"client_name":"Claude Code"}"#;
    let (s, first) = call(state, Method::POST, "/api/v1/acl/enroll", None, Some(LOCAL), ask).await;
    assert_eq!(s, StatusCode::ACCEPTED, "la solicitud es aceptada: {first}");
    let id = text(&first, "request_id");
    let secret = text(&first, "claim_secret");
    let approve = format!(r#"{{"request_id":"{id}","approve":true,"agent_id":"{agent}","role":"reader"}}"#);
    let (s, _) = call(state, Method::POST, "/api/v1/acl/enroll/decide", Some(MASTER), Some(LOCAL), &approve).await;
    assert_eq!(s, StatusCode::OK, "el operador aprueba");
    let claim_body = format!(r#"{{"request_id":"{id}","claim_secret":"{secret}"}}"#);
    call(state, Method::POST, "/api/v1/acl/enroll/claim", None, Some(LOCAL), &claim_body).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_attach_fallido_en_oauth_no_es_fallo_falso_ni_silencio() {
    let config = temp_config();
    TylluanConfig::set_config_path_override(config);
    let state = support::test_state_custom("s01b", Some(MASTER.to_string()), false).await;

    // CONTROL: alta OAuth normal -> token y SIN señal de error de enlace (una
    // implementación perezosa que añada la señal siempre fallaría aquí).
    let (s, ok) = oauth_flujo(&state, "claude-code").await;
    assert_eq!(s, StatusCode::OK, "alta normal: 200 ({ok})");
    assert!(text(&ok, "token").starts_with("tyll-agent-"), "token entregado");
    assert!(
        ok.get("attach_agent_error").is_none(),
        "exito completo: sin senal de error ({ok})"
    );

    // Romper SOLO la persistencia del enlace (mismo truco que T1 en
    // tests/agent_cards.rs).
    let db = agent_cards_test_db();
    {
        let conn = tylluan_kernel::config::open_db(&db).expect("abrir agent_cards.db");
        conn.execute_batch("DROP TABLE agent_card_agents").expect("dropear la tabla de enlaces");
    }

    // Alta OAuth con otra identidad (valida: 1-64 a-z0-9-_, fuera de
    // RESERVED_IDS en api_enroll.rs:37): attach_agent revienta en SQL
    // (no such table).
    let (s, roto) = oauth_flujo(&state, "claude-code-2").await;

    // NO fallo falso: el token ya se emitió y el claim se consumió; el alta no
    // puede convertirse en un error.
    assert_eq!(s, StatusCode::OK, "el token emitido no puede volverse fallo falso ({roto})");
    let token = text(&roto, "token");
    assert!(token.starts_with("tyll-agent-"), "token entregado: {roto}");
    let acl = state.config.read().await.security.acl.clone();
    assert_eq!(
        resolve_agent_id_for_token(&token, &acl),
        "claude-code-2",
        "el token autentica con la identidad concedida"
    );

    // Y el fallo del enlace queda REGISTRADO, no mudo. Sin el cambio
    // (`let _ =`) esta aserción FALLA: el campo no aparece nunca.
    assert_eq!(
        roto.get("attach_agent_error").and_then(|v| v.as_bool()),
        Some(true),
        "attach_agent error registrado en la respuesta: {roto}"
    );
    // El enlace no existe (tabla dropeada) y el alta no lo ha fabricado.
    // card_for_agent consulta la tabla agent_card_agents (dropeada) -> Err.
    // Sin el cambio, el alta mudo nunca fabricaba el enlace y devolvia Ok(None).
    // Con el cambio, el alta sigue devolviendo token pero el enlace es Err.
    assert!(
        state.agent_cards.card_for_agent("claude-code-2").is_err(),
        "enlace inexistente: tabla dropeada -> Err (fue Ok(None) en la implementacion muda)"
    );
}