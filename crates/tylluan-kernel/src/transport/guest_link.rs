//! Guest channel over an encrypted iroh link (no open ports). Off by default.
//!
//! A stream that arrives here is one HTTP connection, and it only reaches the
//! router when all of this holds: the peer's key is in `[guest_link].allow`
//! (checked again on every request), the bearer is a guest credential and the
//! method and path belong to that guest's channel. The request is marked as
//! coming from a remote address, so the loopback `dev_mode` bypass never
//! applies to it.

use crate::config::{GuestLinkConfig, TylluanConfig};
use crate::transport::http::auth::{
    agent_token_kind, guest_channel_of, guest_route_allowed, resolve_role_for_token,
};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Request, Response, StatusCode, header};
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, RelayMode, RelayUrl, SecretKey};
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, Semaphore};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

pub const ALPN: &[u8] = b"tylluan/guest/1";
/// TEST-NET-1: never loopback, never a real peer.
const REMOTE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 1);
const KEY_FILE: &str = "guest_link.key";
const MAX_CONNECTIONS: usize = 16;
const MAX_STREAMS: usize = 8;
const REQUEST_LIMIT: Duration = Duration::from_secs(60);
const HEADER_LIMIT: Duration = Duration::from_secs(10);
const ALLOW_RECHECK: Duration = Duration::from_secs(2);

/// The node identity. Created the first time the operator enables the link.
pub fn load_or_create_key(dir: &Path) -> anyhow::Result<SecretKey> {
    let path = dir.join(KEY_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text.trim().parse::<SecretKey>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            std::fs::create_dir_all(dir)?;
            let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
            crate::config::write_secret_file(&path, &hex)?;
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

/// Builds the endpoint. `default` uses the public n0 relays and discovery;
/// `disabled` and a relay URL publish nothing to third parties.
pub async fn bind(key: SecretKey, relay: &str, alpns: Vec<Vec<u8>>) -> anyhow::Result<Endpoint> {
    let builder = match relay {
        "default" => Endpoint::builder(presets::N0),
        "disabled" => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        url => {
            let url: RelayUrl = url.parse()?;
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Custom(url.into()))
        }
    };
    Ok(builder.secret_key(key).alpns(alpns).bind().await?)
}

/// Where the allow list lives. The file is read on every check, so removing a
/// key takes effect without a restart; an unreadable or invalid one allows
/// nobody.
#[derive(Clone)]
pub struct Allow {
    pub config: Arc<RwLock<TylluanConfig>>,
    pub file: Option<std::path::PathBuf>,
}

#[derive(serde::Deserialize)]
struct Section {
    #[serde(default)]
    guest_link: GuestLinkConfig,
}

impl Allow {
    async fn listed(&self, peer: &str) -> bool {
        let section = match &self.file {
            Some(path) => match tokio::fs::read_to_string(path).await {
                Ok(text) => toml::from_str::<Section>(&text).ok().map(|s| s.guest_link),
                Err(_) => None,
            },
            None => Some(self.config.read().await.guest_link.clone()),
        };
        section.is_some_and(|c| c.enabled && c.allow.iter().any(|k| k.trim() == peer))
    }
}

/// Accepts peers until `shutdown`.
pub async fn serve(
    endpoint: Endpoint,
    app: axum::Router,
    allow: Allow,
    shutdown: CancellationToken,
) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let incoming = tokio::select! {
            () = shutdown.cancelled() => break,
            incoming = endpoint.accept() => match incoming {
                Some(incoming) => incoming,
                None => break,
            },
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let (app, allow, shutdown) = (app.clone(), allow.clone(), shutdown.clone());
        tokio::spawn(async move {
            let _slot = slot;
            match tokio::time::timeout(HEADER_LIMIT, incoming).await {
                Ok(Ok(connection)) => tokio::select! {
                    () = shutdown.cancelled() => {}
                    () = peer(connection, app, allow) => {}
                },
                _ => tracing::debug!("guest link: handshake failed"),
            }
        });
    }
    endpoint.close().await;
}

async fn peer(connection: Connection, app: axum::Router, allow: Allow) {
    let id = connection.remote_id().to_string();
    if !allow.listed(&id).await {
        tracing::warn!("guest link: refused key {id}");
        connection.close(1u32.into(), b"not allowed");
        return;
    }
    let streams = Arc::new(Semaphore::new(MAX_STREAMS));
    let mut recheck = tokio::time::interval(ALLOW_RECHECK);
    loop {
        tokio::select! {
            _ = recheck.tick() => {
                if !allow.listed(&id).await {
                    connection.close(1u32.into(), b"revoked");
                    return;
                }
            }
            accepted = connection.accept_bi() => {
                let Ok((send, recv)) = accepted else { return };
                let Ok(slot) = streams.clone().try_acquire_owned() else { continue };
                let (app, allow, id) = (app.clone(), allow.clone(), id.clone());
                tokio::spawn(async move {
                    let _slot = slot;
                    let service = hyper::service::service_fn(move |request| {
                        let (app, allow, id) = (app.clone(), allow.clone(), id.clone());
                        async move {
                            Ok::<_, Infallible>(gate(request, app, allow, &id).await)
                        }
                    });
                    let io = TokioIo::new(tokio::io::join(recv, send));
                    let mut http = hyper::server::conn::http1::Builder::new();
                    http.timer(TokioTimer::new())
                        .header_read_timeout(HEADER_LIMIT)
                        .keep_alive(false)
                        .max_buf_size(64 * 1024);
                    let served = http.serve_connection(io, service);
                    let _ = tokio::time::timeout(REQUEST_LIMIT, served).await;
                });
            }
        }
    }
}

fn refuse(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

async fn gate(
    request: Request<hyper::body::Incoming>,
    app: axum::Router,
    allow: Allow,
    peer: &str,
) -> Response<Body> {
    if !allow.listed(peer).await {
        return refuse(StatusCode::FORBIDDEN);
    }
    {
        let config = allow.config.read().await;
        let bearer = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let acl = &config.security.acl;
        let guest = bearer.is_some_and(|token| {
            agent_token_kind(token, acl).is_some()
                && guest_channel_of(&resolve_role_for_token(token, acl)).is_some_and(|channel| {
                    guest_route_allowed(
                        channel,
                        request.method().as_str(),
                        request.uri().path(),
                    )
                })
        });
        if !guest {
            return refuse(StatusCode::FORBIDDEN);
        }
    }
    let (mut parts, body) = request.into_parts();
    for name in [header::ORIGIN, header::COOKIE, header::REFERER] {
        parts.headers.remove(name);
    }
    parts
        .headers
        .insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
    parts.extensions.insert(ConnectInfo(REMOTE));
    match app.oneshot(Request::from_parts(parts, Body::new(body))).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

#[cfg(test)]
#[path = "guest_link_tests.rs"]
mod tests;
