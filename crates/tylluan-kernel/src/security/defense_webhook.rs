//! Oleada 5 D: canal externo de aviso al operador (webhook saliente).
//!
//! Apagado por defecto y decisión del operador en `[defense]` de
//! tylluan.toml: `aviso_webhook_activo`, `aviso_webhook_url`,
//! `aviso_webhook_secreto` (opcional, firma HMAC-SHA256) y
//! `aviso_webhook_permitir_loopback` (solo para un receptor en esta
//! misma máquina, p. ej. un puente local a tu mensajería).
//!
//! Guardia SSRF determinista, sin excepciones silenciosas:
//! - Solo `https` hacia destinos públicos; `http` solo a loopback y
//!   solo si el operador encendió `aviso_webhook_permitir_loopback`.
//! - Sin usuario/contraseña en la URL ni fragmento.
//! - El nombre se resuelve ANTES de conectar y TODAS las direcciones
//!   deben ser aceptables; la conexión se fija a una dirección ya
//!   validada (sin ventana de DNS-rebinding entre validar y conectar).
//! - Redirecciones NO seguidas: un 3xx es error, nunca un salto a un
//!   destino interno.
//! - Direcciones privadas, de enlace local (incluida la metadata
//!   169.254.169.254), CGNAT, reservadas y de documentación: denegadas.
//!
//! Payload mínimo firmado: tipo, id de incidente, severidad, confianza,
//! estado y hora. Nunca actor, sesión, contenido, URL ni secreto. El
//! detalle vive en el panel local del operador. Reintento acotado
//! (3 intentos) y último resultado visible en el estado de defensa,
//! sin URL ni secreto.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::defense_shell::DefenseConfig;

type HmacSha256 = Hmac<Sha256>;

const MAX_ATTEMPTS: u32 = 3;
/// Cota anti-flood del disparo automático (revisión oleada 5, Baja-4):
/// incidentes nuevos sin límite de tasa no pueden convertirse en una
/// ráfaga sin fin de POST (con reintentos) contra el destino del
/// operador. Presupuesto: 12 avisos/minuto y 4 en vuelo a la vez; el
/// exceso se descarta y queda nombrado en el último envío, nunca se
/// encola sin cota. El envío manual de prueba del operador
/// (`send_now` directo) no pasa por esta cota: es una acción suya.
const FLOOD_MAX_PER_MINUTE: usize = 12;
const FLOOD_WINDOW: Duration = Duration::from_secs(60);
const FLOOD_MAX_IN_FLIGHT: usize = 4;
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(400), Duration::from_millis(1_200)];

/// Último resultado de envío, para el panel. Sin URL ni secreto.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeliveryStatus {
    pub at: u64,
    pub ok: bool,
    pub intentos: u32,
    pub detalle: String,
}

fn last_delivery() -> &'static Mutex<Option<DeliveryStatus>> {
    static LAST: OnceLock<Mutex<Option<DeliveryStatus>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

fn record(status: DeliveryStatus) {
    if let Ok(mut slot) = last_delivery().lock() {
        *slot = Some(status);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// ¿Es una dirección pública de verdad? Todo lo demás (privada,
/// loopback, enlace local/metadata, CGNAT, reservada, documentación,
/// multicast) no es destino válido de un aviso externo.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0 // "esta red" 0.0.0.0/8
        || a == 10 // privada
        || a == 127 // loopback
        || (a == 169 && b == 254) // enlace local + metadata nube
        || (a == 172 && (16..=31).contains(&b)) // privada
        || (a == 192 && b == 168) // privada
        || (a == 100 && (64..=127).contains(&b)) // CGNAT (incl. metadata 100.100.100.200)
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 especial
        || (a == 192 && b == 0 && c == 2) // TEST-NET-1
        || (a == 198 && b == 51 && c == 100) // TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // TEST-NET-3
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 224) // multicast + reservado + broadcast
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let seg = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg[0] & 0xffc0) == 0xfe80 // enlace local fe80::/10
        || (seg[0] & 0xfe00) == 0xfc00 // única local fc00::/7 (incl. fd00:ec2::254)
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentación
        || seg[0] == 0x0100 // descarte 100::/64 aprox. (primer segmento)
        || (seg[0] & 0xe000) != 0x2000) // fuera de global unicast 2000::/3
}

/// URL ya parseada y con la forma validada (sin resolver DNS todavía).
#[derive(Debug)]
pub struct CheckedUrl {
    pub url: reqwest::Url,
    pub host: String,
    pub port: u16,
    pub literal_ip: Option<IpAddr>,
}

/// Validación de forma + destino literal. La resolución DNS y su
/// guardia van en `resolve_checked`, justo antes de conectar.
pub fn check_url(raw: &str, permitir_loopback: bool) -> Result<CheckedUrl, String> {
    if raw.len() > 2_048 {
        return Err("aviso denegado: URL demasiado larga".into());
    }
    let url = reqwest::Url::parse(raw)
        .map_err(|_| "aviso denegado: la URL del webhook no es válida".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "aviso denegado: la URL no puede llevar usuario ni contraseña; usa aviso_webhook_secreto para firmar"
                .into(),
        );
    }
    if url.fragment().is_some() {
        return Err("aviso denegado: la URL no puede llevar fragmento (#...)".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "aviso denegado: la URL no tiene destino".to_string())?
        .to_string();
    let literal_ip = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .ok();
    let es_loopback = literal_ip.map(|ip| ip.is_loopback()).unwrap_or(false)
        || host.eq_ignore_ascii_case("localhost");
    match url.scheme() {
        "https" => {}
        "http" if permitir_loopback && es_loopback => {}
        "http" => {
            return Err(
                "aviso denegado: http solo vale hacia esta misma máquina con aviso_webhook_permitir_loopback = true; fuera, usa https"
                    .into(),
            )
        }
        _ => return Err("aviso denegado: solo se acepta https (o http a loopback si lo permites)".into()),
    }
    if es_loopback && !permitir_loopback {
        return Err(
            "aviso denegado: el destino es esta misma máquina (loopback) y aviso_webhook_permitir_loopback está apagado"
                .into(),
        );
    }
    if let Some(ip) = literal_ip
        && !ip.is_loopback()
        && !is_public_ip(ip)
    {
        return Err(
            "aviso denegado: el destino es una dirección interna o de metadata, nunca se avisa ahí"
                .into(),
        );
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "aviso denegado: puerto desconocido".to_string())?;
    Ok(CheckedUrl { url, host, port, literal_ip })
}

/// Resuelve y exige que TODAS las direcciones sean aceptables; devuelve
/// la dirección validada a la que se fijará la conexión.
async fn resolve_checked(checked: &CheckedUrl, permitir_loopback: bool) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = match checked.literal_ip {
        Some(ip) => vec![SocketAddr::new(ip, checked.port)],
        None => tokio::net::lookup_host((checked.host.as_str(), checked.port))
            .await
            .map_err(|_| "aviso no enviado: no se pudo resolver el destino".to_string())?
            .collect(),
    };
    if addrs.is_empty() {
        return Err("aviso no enviado: el destino no resolvió a ninguna dirección".into());
    }
    for addr in &addrs {
        let ip = addr.ip();
        let aceptable = is_public_ip(ip) || (permitir_loopback && ip.is_loopback());
        if !aceptable {
            return Err(
                "aviso denegado: el destino resuelve a una dirección interna o de metadata, nunca se avisa ahí"
                    .into(),
            );
        }
    }
    Ok(addrs[0])
}

/// Firma HMAC-SHA256 del cuerpo exacto que viaja. El secreto nunca viaja.
pub fn sign_body(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC acepta cualquier longitud de clave");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256={hex}")
}

/// Estado llano para el panel/estado de defensa: sin URL ni secreto.
pub fn status_json(cfg: &DefenseConfig) -> serde_json::Value {
    let destino = match cfg.aviso_webhook_url.as_deref() {
        None => "sin-configurar",
        Some(raw) => match check_url(raw, cfg.aviso_webhook_permitir_loopback) {
            Ok(c) if c.literal_ip.map(|ip| ip.is_loopback()).unwrap_or(false)
                || c.host.eq_ignore_ascii_case("localhost") =>
            {
                "esta-maquina-loopback"
            }
            Ok(_) => "externo-https",
            Err(_) => "invalido-o-denegado",
        },
    };
    let ultimo = last_delivery()
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .and_then(|s| serde_json::to_value(s).ok());
    serde_json::json!({
        "activo": cfg.aviso_webhook_activo,
        "configurado": cfg.aviso_webhook_url.is_some(),
        "firmado": cfg.aviso_webhook_secreto.is_some(),
        "permitir_loopback": cfg.aviso_webhook_permitir_loopback,
        "destino_tipo": destino,
        "ultimo_envio": ultimo,
        "nota": "Apagado por defecto. Se enciende solo en tylluan.toml [defense]: aviso_webhook_activo, aviso_webhook_url (https) y aviso_webhook_secreto opcional para firmar. El aviso lleva solo id, severidad, confianza, estado y hora del incidente; el detalle queda en este panel. La URL y el secreto nunca se muestran aquí.",
    })
}

/// Envío real con reintento acotado. Devuelve el resultado llano y lo
/// deja registrado como último envío. Los errores nunca contienen la
/// URL ni el secreto.
pub async fn send_now(
    cfg: &DefenseConfig,
    payload: &serde_json::Value,
) -> Result<DeliveryStatus, String> {
    send_with_delays(cfg, payload, &RETRY_DELAYS).await
}

async fn send_with_delays(
    cfg: &DefenseConfig,
    payload: &serde_json::Value,
    delays: &[Duration],
) -> Result<DeliveryStatus, String> {
    let fail = |intentos: u32, detalle: String| {
        let status = DeliveryStatus { at: now_secs(), ok: false, intentos, detalle };
        record(status.clone());
        Err(status.detalle)
    };
    if !cfg.aviso_webhook_activo {
        return fail(0, "aviso no enviado: el webhook está apagado (aviso_webhook_activo = false)".into());
    }
    let Some(raw_url) = cfg.aviso_webhook_url.as_deref() else {
        return fail(0, "aviso no enviado: falta aviso_webhook_url en [defense]".into());
    };
    let checked = match check_url(raw_url, cfg.aviso_webhook_permitir_loopback) {
        Ok(c) => c,
        Err(e) => return fail(0, e),
    };
    let pinned = match resolve_checked(&checked, cfg.aviso_webhook_permitir_loopback).await {
        Ok(a) => a,
        Err(e) => return fail(0, e),
    };
    let mut builder = reqwest::Client::builder()
        // M-1: sin proxy del sistema/entorno. Con HTTPS_PROXY presente,
        // reqwest saldría por el proxy y este resolvería el nombre por
        // su cuenta: la conexión fijada a la dirección validada (anti
        // DNS-rebinding) dejaría de ser cierta y un loopback permitido
        // podría acabar en la máquina del proxy.
        .no_proxy()
        .timeout(ATTEMPT_TIMEOUT)
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("tylluan-defense-webhook");
    if checked.literal_ip.is_none() {
        // Conexión fijada a la dirección ya validada: el nombre no se
        // vuelve a resolver entre la guardia y el socket.
        builder = builder.resolve(&checked.host, pinned);
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(_) => return fail(0, "aviso no enviado: no se pudo preparar la conexión".into()),
    };
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    let mut ultimo_error = "sin intentos".to_string();
    for intento in 1..=MAX_ATTEMPTS {
        let mut req = client
            .post(checked.url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("X-Tylluan-Evento", "incidente-defensa")
            .body(body.clone());
        if let Some(secret) = cfg.aviso_webhook_secreto.as_deref() {
            req = req.header("X-Tylluan-Firma", sign_body(secret, body.as_bytes()));
        }
        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if (200..300).contains(&code) {
                    let status = DeliveryStatus {
                        at: now_secs(),
                        ok: true,
                        intentos: intento,
                        detalle: format!("aviso entregado (HTTP {code})"),
                    };
                    record(status.clone());
                    return Ok(status);
                }
                ultimo_error = if (300..400).contains(&code) {
                    format!("el destino respondió una redirección (HTTP {code}) y no se sigue: apunta la URL al destino final")
                } else {
                    format!("el destino respondió HTTP {code}")
                };
                // Redirección y 4xx (salvo 429) no mejoran reintentando:
                // la redirección además nunca se sigue.
                if (300..500).contains(&code) && code != 429 {
                    return fail(intento, ultimo_error);
                }
            }
            Err(e) => {
                // Nunca el Display del error: puede llevar la URL.
                ultimo_error = if e.is_timeout() {
                    "el destino no respondió a tiempo".into()
                } else if e.is_connect() {
                    "no se pudo conectar con el destino".into()
                } else {
                    "fallo de red al enviar el aviso".into()
                };
            }
        }
        if intento < MAX_ATTEMPTS
            && let Some(delay) = delays.get((intento - 1) as usize)
        {
            tokio::time::sleep(*delay).await;
        }
    }
    fail(MAX_ATTEMPTS, format!("aviso no entregado tras {MAX_ATTEMPTS} intentos: {ultimo_error}"))
}

/// Presupuesto anti-flood puro y comprobable: poda la ventana y dice
/// si cabe un aviso más ahora. Sin reloj global en el test.
fn flood_allows(recent: &mut VecDeque<Instant>, now: Instant) -> bool {
    while recent
        .front()
        .is_some_and(|t| now.duration_since(*t) >= FLOOD_WINDOW)
    {
        recent.pop_front();
    }
    if recent.len() >= FLOOD_MAX_PER_MINUTE {
        return false;
    }
    recent.push_back(now);
    true
}

fn flood_recent() -> &'static Mutex<VecDeque<Instant>> {
    static RECENT: OnceLock<Mutex<VecDeque<Instant>>> = OnceLock::new();
    RECENT.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn flood_in_flight() -> &'static AtomicUsize {
    static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    &IN_FLIGHT
}

/// Reserva un hueco en vuelo; `None` si ya hay
/// [`FLOOD_MAX_IN_FLIGHT`] avisos enviándose.
fn flood_try_acquire_in_flight() -> bool {
    flood_in_flight()
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < FLOOD_MAX_IN_FLIGHT).then_some(n + 1)
        })
        .is_ok()
}

fn flood_release_in_flight() {
    flood_in_flight().fetch_sub(1, Ordering::SeqCst);
}

/// Disparo desde el suelo de defensa al nacer un aviso al operador.
/// No bloquea la puerta: si hay runtime, tarea acotada en segundo
/// plano; si no lo hay (tests unitarios), queda registrado y no se
/// finge el envío. Cota anti-flood: 12/minuto y 4 en vuelo; el exceso
/// se descarta nombrado, sin cola infinita ni ráfaga al destino.
pub fn dispatch(cfg: &DefenseConfig, payload: serde_json::Value) {
    if !cfg.aviso_webhook_activo {
        return;
    }
    let dentro_de_presupuesto = flood_recent()
        .lock()
        .map(|mut recent| flood_allows(&mut recent, Instant::now()))
        .unwrap_or(false);
    if !dentro_de_presupuesto || !flood_try_acquire_in_flight() {
        record(DeliveryStatus {
            at: now_secs(),
            ok: false,
            intentos: 0,
            detalle: format!(
                "aviso no enviado: cota anti-flood del webhook ({FLOOD_MAX_PER_MINUTE}/minuto, {FLOOD_MAX_IN_FLIGHT} en vuelo); el incidente sigue en el panel local"
            ),
        });
        return;
    }
    let cfg = cfg.clone();
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(async move {
                let _ = send_now(&cfg, &payload).await;
                flood_release_in_flight();
            });
        }
        Err(_) => {
            flood_release_in_flight();
            record(DeliveryStatus {
                at: now_secs(),
                ok: false,
                intentos: 0,
                detalle: "aviso no enviado: sin runtime para el envío en segundo plano".into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn cfg_loopback(url: String) -> DefenseConfig {
        DefenseConfig {
            aviso_webhook_activo: true,
            aviso_webhook_url: Some(url),
            aviso_webhook_secreto: Some("secreto-de-prueba-sintetico-123".into()),
            aviso_webhook_permitir_loopback: true,
            ..DefenseConfig::default()
        }
    }

    /// El test de proxy toca el entorno global: los tests async del
    /// módulo se serializan entre sí.
    fn test_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    fn payload() -> serde_json::Value {
        serde_json::json!({
            "tipo": "tylluan-incidente",
            "incident_id": "inc-prueba",
            "severidad": "despierta-ahora",
            "confianza": "high",
            "estado": "contained",
            "abierto_en": 1_700_000_000u64,
        })
    }

    /// Servidor loopback sintético: captura peticiones crudas y responde
    /// con los códigos dados (el último se repite).
    async fn servidor_sintetico(
        codigos: Vec<u16>,
    ) -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let capturas = Arc::new(Mutex::new(Vec::new()));
        let contador = Arc::new(AtomicUsize::new(0));
        let cap = capturas.clone();
        let cont = contador.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let cap = cap.clone();
                let cont = cont.clone();
                let codigos = codigos.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // Lee cabeceras + cuerpo según Content-Length.
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { break; }
                        buf.extend_from_slice(&tmp[..n]);
                        let texto = String::from_utf8_lossy(&buf);
                        if let Some(pos) = texto.find("\r\n\r\n") {
                            let len: usize = texto[..pos]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= pos + 4 + len { break; }
                        }
                    }
                    let idx = cont.fetch_add(1, Ordering::SeqCst);
                    cap.lock().unwrap().push(String::from_utf8_lossy(&buf).into_owned());
                    let code = codigos.get(idx).copied().unwrap_or(*codigos.last().unwrap());
                    let resp = if (300..400).contains(&code) {
                        format!("HTTP/1.1 {code} Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    } else {
                        format!("HTTP/1.1 {code} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}/aviso"), capturas, contador)
    }

    #[test]
    fn ataque_destinos_internos_y_metadata_denegados() {
        for url in [
            "https://169.254.169.254/latest/meta-data/",
            "https://[fd00:ec2::254]/",
            "https://10.0.0.5/aviso",
            "https://192.168.1.1/aviso",
            "https://100.100.100.200/",
            "https://[::ffff:169.254.169.254]/",
            "http://ejemplo.com/aviso", // http fuera de loopback
            "https://usuario:clave@ejemplo.com/aviso",
            "ftp://ejemplo.com/aviso",
        ] {
            let err = check_url(url, false).expect_err(url);
            assert!(err.contains("denegado"), "{url}: {err}");
        }
        // Loopback sin el interruptor explícito del operador: denegado.
        assert!(check_url("http://127.0.0.1:9999/aviso", false).is_err());
        assert!(check_url("https://localhost/aviso", false).is_err());
        // Y con el interruptor, solo loopback: la metadata sigue denegada.
        assert!(check_url("https://169.254.169.254/", true).is_err());
        assert!(check_url("http://127.0.0.1:9999/aviso", true).is_ok());
        assert!(check_url("https://ejemplo.com/aviso", false).is_ok());
    }

    #[test]
    fn clasificacion_ip_publica() {
        for (ip, publica) in [
            ("8.8.8.8", true), ("1.1.1.1", true), ("169.254.169.254", false),
            ("10.1.2.3", false), ("172.16.0.1", false), ("172.32.0.1", true),
            ("100.64.0.1", false), ("192.0.2.1", false), ("224.0.0.1", false),
            ("2606:4700:4700::1111", true), ("fe80::1", false),
            ("fd00:ec2::254", false), ("::1", false), ("2001:db8::1", false),
        ] {
            assert_eq!(is_public_ip(ip.parse().unwrap()), publica, "{ip}");
        }
    }

    #[tokio::test]
    async fn legitimo_alerta_llega_a_loopback_firmada_y_sin_secretos() {
        let _guard = test_lock().lock().await;
        let (url, capturas, contador) = servidor_sintetico(vec![200]).await;
        let cfg = cfg_loopback(url);
        let status = send_with_delays(&cfg, &payload(), &[Duration::ZERO, Duration::ZERO])
            .await
            .expect("entrega loopback");
        assert!(status.ok && status.intentos == 1);
        assert_eq!(contador.load(Ordering::SeqCst), 1);
        let peticion = capturas.lock().unwrap()[0].clone();
        assert!(peticion.starts_with("POST /aviso"), "{peticion}");
        let cuerpo = peticion.split("\r\n\r\n").nth(1).unwrap();
        assert!(cuerpo.contains("inc-prueba"), "{cuerpo}");
        // Ni secreto, ni actor, ni sesión en lo que viaja.
        assert!(!peticion.contains("secreto-de-prueba"), "el secreto viajó");
        assert!(!cuerpo.contains("actor") && !cuerpo.contains("session"), "{cuerpo}");
        // La firma verifica contra el cuerpo exacto recibido.
        let firma = peticion
            .lines()
            .find_map(|l| l.to_ascii_lowercase().starts_with("x-tylluan-firma:")
                .then(|| l.split(':').nth(1).unwrap().trim().to_string()))
            .expect("cabecera de firma");
        assert_eq!(firma, sign_body("secreto-de-prueba-sintetico-123", cuerpo.as_bytes()));
    }

    #[tokio::test]
    async fn reintento_acotado_y_redireccion_no_seguida() {
        let _guard = test_lock().lock().await;
        // 500, 500, 200: entrega al tercer intento.
        let (url, _cap, contador) = servidor_sintetico(vec![500, 500, 200]).await;
        let status = send_with_delays(&cfg_loopback(url), &payload(),
            &[Duration::ZERO, Duration::ZERO]).await.expect("tercer intento");
        assert_eq!(status.intentos, 3);
        assert_eq!(contador.load(Ordering::SeqCst), 3);

        // Siempre 500: se para en 3, no reintenta sin fin.
        let (url, _cap, contador) = servidor_sintetico(vec![500]).await;
        let err = send_with_delays(&cfg_loopback(url), &payload(),
            &[Duration::ZERO, Duration::ZERO]).await.expect_err("acotado");
        assert!(err.contains("3 intentos"), "{err}");
        assert_eq!(contador.load(Ordering::SeqCst), 3);

        // 302 hacia la metadata: no se sigue, error llano, un intento.
        let (url, _cap, contador) = servidor_sintetico(vec![302]).await;
        let err = send_with_delays(&cfg_loopback(url), &payload(),
            &[Duration::ZERO, Duration::ZERO]).await.expect_err("redirect");
        assert!(err.contains("redirección"), "{err}");
        assert_eq!(contador.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn apagado_por_defecto_no_envia() {
        let _guard = test_lock().lock().await;
        let (url, _cap, contador) = servidor_sintetico(vec![200]).await;
        let mut cfg = cfg_loopback(url);
        cfg.aviso_webhook_activo = false;
        let err = send_now(&cfg, &payload()).await.expect_err("apagado");
        assert!(err.contains("apagado"), "{err}");
        assert_eq!(contador.load(Ordering::SeqCst), 0);
        // El estado para el panel no expone URL ni secreto.
        let estado = status_json(&cfg_loopback("http://127.0.0.1:9/x".into())).to_string();
        assert!(!estado.contains("127.0.0.1") && !estado.contains("secreto-de-prueba"), "{estado}");
    }

    /// Baja-4 ataque: una ráfaga de incidentes no supera el
    /// presupuesto; legítimo: pasada la ventana vuelve a caber.
    #[test]
    fn flood_presupuesto_acota_rafaga_y_se_recupera() {
        let t0 = Instant::now();
        let mut recent = VecDeque::new();
        for _ in 0..FLOOD_MAX_PER_MINUTE {
            assert!(flood_allows(&mut recent, t0));
        }
        assert!(!flood_allows(&mut recent, t0), "el 13.º en un minuto se descarta");
        assert!(!flood_allows(&mut recent, t0 + Duration::from_secs(59)));
        assert!(
            flood_allows(&mut recent, t0 + FLOOD_WINDOW),
            "pasada la ventana el aviso legítimo vuelve a salir"
        );
    }

    /// M-1 ataque: con proxy en el entorno, el aviso NO sale por el
    /// proxy (que resolvería por su cuenta y rompería el pinning);
    /// legítimo: llega directo al destino loopback permitido.
    #[tokio::test]
    async fn proxy_del_entorno_no_desvia_el_aviso() {
        // Serializa los tests async de este módulo: el entorno de
        // proxy es global al proceso.
        let _guard = test_lock().lock().await;
        let (url, _cap, contador) = servidor_sintetico(vec![200]).await;
        let (proxy_url, _pcap, proxy_contador) = servidor_sintetico(vec![200]).await;
        let claves = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy",
                      "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"];
        let previos: Vec<(&str, Option<String>)> =
            claves.iter().map(|k| (*k, std::env::var(k).ok())).collect();
        // SAFETY: edition 2024; se restaura el entorno antes de afirmar.
        unsafe {
            for k in &claves[..6] {
                std::env::set_var(k, &proxy_url);
            }
            std::env::remove_var("NO_PROXY");
            std::env::remove_var("no_proxy");
        }
        let resultado = send_with_delays(&cfg_loopback(url), &payload(),
            &[Duration::ZERO, Duration::ZERO]).await;
        unsafe {
            for (k, v) in previos {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        let status = resultado.expect("entrega directa pese al proxy del entorno");
        assert!(status.ok);
        assert_eq!(contador.load(Ordering::SeqCst), 1, "llega al destino");
        assert_eq!(proxy_contador.load(Ordering::SeqCst), 0,
            "el proxy no debe recibir nada: .no_proxy() manda");
    }
}
