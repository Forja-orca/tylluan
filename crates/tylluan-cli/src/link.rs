//! Visitor side of the guest link: a local port that tunnels to another
//! Tylluan over iroh. Each local connection becomes one stream.

use anyhow::{Context, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use std::net::SocketAddr;
use std::path::Path;

/// Must match the host (`transport::guest_link::ALPN`).
const ALPN: &[u8] = b"tylluan/guest/1";
const KEY_FILE: &str = "link_visitor.key";

/// The visitor's identity: the host lists its public key in `[guest_link].allow`.
pub fn load_or_create_key(dir: &Path) -> Result<SecretKey> {
    let path = dir.join(KEY_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => text.trim().parse().context("invalid visitor key file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            std::fs::create_dir_all(dir)?;
            let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
            write_private(&path, &hex)?;
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(body.as_bytes())
}

pub async fn run(
    dir: &Path,
    host: &str,
    addr: Option<SocketAddr>,
    relay: &str,
    listen: u16,
) -> Result<()> {
    let id: EndpointId = host.parse().context("invalid node id")?;
    let mut target = EndpointAddr::new(id);
    let builder = match relay {
        "default" => Endpoint::builder(presets::N0),
        "disabled" => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        url => {
            let url: RelayUrl = url.parse().context("invalid relay URL")?;
            target = target.with_relay_url(url.clone());
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Custom(url.into()))
        }
    };
    if let Some(addr) = addr {
        target = target.with_ip_addr(addr);
    }
    let endpoint = builder.secret_key(load_or_create_key(dir)?).bind().await?;
    let connection = endpoint
        .connect(target, ALPN)
        .await
        .context("cannot reach that node, or it does not allow your key")?;
    let local = tokio::net::TcpListener::bind(("127.0.0.1", listen)).await?;
    println!("Linked. Use http://127.0.0.1:{listen} with your guest token. Ctrl+C to stop.");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            reason = connection.closed() => {
                println!("The host closed the link: {reason}");
                break;
            }
            accepted = local.accept() => {
                let (mut tcp, _) = accepted?;
                let connection = connection.clone();
                tokio::spawn(async move {
                    let Ok((send, recv)) = connection.open_bi().await else { return };
                    let mut stream = tokio::io::join(recv, send);
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
                });
            }
        }
    }
    endpoint.close().await;
    Ok(())
}
