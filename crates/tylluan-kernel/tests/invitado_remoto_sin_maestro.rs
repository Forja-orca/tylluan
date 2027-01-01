//! Un kernel sin token maestro (dev_mode) acepta desde fuera la credencial de
//! un invitado, solo en su canal, y ninguna otra.
mod support;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use std::net::SocketAddr;
use tower::ServiceExt;
use tylluan_kernel::transport::http::build_router;

const GUEST: &str = "prueba-invitado";
const AGENT: &str = "prueba-agente";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sin_maestro_entra_el_invitado_y_nadie_mas() {
    let state = support::test_state_custom("remoto", None, true).await;
    {
        let mut config = state.config.write().await;
        let acl = &mut config.security.acl;
        acl.tokens.insert(GUEST.into(), "invitado:invitado-ana".into());
        acl.tokens.insert(AGENT.into(), "admin".into());
    }
    let channel = "/api/v1/coloquio/channels/invitado-ana/messages";
    for (path, bearer, allowed) in [
        (channel, GUEST, true),
        (channel, AGENT, false),
        (channel, "desconocido", false),
        (channel, "", false),
        ("/api/v1/silva/recent", GUEST, false),
        ("/api/v1/coloquio/channels/general/messages", GUEST, false),
    ] {
        let mut builder = Request::builder().uri(path).header("host", "127.0.0.1");
        if !bearer.is_empty() {
            builder = builder.header("authorization", format!("Bearer {bearer}"));
        }
        let mut request = builder.body(Body::empty()).unwrap();
        let peer: SocketAddr = "192.0.2.1:1".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let status = build_router(state.clone()).oneshot(request).await.expect("router").status();
        let refused = matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN);
        assert_eq!(!refused, allowed, "{bearer:?} en {path}: {status}");
    }
}
