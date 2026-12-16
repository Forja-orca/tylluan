//! Pentest C/A (DOS + federación): límites compartidos.
//!
//! Un solo sitio para: truncado UTF-8 seguro (C-01, con `panic="abort"` un
//! slicing por byte en frontera de carácter mata el kernel entero), cliente
//! HTTP saliente con timeout y sin redirecciones automáticas (C-05/A-14:
//! un peer no puede redirigir nuestro bearer a otro host), lectura de
//! respuestas con cota por chunks (C-05) y validación de URLs/direcciones
//! de peer (A-14/A-15).

use std::net::IpAddr;
use std::time::Duration;

/// C-01: prefijo de `s` de como mucho `max_bytes` bytes sin partir un
/// carácter UTF-8. Sustituye a `&s[..n]`, que panica (y con
/// `panic = "abort"` aborta el proceso) si `n` cae dentro de un carácter
/// multibyte controlado por el llamante (p. ej. `a` + `á`×40, byte 80).
pub fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// C-03: clave de mapa acotada sin colisiones por prefijo: si `s` supera
/// `max_bytes` se guarda su SHA-256 hex (64 chars), no un truncado que
/// haría compartir entrada a dos claves con el mismo prefijo.
pub fn bounded_key(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        s.to_string()
    } else {
        use sha2::{Digest, Sha256};
        format!("h:{:x}", Sha256::digest(s.as_bytes()))
    }
}

/// C-05: cliente saliente con timeout total y de conexión, y SIN seguir
/// redirecciones: quien manda un bearer a un peer no debe poder ser
/// redirigido (302) a loopback/LAN/metadata con la credencial puesta
/// (A-14). Si la construcción falla se devuelve un cliente por defecto
/// solo como último recurso; los llamantes además acotan la respuesta.
pub fn outbound_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// C-05: lee el cuerpo por chunks con cota dura. `resp.bytes()`/`.json()`/
/// `.text()` sin cota cargan en memoria lo que un peer/servidor hostil
/// quiera mandar dentro del timeout (en LAN, GBs en segundos).
pub async fn read_body_capped(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length()
        && len > cap as u64
    {
        return Err(format!("response body exceeds {cap} bytes"));
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(format!("response body exceeds {cap} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Igual que [`read_body_capped`] parseando JSON desde los bytes acotados.
pub async fn read_json_capped(resp: reqwest::Response, cap: usize) -> Result<serde_json::Value, String> {
    let bytes = read_body_capped(resp, cap).await?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// ¿Es una IP a la que un destino *anunciado por un peer* no debe apuntar
/// nunca sin que el operador lo haya configurado explícitamente como local?
/// Loopback, privada, link-local (metadata), CGNAT, multicast, no
/// especificada, broadcast, documentación, benchmarking, reservada y
/// 0.0.0.0/8 (en Linux `0.x.y.z` enruta a local, A-19). IPv6: ULA,
/// link-local, site-local fec0::/10, multicast y mapeadas por su IPv4.
pub fn ip_is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 0 // 0.0.0.0/8 "this host on this network" (A-19)
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64/10 CGNAT
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18/15 benchmarking
                || o[0] >= 240 // 240/4 reservado
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            if let Some(v4) = v6.to_ipv4() {
                return ip_is_non_public(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            if seg[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                let o = v6.octets();
                return ip_is_non_public(IpAddr::V4(std::net::Ipv4Addr::new(o[12], o[13], o[14], o[15])));
            }
            if seg[0] == 0x2002 {
                let o = v6.octets();
                return ip_is_non_public(IpAddr::V4(std::net::Ipv4Addr::new(o[2], o[3], o[4], o[5])));
            }
            let first = seg[0];
            (first & 0xfe00) == 0xfc00 // fc00::/7 unique-local
                || (first & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (first & 0xffc0) == 0xfec0 // fec0::/10 site-local (A-19)
                || seg[..2] == [0x2001, 0x0db8] // documentación
        }
    }
}

fn host_is_non_public(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") || bare.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    bare.parse::<IpAddr>().map(ip_is_non_public).unwrap_or(false)
}

/// A-14: valida la URL *configurada por el operador* para un peer.
/// Esquema http/https, host presente, sin userinfo (truco
/// `http://esperado@atacante/`), sin fragmento y sin query. El operador
/// puede apuntar a loopback/LAN a propósito (federación local / red de
/// cuidado): eso es el "peer local explícito" y se respeta aquí; lo que
/// no se respeta es que el peer *anuncie* después otro destino interno
/// (ver [`validate_external_address`]).
pub fn validate_peer_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|e| format!("invalid peer url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("peer url scheme '{}' not allowed (http/https only)", parsed.scheme()));
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err("peer url has no host".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("peer url must not contain userinfo".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("peer url must not contain a fragment".to_string());
    }
    if parsed.query().is_some() {
        return Err("peer url must not contain a query string".to_string());
    }
    Ok(())
}

/// ¿El operador configuró este peer como local/LAN explícitamente?
/// (host loopback/privado en `peer.url`, o `localhost`).
pub fn peer_url_is_explicitly_local(url: &str) -> bool {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| host_is_non_public(h)))
        .unwrap_or(false)
}

/// A-14: valida un `external_address` anunciado por el peer (autoridad
/// `host:puerto`, sin esquema: así lo produce STUN y así se consume como
/// `http://{addr}/...`). Se rechaza cualquier cosa que no sea exactamente
/// host:puerto — userinfo (`a@b`), fragmento (`#`), ruta/query, esquema
/// incrustado — y cualquier destino no público (loopback/LAN/metadata)
/// salvo que el operador ya hubiera configurado el peer como local
/// explícito en su URL. Sin esto, un peer aprobado (o un MITM en el fetch
/// de identidad por HTTP) redirige el sync con bearer a servicios
/// internos de la víctima (SSRF + fuga de token).
pub fn validate_external_address(addr: &str, peer_configured_url: &str) -> Result<String, String> {
    let addr = addr.trim();
    if addr.is_empty() || addr.len() > 255 {
        return Err("external_address empty or too long".to_string());
    }
    if addr.chars().any(|c| c.is_whitespace() || c.is_control())
        || addr.contains('@')
        || addr.contains('#')
        || addr.contains('/')
        || addr.contains('?')
        || addr.contains('\\')
    {
        return Err("external_address must be exactly host:port (no userinfo/fragment/path)".to_string());
    }
    // Parsear como URL para reutilizar la validación de autoridad/puerto.
    let parsed = reqwest::Url::parse(&format!("http://{addr}"))
        .map_err(|e| format!("invalid external_address: {e}"))?;
    let host = parsed.host_str().ok_or("external_address has no host")?;
    if host.is_empty() || parsed.port().is_none() {
        return Err("external_address must include host and port".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err("external_address must not contain userinfo/fragment".to_string());
    }
    if host_is_non_public(host) && !peer_url_is_explicitly_local(peer_configured_url) {
        return Err(format!(
            "external_address host '{host}' is not public and the peer was not configured as local"
        ));
    }
    // Devolver la autoridad normalizada (host:puerto), nunca la cruda.
    Ok(format!("{}:{}", host, parsed.port().unwrap()))
}

/// A-15: entropía mínima del token de peer al darlo de alta/aprobarlo.
/// 32 caracteres con variedad real: un token corto o repetido es
/// adivinable online contra sync/receive|export. Los tokens ya guardados
/// en DB no se invalidan (compatibilidad), pero quedan rate-limitados y
/// comparados en tiempo constante; al rotarlos se exige esto.
pub fn validate_peer_token(token: &str) -> Result<(), String> {
    let token = token.trim();
    if token == "mdns-auto" {
        return Err("auth_token 'mdns-auto' is not a credential".to_string());
    }
    if token.chars().count() < 32 {
        return Err("auth_token must be at least 32 characters (generate a random secret)".to_string());
    }
    let distinct: std::collections::HashSet<char> = token.chars().collect();
    if distinct.len() < 10 {
        return Err("auth_token has too little variety (generate a random secret)".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c01_truncate_never_splits_utf8() {
        // Payload exacto del pentest: el byte 80 cae dentro de la última 'á'.
        let payload = format!("a{}", "á".repeat(40));
        assert_eq!(payload.len(), 81);
        assert_eq!(truncate_bytes(&payload, 80).len(), 79);
        // Fronteras 120 y 8192 con multibyte a caballo.
        let p120 = format!("{}á{}", "a".repeat(119), "b".repeat(10));
        assert_eq!(truncate_bytes(&p120, 120).len(), 119);
        let p8192 = format!("{}á{}", "a".repeat(8191), "b".repeat(10));
        assert_eq!(truncate_bytes(&p8192, 8192).len(), 8191);
        // Emoji de 4 bytes y casos borde.
        assert_eq!(truncate_bytes("🦉🦉🦉", 5), "🦉");
        assert_eq!(truncate_bytes("hola", 80), "hola");
        assert_eq!(truncate_bytes("á", 1), "");
        assert_eq!(truncate_bytes("", 80), "");
    }

    #[test]
    fn a19_non_public_covers_zero_slash8_multicast_sitelocal() {
        for ip in ["0.0.0.1", "0.1.2.3", "127.0.0.1", "10.0.0.1", "169.254.169.254",
                   "224.0.0.1", "100.64.0.1", "192.0.2.1", "240.0.0.1"] {
            assert!(ip_is_non_public(ip.parse().unwrap()), "{ip} debe bloquearse");
        }
        for ip in ["::1", "ff02::1", "fec0::1", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "::ffff:0.0.0.1"] {
            assert!(ip_is_non_public(ip.parse().unwrap()), "{ip} debe bloquearse");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(!ip_is_non_public(ip.parse().unwrap()), "{ip} es público");
        }
    }

    #[test]
    fn a14_peer_url_rejects_userinfo_fragment_scheme() {
        assert!(validate_peer_url("http://127.0.0.1:3040").is_ok());
        assert!(validate_peer_url("https://peer.example:47004").is_ok());
        assert!(validate_peer_url("http://user:pass@peer.example").is_err());
        assert!(validate_peer_url("http://peer.example@evil.example").is_err());
        assert!(validate_peer_url("http://peer.example/#frag").is_err());
        assert!(validate_peer_url("http://peer.example/?x=1").is_err());
        assert!(validate_peer_url("file:///etc/passwd").is_err());
        assert!(validate_peer_url("peer.example:47004").is_err());
    }

    #[test]
    fn a14_external_address_no_ssrf_to_loopback() {
        let public_peer = "https://peer.example:47004";
        assert_eq!(
            validate_external_address("203.0.113.9:47004", public_peer).unwrap_err().contains("not public"),
            true,
            "203.0.113.0/24 es documentación: no público"
        );
        assert!(validate_external_address("8.8.8.8:47004", public_peer).is_ok());
        // SSRF clásico: peer público anuncia loopback/LAN/metadata.
        for evil in ["127.0.0.1:47004", "10.0.0.5:80", "169.254.169.254:80", "0.0.0.1:47004",
                     "localhost:47004", "[::1]:47004"] {
            assert!(validate_external_address(evil, public_peer).is_err(), "{evil}");
        }
        // Trucos de autoridad.
        for evil in ["user@8.8.8.8:80", "8.8.8.8:80#frag", "8.8.8.8:80/path", "8.8.8.8",
                     "http://8.8.8.8:80", "8.8.8.8:99999", "8.8.8.8:80?x=1"] {
            assert!(validate_external_address(evil, public_peer).is_err(), "{evil}");
        }
        // Peer local explícito (operador lo configuró en LAN): se respeta.
        assert!(validate_external_address("192.168.1.50:47004", "http://192.168.1.50:47004").is_ok());
        assert!(validate_external_address("127.0.0.1:3040", "http://127.0.0.1:3040").is_ok());
    }

    #[test]
    fn a15_peer_token_min_entropy() {
        assert!(validate_peer_token("tok").is_err());
        assert!(validate_peer_token("mdns-auto").is_err());
        assert!(validate_peer_token(&"a".repeat(64)).is_err());
        assert!(validate_peer_token("0123456789abcdef0123456789abcdef").is_ok());
    }
}
