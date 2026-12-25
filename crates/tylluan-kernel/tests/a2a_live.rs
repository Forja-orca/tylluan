//! Live integration test: Tylluan's outbound A2A client against an agent
//! served by the OFFICIAL `a2a-sdk` (Linux Foundation): `tools/a2a_echo_agent.py`.
//!
//! Run:
//!   1. `python tools/a2a_echo_agent.py`   (serves http://127.0.0.1:8901)
//!   2. `cargo test -p tylluan-kernel --test a2a_live -- --ignored`
//!
//! This is the interop gate for F1: if the client's wire shape (parts[].kind,
//! status.state, card discovery) is wrong, the official SDK rejects it.

use std::time::Duration;

use tylluan_kernel::transport::http::a2a_client::{A2aClient, ExternalAgent, RemoteTaskState};

const DEFAULT_URL: &str = "http://127.0.0.1:8901";

/// `true` si el agente echo responde en `url` (T4740).
///
/// Se comprueba su endpoint de descubrimiento real, no solo que el puerto este abierto:
/// un puerto ocupado por otro programa tambien aceptaria TCP y el test fallaria despues
/// con un error confuso. Con un corte de 2 s: si no contesta rapido, no esta.
async fn echo_agent_is_up(url: &str) -> bool {
    let sonda = format!("{}/.well-known/agent-card.json", url.trim_end_matches('/'));
    let cliente = match reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    match cliente.get(&sonda).send().await {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    }
}

#[tokio::test]
#[ignore = "requires the official a2a-sdk echo agent running locally"]
async fn a2a_client_against_official_sdk() {
    let url = std::env::var("A2A_ECHO_URL").unwrap_or_else(|_| DEFAULT_URL.to_string());

    // T4740: este test se ejecuta en el job semanal de tests ignorados
    // (`scheduled-heavy-tests.yml`), que NO levanta el agente echo. Sin este gate el job
    // llevaba rojo desde el 2026-11-16 con un `tcp connect error` (os error 10061) en
    // `fetch_card`: un fallo del entorno disfrazado de fallo de interoperabilidad.
    // Requisito explicito y salto explicito: si el agente no esta, no se mide nada y se
    // dice por que. El valor del test (que el SDK oficial acepte nuestra forma de cable)
    // sigue intacto para quien lo lance con el agente arriba.
    if !echo_agent_is_up(&url).await {
        eprintln!(
            "SKIP a2a_client_against_official_sdk: no hay agente echo A2A en {url}. \
             Para ejecutarlo de verdad:\n  1) python tools/a2a_echo_agent.py   \
             (sirve http://127.0.0.1:8901)\n  2) cargo test -p tylluan-kernel --test a2a_live -- --ignored"
        );
        return;
    }

    let agent = ExternalAgent::new("sdk-echo", &url, "");
    // El echo oficial vive en loopback: el operador de este test enciende
    // «agentes A2A en mi red local» (C17, apagado por defecto en producto).
    let client = A2aClient::new()
        .expect("client builds")
        .with_allow_local_network(true);

    // 1. Card discovery against the SDK's well-known endpoint.
    let card = client.fetch_card(&agent).await.expect("card fetch");
    assert_eq!(card.name, "sdk-echo", "official SDK card name");
    assert!(
        card.protocol_version.is_empty() || card.protocol_version.starts_with("0.3"),
        "expected 0.3.x protocolVersion, got '{}'",
        card.protocol_version
    );
    assert!(!card.skills.is_empty(), "SDK card must advertise skills");

    let endpoint =
        A2aClient::resolve_endpoint(&card, &agent.url, true).expect("valid card endpoint");
    assert!(endpoint.ends_with("/a2a"), "SDK mounts JSON-RPC at /a2a: {endpoint}");

    // 2. message/send + tasks/get polling until terminal (echo completes instantly).
    let task = client
        .run_task(&agent, &endpoint, "hola desde tylluan", Duration::from_secs(5))
        .await
        .expect("run_task completes against official SDK");
    assert_eq!(task.resolved_state(), RemoteTaskState::Completed);
    let text = A2aClient::task_text(&task);
    assert!(
        text.contains("hola desde tylluan"),
        "expected echo text, got: {text:?}"
    );
}