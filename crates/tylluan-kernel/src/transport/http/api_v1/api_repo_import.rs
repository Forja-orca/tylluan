//! U03 fase 1 (ADR-033 R4): importador de repositorios como guild.
//!
//! Fase 1 = MISION EN CUARENTENA: validar la URL y persistir la mision en
//! SilvaDB (type='repo_import'). Gate estructural: este modulo no importa
//! ningun lanzador de programas, ningun cliente HTTP y ningun socket de red;
//! fase 1 no clona, no descarga y no ejecuta nada del repositorio. Lo vigila
//! el gate de fuente en tests/repo_import.rs y el test de egress-cero.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use rusqlite::params;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::transport::http::HttpState;

pub const MISSION_TYPE: &str = "repo_import";
pub const STATE_CUARENTENA: &str = "cuarentena";

#[derive(Debug, Deserialize)]
pub struct RepoImportCreateRequest {
    pub url: String,
}

/// Hosts bloqueados cuando `allowed_hosts` esta vacio (anti-SSRF por defecto):
/// loopback, link-local y endpoints de metadata cloud.
const BLOCKED_HOSTS: [&str; 6] = [
    "localhost",
    "127.0.0.1",
    "::1",
    "169.254.169.254",
    "metadata.google.internal",
    "metadata",
];


/// IPv4 no global (fail-closed) con predicados ESTABLES del toolchain fijado
/// (1.99.1): is_global() es E0658 inestable (issue #27709), por eso no se usa.
/// is_private cubre 10/8, 172.16/12, 192.168/16; is_documentation cubre
/// 192.0.2/24, 198.51.100/24, 203.0.113/24.
fn ipv4_is_global(ip: &std::net::Ipv4Addr) -> bool {
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }
    let o = ip.octets();
    // rangos no cubiertos por los predicados estables:
    !((o[0] == 100 && (o[1] & 0xC0) == 0x40) // 100.64.0.0/10 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 asignaciones IETF
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 192.88.99.0/24 relay 6to4 (obsoleto)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // 198.18.0.0/15 benchmarking
        || o[0] >= 240) // 240.0.0.0/4 reserved
}

/// IPv6 no global (fail-closed; predicados estables + rangos extra). El llamador ya resolvio ::ffff:/96
/// via to_ipv4_mapped(); aqui llega el resto.
fn ipv6_is_global(ip6: &std::net::Ipv6Addr) -> bool {
    let s = ip6.segments();
    // ::/96 IPv4-compatible (obsoleto): aplicar las reglas IPv4 a los 32 bits bajos
    if s[0..6].iter().all(|&x| x == 0) {
        let v4 = std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xFF) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xFF) as u8,
        );
        return ipv4_is_global(&v4);
    }
    if ip6.is_unspecified() || ip6.is_loopback() || ip6.is_multicast() {
        return false;
    }
    // U03 f3: NAT64 WKP 64:ff9b::/96 — los 32 bits bajos son IPv4 embebida.
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0) {
        let v4 = std::net::Ipv4Addr::new((s[6] >> 8) as u8, (s[6] & 0xFF) as u8, (s[7] >> 8) as u8, (s[7] & 0xFF) as u8);
        return ipv4_is_global(&v4);
    }
    if (s[0] & 0xFFC0) == 0xFE80 { return false; } // fe80::/10 link-local
    if (s[0] & 0xFE00) == 0xFC00 { return false; } // fc00::/7 ULA
    if (s[0] & 0xFF00) == 0xFF00 { return false; } // ff00::/8 multicast
    if s[0] == 0x2001 && s[1] == 0x0DB8 { return false; } // 2001:db8::/32 doc
    if s[0] == 0x2001 && s[1] == 0x0002 { return false; } // 2001:2::/48 benchmarking
    if s[0] == 0x2001 && (s[1] & 0xFFF0) == 0x0010 { return false; } // 2001:10::/28 ORCHID
    if s[0] == 0x2002 { return false; } // 2002::/16 6to4 (conservador)
    if s[0] == 0x0100 && s[1..].iter().all(|&x| x == 0) { return false; } // 100::/64 discard
    true
}

/// U03 fase 2 (cierre del hueco SSRF, GO TL T6180): regla por defecto cuando
/// `allowed_hosts` esta vacio — solo se aceptan hosts globalmente enrutables.
/// Cubre privados IPv4 (10/8, 172.16/12, 192.168/16, CGNAT 100.64/10),
/// loopback, link-local (169.254/16, fe80::/10), ULA fc00::/7, multicast,
/// reserved, unspecified, IPv4-mapped (::ffff:a.b.c.d -> reglas IPv4) y
/// literales IP no canonicos (decimal 2130706433, hex 0x7f000001, octal)
/// que `Ipv4Addr::from_str` no parsea pero un resolver inet_aton si aceptaria.
fn default_host_block_reason(host: &str) -> Option<String> {
    if BLOCKED_HOSTS.contains(&host) {
        return Some(format!("host '{host}' is blocked"));
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        if !ipv4_is_global(&ip) {
            return Some(format!("ipv4 '{ip}' is not globally routable"));
        }
        return None;
    }
    if let Ok(ip6) = host.parse::<std::net::Ipv6Addr>() {
        if let Some(v4) = ip6.to_ipv4_mapped() {
            if !ipv4_is_global(&v4) {
                return Some(format!("ipv4-mapped '{ip6}' is not globally routable"));
            }
            return None;
        }
        if !ipv6_is_global(&ip6) {
            return Some(format!("ipv6 '{ip6}' is not globally routable"));
        }
        return None;
    }
    let lower = host.to_ascii_lowercase();
    let numeric_ip_like = host.chars().any(|c| c.is_ascii_digit())
        && host.chars().all(|c| c.is_ascii_digit() || c == '.');
    if numeric_ip_like || lower.starts_with("0x") {
        return Some(format!("host '{host}' looks like a non-canonical IP literal"));
    }
    None
}

/// U03 fase 3 (anti-rebinding): clasifica una IP YA RESUELTA por DNS.
/// El validador de URL solo ve el literal del host; un hostname puede resolver
/// a IP privada en el momento del fetch (rebinding / TOCTOU DNS). La fase de
/// fetch DEBE llamar a validate_resolved_addrs con TODAS las IPs de la respuesta
/// y conectar solo a la IP devuelta (pin), con SNI/Host al hostname validado.
/// Puro: sin sockets ni HTTP (gate de fuente intacto), solo std::net.
// Fase 1 inerte (sin fetch): la llamara la fase de fetch (ADR-033); allow(dead_code) hasta entonces.
#[allow(dead_code)]
pub(crate) fn resolved_addr_block_reason(addr: &std::net::IpAddr) -> Option<String> {
    match addr {
        std::net::IpAddr::V4(v4) => {
            if ipv4_is_global(v4) { None } else { Some(format!("resolved ipv4 '{v4}' is not globally routable")) }
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return if ipv4_is_global(&v4) { None } else { Some(format!("resolved ipv4-mapped '{v6}' is not globally routable")) };
            }
            let s = v6.segments();
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0) {
                let v4 = std::net::Ipv4Addr::new((s[6] >> 8) as u8, (s[6] & 0xFF) as u8, (s[7] >> 8) as u8, (s[7] & 0xFF) as u8);
                return if ipv4_is_global(&v4) { None } else { Some(format!("resolved nat64 '{v6}' embeds non-global ipv4 '{v4}'")) };
            }
            if ipv6_is_global(v6) { None } else { Some(format!("resolved ipv6 '{v6}' is not globally routable")) }
        }
    }
}

/// Valida el conjunto de IPs resueltas para `host` ANTES de conectar.
/// Falla cerrado si el conjunto es vacio o si ALGUNA IP no es global
/// (rebinding: no basta con que una sea buena). Devuelve la IP a pinearse.
// Fase 1 inerte (sin fetch): la llamara la fase de fetch (ADR-033); allow(dead_code) hasta entonces.
#[allow(dead_code)]
pub(crate) fn validate_resolved_addrs(host: &str, addrs: &[std::net::IpAddr]) -> Result<std::net::IpAddr, String> {
    let host = host.strip_suffix('.').unwrap_or(host); // trailing dot
    if addrs.is_empty() {
        return Err(format!("host '{host}' resolved to no addresses"));
    }
    for a in addrs {
        if let Some(reason) = resolved_addr_block_reason(a) {
            return Err(format!("host '{host}': {reason}"));
        }
    }
    Ok(addrs[0])
}

/// Valida la URL en fase 1. Devuelve (url normalizada, host en minusculas).
/// Solo se acepta `https://`, se rechaza userinfo (`user:pass@host`) y, con
/// `allowed_hosts` vacio, cualquier host local/link-local/metadata.
fn validate_repo_url(raw: &str, allowed_hosts: &[String]) -> Result<(String, String), String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("empty url".to_string());
    }
    if url.len() > 2048 {
        return Err("url too long".to_string());
    }
    if url
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\\' | '<' | '>' | ' '))
    {
        return Err("url contains invalid characters".to_string());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "only https:// urls are accepted".to_string())?;
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("missing host".to_string());
    }
    if authority.contains('@') {
        return Err("userinfo in url is rejected".to_string());
    }
    let (host_raw, port) = if let Some(inner) = authority.strip_prefix('[') {
        let end = inner
            .find(']')
            .ok_or_else(|| "invalid ipv6 literal".to_string())?;
        let tail = &inner[end + 1..];
        let port = tail.strip_prefix(':').unwrap_or("");
        (inner[..end].to_string(), port.to_string())
    } else {
        match authority.find(':') {
            Some(i) => (authority[..i].to_string(), authority[i + 1..].to_string()),
            None => (authority.to_string(), String::new()),
        }
    };
    if !port.is_empty() && !port.chars().all(|c| c.is_ascii_digit()) {
        return Err("invalid port".to_string());
    }
    let host = host_raw.to_lowercase();
    if host.is_empty() {
        return Err("missing host".to_string());
    }
    if !allowed_hosts.is_empty() {
        if !allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
            return Err(format!("host '{host}' is not in repo_import.allowed_hosts"));
        }
    } else {
        if let Some(reason) = default_host_block_reason(&host) {
            return Err(reason);
        }
    }
    Ok((url.to_string(), host))
}

/// Id determinista de la mision: `import-<slug>-<hash8(url)>`. Misma URL =>
/// misma id => idempotencia por clave primaria.
fn mission_id(url: &str, host: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    let hash8: String = format!("{:x}", digest).chars().take(8).collect();
    let after_scheme = url.strip_prefix("https://").unwrap_or(url);
    let pathish = after_scheme.strip_prefix(host).unwrap_or(after_scheme);
    let mut slug: String = format!("{host}{pathish}")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(24)
        .collect();
    if slug.is_empty() {
        slug = "repo".to_string();
    }
    format!("import-{slug}-{hash8}")
}

fn mission_json(id: &str, meta: &serde_json::Value, created_at: &str, agent_id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "url": meta.get("url").cloned().unwrap_or_default(),
        "host": meta.get("host").cloned().unwrap_or_default(),
        "state": meta.get("state").cloned().unwrap_or_else(|| serde_json::json!(STATE_CUARENTENA)),
        "created_at": meta.get("created_at").cloned().unwrap_or_else(|| serde_json::json!(created_at)),
        "created_by": meta.get("created_by").cloned().unwrap_or_else(|| serde_json::json!(agent_id)),
    })
}

fn disabled_response() -> axum::response::Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": "repo_import is disabled (opt-in, ADR-033 decision 5)" })),
    )
        .into_response()
}

fn agent_id_from(headers: &HeaderMap) -> String {
    crate::transport::http::auth::current_bound_agent_id()
        .or_else(|| {
            headers
                .get("x-agent-id")
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Core compartido REST+MCP (U03 fase MCP): valida la URL y crea/lee la
/// misión en cuarentena. Devuelve (status_http, json) o (status_http, error).
/// Fase 1 inerte: solo persiste el nodo; no clona, no descarga, no ejecuta.
pub(crate) async fn create_repo_import_mission(
    silva: &Arc<crate::memory::silva::SilvaDB>,
    enabled: bool,
    allowed_hosts: &[String],
    raw_url: &str,
    agent_id: &str,
    origin: &str,
) -> Result<(u16, serde_json::Value), (u16, String)> {
    if !enabled {
        return Err((
            403,
            "repo_import is disabled (opt-in, ADR-033 decision 5)".to_string(),
        ));
    }
    let (url, host) = validate_repo_url(raw_url, allowed_hosts).map_err(|e| (400, e))?;
    let id = mission_id(&url, &host);
    let now = chrono::Utc::now().to_rfc3339();

    let conn_guard = silva.conn_lock();
    let conn = conn_guard.lock().await;

    let existing: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, metadata, created_at FROM nodes WHERE id = ?1 AND type = ?2",
            params![id, MISSION_TYPE],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if let Some((eid, emeta, ecreated)) = existing {
        let meta: serde_json::Value = serde_json::from_str(&emeta).unwrap_or_default();
        let eagent = meta
            .get("created_by")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        return Ok((200, mission_json(&eid, &meta, &ecreated, &eagent)));
    }

    let metadata = serde_json::json!({
        "kind": MISSION_TYPE,
        "url": url,
        "host": host,
        "state": STATE_CUARENTENA,
        "created_at": now,
        "created_by": agent_id,
    });
    let content = format!("repo-import mission ({STATE_CUARENTENA}): {url}");
    let content_hash = format!("{:x}", Sha256::digest(url.as_bytes()));
    if let Err(e) = conn.execute(
        "INSERT INTO nodes (id, type, content, metadata, content_hash, lifecycle_state) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'active')",
        params![id, MISSION_TYPE, content, metadata.to_string(), content_hash],
    ) {
        return Err((500, e.to_string()));
    }
    drop(conn);

    crate::transport::server::handler_do::audit::audit_or_warn(
        "repo_import.create",
        "repo_import",
        origin,
        agent_id,
        true,
        &format!("{STATE_CUARENTENA} url={url}"),
        0,
        false,
    );
    tracing::info!("[REPO_IMPORT] mision {id} en {STATE_CUARENTENA} creada por {agent_id} via {origin}");

    Ok((201, mission_json(&id, &metadata, &now, agent_id)))
}

/// POST /api/v1/repo-import — crea la misión en cuarentena (fase 1).
/// Idempotente: misma URL => 200 con la misión existente; nueva => 201.
pub async fn repo_import_create_handler(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<RepoImportCreateRequest>,
) -> impl IntoResponse {
    let (enabled, allowed_hosts) = {
        let cfg = state.config.read().await;
        (cfg.repo_import.enabled, cfg.repo_import.allowed_hosts.clone())
    };
    let agent_id = agent_id_from(&headers);
    match create_repo_import_mission(
        &state.silva,
        enabled,
        &allowed_hosts,
        &req.url,
        &agent_id,
        "POST /api/v1/repo-import",
    )
    .await
    {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            Json(body),
        )
            .into_response(),
        Err((status, e)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// GET /api/v1/repo-import — lista misiones (solo lectura).
pub async fn repo_import_list_handler(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    let enabled = { state.config.read().await.repo_import.enabled };
    if !enabled {
        return disabled_response();
    }
    let conn_guard = state.silva.conn_lock();
    let conn = conn_guard.lock().await;
    let mut stmt = match conn.prepare(
        "SELECT id, metadata, created_at FROM nodes WHERE type = ?1 ORDER BY created_at DESC LIMIT 100",
    ) {
        Ok(s) => s,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
        }
    };
    let mut missions = Vec::new();
    if let Ok(rows) = stmt.query_map(params![MISSION_TYPE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        for row in rows.flatten() {
            let (id, meta_str, created) = row;
            let meta: serde_json::Value = serde_json::from_str(&meta_str).unwrap_or_default();
            let agent = meta.get("created_by").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
            missions.push(mission_json(&id, &meta, &created, &agent));
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "count": missions.len(), "missions": missions })),
    )
        .into_response()
}

/// GET /api/v1/repo-import/{id} — detalle de una mision. 404 si no existe.
/// En fase 1 `cuarentena` es el unico estado; cualquier intento de
/// transicion cae en 405 porque la ruta solo admite GET.
pub async fn repo_import_get_handler(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let enabled = { state.config.read().await.repo_import.enabled };
    if !enabled {
        return disabled_response();
    }
    let conn_guard = state.silva.conn_lock();
    let conn = conn_guard.lock().await;
    let found: Option<(String, String)> = conn
        .query_row(
            "SELECT metadata, created_at FROM nodes WHERE id = ?1 AND type = ?2",
            params![id, MISSION_TYPE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    match found {
        Some((meta_str, created)) => {
            let meta: serde_json::Value = serde_json::from_str(&meta_str).unwrap_or_default();
            let agent = meta.get("created_by").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
            (StatusCode::OK, Json(mission_json(&id, &meta, &created, &agent))).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown repo_import mission '{id}'") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{resolved_addr_block_reason, validate_repo_url, validate_resolved_addrs};

    #[test]
    fn accepts_https_and_extracts_host() {
        let (url, host) = validate_repo_url("https://github.com/org/repo.git", &[]).unwrap();
        assert_eq!(url, "https://github.com/org/repo.git");
        assert_eq!(host, "github.com");
    }

    #[test]
    fn rejects_non_https_userinfo_and_local() {
        assert!(validate_repo_url("file:///etc/passwd", &[]).is_err());
        assert!(validate_repo_url("http://github.com/x", &[]).is_err());
        assert!(validate_repo_url("git@github.com:org/repo.git", &[]).is_err());
        assert!(validate_repo_url("https://user:pass@github.com/x", &[]).is_err());
        assert!(validate_repo_url("https://127.0.0.1/x", &[]).is_err());
        assert!(validate_repo_url("https://localhost/x", &[]).is_err());
        assert!(validate_repo_url("https://[::1]/x", &[]).is_err());
        assert!(validate_repo_url("https://169.254.169.254/x", &[]).is_err());
    }

    #[test]
    fn f3_resolved_global_set_is_approved_and_pinned() {
        let ips: Vec<std::net::IpAddr> = vec!["8.8.8.8".parse().unwrap(), "2606:4700:4700::1111".parse().unwrap()];
        let pin = validate_resolved_addrs("example.com", &ips).expect("conjunto global aprobado");
        assert_eq!(pin, ips[0], "el pin es la primera IP aprobada");
    }

    #[test]
    fn f3_resolved_any_private_ip_rejects_whole_set() {
        let ips: Vec<std::net::IpAddr> = vec!["93.184.216.34".parse().unwrap(), "192.168.1.1".parse().unwrap()];
        let err = validate_resolved_addrs("attacker.example", &ips).unwrap_err();
        assert!(err.contains("not globally routable"), "{err}");
    }

    #[test]
    fn f3_resolved_mapped_nat64_linklocal_rejected() {
        for bad in ["::ffff:10.0.0.1", "64:ff9b::a00:1", "fe80::1"] {
            let ip: std::net::IpAddr = bad.parse().unwrap();
            let reason = resolved_addr_block_reason(&ip).unwrap_or_else(|| panic!("{bad} debe rechazarse"));
            assert!(reason.contains("not globally routable") || reason.contains("embeds non-global"), "{bad}: {reason}");
        }
    }

    #[test]
    fn f3_resolved_empty_fails_closed_and_trailing_dot_ok() {
        assert!(validate_resolved_addrs("example.com.", &[]).is_err());
        let ips: Vec<std::net::IpAddr> = vec!["1.1.1.1".parse().unwrap()];
        assert!(validate_resolved_addrs("example.com.", &ips).is_ok(), "trailing dot no rompe");
    }

    #[test]
    fn default_blocks_private_linklocal_mapped_and_noncanonical() {
        for bad in [
            "https://10.0.0.5/x",
            "https://172.16.0.1/x",
            "https://172.31.255.255/x",
            "https://192.168.1.1/x",
            "https://100.64.0.1/x",
            "https://0.0.0.0/x",
            "https://224.0.0.1/x",
            "https://255.255.255.255/x",
            "https://192.0.2.1/x",
            "https://[fe80::1]/x",
            "https://[fe80::]/x",
            "https://[fc00::1]/x",
            "https://[ff02::1]/x",
            "https://[2001:db8::1]/x",
            "https://[::]/x",
            "https://[::ffff:169.254.169.254]/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "https://2130706433/x",
            "https://0x7f000001/x",
            "https://0177.0.0.1/x",
            "https://[::127.0.0.1]/x",
            "https://[::10.0.0.1]/x",
        ] {
            assert!(validate_repo_url(bad, &[]).is_err(), "{bad} debio ser rechazada");
        }
    }

    #[test]
    fn default_allows_global_ips_and_names() {
        for ok in [
            "https://8.8.8.8/x",
            "https://1.1.1.1/x",
            "https://[2606:4700:4700::1111]/x",
            "https://github.com/org/repo.git",
            "https://gitlab.com/a/b",
        ] {
            assert!(
                validate_repo_url(ok, &[]).is_ok(),
                "{ok} debio ser aceptada: {:?}",
                validate_repo_url(ok, &[])
            );
        }
    }

    #[test]
    fn allowed_hosts_restricts_and_can_whitelist_local_for_tests() {
        let allow = vec!["example.com".to_string()];
        assert!(validate_repo_url("https://example.com/a", &allow).is_ok());
        assert!(validate_repo_url("https://github.com/a", &allow).is_err());
        let allow_local = vec!["127.0.0.1".to_string()];
        assert!(validate_repo_url("https://127.0.0.1:9999/a", &allow_local).is_ok());
    }
}
