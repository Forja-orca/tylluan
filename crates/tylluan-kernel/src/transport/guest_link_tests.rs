use super::*;
use iroh::EndpointAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

const GUEST: &str = "guest-secret-for-tests";
const AGENT: &str = "agent-secret-for-tests";
const MINE: &str = "/api/v1/coloquio/channels/invitado-ana/messages";

struct Rig {
    host: EndpointAddr,
    config: Arc<RwLock<TylluanConfig>>,
    hits: Arc<AtomicUsize>,
    stop: CancellationToken,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn endpoint() -> Endpoint {
    bind(SecretKey::generate(), "disabled", vec![ALPN.to_vec()])
        .await
        .unwrap()
}

/// A host whose router echoes what it was given and counts the calls.
async fn rig(allow: &[&Endpoint]) -> Rig {
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, Ordering::SeqCst);
            let remote = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip().is_loopback());
            let origin = request.headers().contains_key(header::ORIGIN);
            let cookie = request.headers().contains_key(header::COOKIE);
            format!("loopback={remote:?} origin={origin} cookie={cookie}")
        }
    });
    let mut config = TylluanConfig::default();
    config.guest_link.enabled = true;
    config.guest_link.allow = allow.iter().map(|e| e.id().to_string()).collect();
    let acl = &mut config.security.acl;
    acl.tokens.insert(GUEST.into(), "invitado:invitado-ana".into());
    acl.tokens.insert(AGENT.into(), "admin".into());
    let config = Arc::new(RwLock::new(config));
    let server = endpoint().await;
    let mut host = EndpointAddr::new(server.id());
    for addr in server.bound_sockets() {
        let ip: IpAddr = if addr.is_ipv4() {
            Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        };
        host = host.with_ip_addr(SocketAddr::new(ip, addr.port()));
    }
    let stop = CancellationToken::new();
    tokio::spawn(serve(server, app, config.clone(), stop.clone()));
    Rig {
        host,
        config,
        hits,
        stop,
    }
}

async fn ask(connection: &Connection, path: &str, token: Option<&str>) -> std::io::Result<String> {
    let (mut send, mut recv) = connection.open_bi().await?;
    let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: evil.example\r\nOrigin: http://evil.example\r\n\
         Cookie: s=1\r\n{auth}\r\n"
    );
    send.write_all(request.as_bytes()).await?;
    let mut out = Vec::new();
    recv.read_to_end(1 << 16)
        .await
        .map(|bytes| out = bytes)
        .map_err(std::io::Error::other)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

async fn dial(visitor: &Endpoint, rig: &Rig) -> Connection {
    visitor.connect(rig.host.clone(), ALPN).await.unwrap()
}

#[tokio::test]
async fn a_listed_guest_reaches_its_channel_as_a_remote_peer() {
    let visitor = endpoint().await;
    let rig = rig(&[&visitor]).await;
    let reply = ask(&dial(&visitor, &rig).await, MINE, Some(GUEST))
        .await
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(
        reply.ends_with("loopback=Some(false) origin=false cookie=false"),
        "{reply}"
    );
}

#[tokio::test]
async fn an_unlisted_key_reaches_nothing() {
    let listed = endpoint().await;
    let stranger = endpoint().await;
    let rig = rig(&[&listed]).await;
    let connection = dial(&stranger, &rig).await;
    let reply = ask(&connection, MINE, Some(GUEST)).await;
    assert!(reply.is_err() || reply.as_deref().unwrap().is_empty(), "{reply:?}");
    assert_eq!(rig.hits.load(Ordering::SeqCst), 0);
    let closed = tokio::time::timeout(Duration::from_secs(5), connection.closed()).await;
    assert!(closed.is_ok(), "the host closes the connection");
}

#[tokio::test]
async fn only_a_guest_credential_on_its_own_channel_passes() {
    let visitor = endpoint().await;
    let rig = rig(&[&visitor]).await;
    let connection = dial(&visitor, &rig).await;
    for (path, token) in [
        (MINE, None),
        (MINE, Some(AGENT)),
        (MINE, Some("unknown")),
        ("/health", Some(GUEST)),
        ("/api/v1/mcp", Some(GUEST)),
        ("/api/v1/coloquio/channels/general/messages", Some(GUEST)),
        ("/api/v1/coloquio/channels/invitado-eva/messages", Some(GUEST)),
    ] {
        let reply = ask(&connection, path, token).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 403"), "{path} {token:?}: {reply}");
    }
    assert_eq!(rig.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn removing_the_key_cuts_the_live_connection() {
    let visitor = endpoint().await;
    let rig = rig(&[&visitor]).await;
    let connection = dial(&visitor, &rig).await;
    ask(&connection, MINE, Some(GUEST)).await.unwrap();
    rig.config.write().await.guest_link.allow.clear();
    let closed = tokio::time::timeout(Duration::from_secs(8), connection.closed()).await;
    assert!(closed.is_ok(), "the live connection is closed");
    assert!(ask(&connection, MINE, Some(GUEST)).await.is_err());
    assert_eq!(rig.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn the_node_key_is_kept_between_starts() {
    let dir = tempfile::tempdir().unwrap();
    let first = load_or_create_key(dir.path()).unwrap();
    let second = load_or_create_key(dir.path()).unwrap();
    assert_eq!(first.public(), second.public());
}
