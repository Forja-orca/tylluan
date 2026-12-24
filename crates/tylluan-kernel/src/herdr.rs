//! HERDR-F1 (Jose, 2026-12-24): presencia de Herdr, fase 1, solo lectura.
//!
//! Herdr es un compañero externo supervisado, no una guild: su socket es
//! control total de terminales, así que Tylluan lo habla solo en nombre del
//! operador humano (la puerta vive en el handler HTTP) y en esta fase manda
//! UNA petición de solo lectura, `agent.list` (método documentado en la
//! socket API de Herdr 0.9.2, NDJSON sobre socket local). Nunca
//! `agent.prompt`, `agent.send_keys`, `agent.start` ni `pane.read`: ni
//! teclear en paneles ni leer su contenido.
//!
//! Presencia ≠ disponibilidad ≠ carga (I5 §4): el estado de panel
//! (`idle/working/blocked/done/unknown`) es presencia observada con fuente
//! y hora; la disponibilidad sigue siendo lo que el agente u operador
//! declare en Tylluan y aquí viaja siempre `unknown`/`not_declared`,
//! jamás derivada de que un panel parezca libre. Un panel `idle` no
//! concede puesto, permiso ni revisión: la identidad sigue siendo la
//! credencial en Tylluan.
//!
//! Sin Herdr instalado o con el interruptor apagado, esto degrada a
//! «presencia desconocida» observable, sin tocar ningún socket.

use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::HerdrConfig;

/// Estado de panel tal como lo reporta Herdr. `Unknown` cubre también
/// cualquier valor que esta versión no conoce: no se adivina.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelState {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

impl PanelState {
    fn from_herdr(raw: Option<&str>) -> Self {
        match raw {
            Some("idle") => Self::Idle,
            Some("working") => Self::Working,
            Some("blocked") => Self::Blocked,
            Some("done") => Self::Done,
            _ => Self::Unknown,
        }
    }
}

/// Presencia de un panel: solo metadatos de identidad de panel y estado.
/// Deliberadamente sin `cwd`, título de terminal ni sesión nativa, aunque
/// `agent.list` los exponga: son información del operador sobre su
/// máquina y no hacen falta para saber quién parece estar dónde.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelPresence {
    pub pane_id: String,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    /// Tipo de arnés que Herdr detecta (`claude`, `opencode`…): etiqueta
    /// de comprobación, nunca identidad.
    pub harness: Option<String>,
    /// Nombre vivo del agente en Herdr, si lo hay. Se borra cuando el
    /// ocupante sale; no vincula con ningún puesto por sí solo.
    pub agent_name: Option<String>,
    pub presence: PanelState,
    /// Disponibilidad declarada en Tylluan. Herdr no la sabe: siempre
    /// `unknown` aquí, también con el panel `idle`.
    pub availability: &'static str,
    pub availability_source: &'static str,
}

/// Foto de presencia completa, con el porqué cuando no hay datos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HerdrPresence {
    /// Interruptor del operador, tal como está ahora mismo.
    pub enabled: bool,
    /// `ok` | `disabled` | `not_configured` | `unreachable` | `unsupported_platform`
    pub status: &'static str,
    /// Fuente del dato, para que la pantalla no lo venda como otra cosa.
    pub source: &'static str,
    pub observed_at_unix: u64,
    pub panels: Vec<PanelPresence>,
    /// Límite en llano, siempre presente.
    pub note: &'static str,
}

const NOTE: &str = "Presencia de panel, no disponibilidad: un panel libre no significa que el agente pueda o quiera coger un encargo, y no concede puesto ni permisos.";

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Ruta del socket que el operador señaló, o la de serie de Herdr
/// (`~/.config/herdr/herdr.sock`) si dejó el campo vacío. No se lee
/// `HERDR_SOCKET_PATH` del entorno: dentro de un panel esa variable la
/// pone Herdr y un agente podría apuntarnos a otra sesión.
pub fn socket_path(cfg: &HerdrConfig) -> Option<PathBuf> {
    let explicit = cfg.socket_path.trim();
    if !explicit.is_empty() {
        return Some(PathBuf::from(explicit));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/herdr/herdr.sock"))
}

/// Parsea la respuesta de `agent.list` (`result.agents[]`). Tolerante a
/// campos extra (se descartan, en especial cwd/título/sesión) y estricto
/// con la forma: sin lista de agentes no hay presencia que inventar.
pub fn parse_agent_list(response: &serde_json::Value) -> Option<Vec<PanelPresence>> {
    let agents = response.get("result")?.get("agents")?.as_array()?;
    let mut panels = Vec::with_capacity(agents.len());
    for agent in agents {
        let Some(pane_id) = agent.get("pane_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let text = |key: &str| {
            agent
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        panels.push(PanelPresence {
            pane_id: pane_id.to_string(),
            workspace_id: text("workspace_id"),
            tab_id: text("tab_id"),
            harness: text("agent"),
            agent_name: text("name"),
            presence: PanelState::from_herdr(
                agent.get("agent_status").and_then(|v| v.as_str()),
            ),
            availability: "unknown",
            availability_source: "not_declared",
        });
    }
    Some(panels)
}

/// La única petición que esta fase sabe mandar. Fija en código: ningún
/// dato de un agente o de un panel puede cambiar el método.
pub const READ_ONLY_REQUEST: &str =
    "{\"id\":\"tylluan-herdr-f1\",\"method\":\"agent.list\",\"params\":{}}\n";

/// Lee la presencia según el interruptor del operador. Apagado = ni se
/// abre el socket, en esta petición y en la siguiente.
pub fn read_presence(cfg: &HerdrConfig) -> HerdrPresence {
    let base = |status, panels| HerdrPresence {
        enabled: cfg.enabled,
        status,
        source: "herdr_socket_agent_list",
        observed_at_unix: now_unix(),
        panels,
        note: NOTE,
    };
    if !cfg.enabled {
        return base("disabled", Vec::new());
    }
    let Some(path) = socket_path(cfg) else {
        return base("not_configured", Vec::new());
    };
    match query_socket(&path, Duration::from_millis(cfg.timeout_ms.max(1))) {
        Ok(panels) => base("ok", panels),
        Err(status) => base(status, Vec::new()),
    }
}

#[cfg(unix)]
fn query_socket(
    path: &std::path::Path,
    timeout: Duration,
) -> Result<Vec<PanelPresence>, &'static str> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(path).map_err(|_| "unreachable")?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| "unreachable")?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| "unreachable")?;
    stream
        .write_all(READ_ONLY_REQUEST.as_bytes())
        .map_err(|_| "unreachable")?;
    // Una respuesta por línea y con tope: un socket que escupe sin parar
    // no puede colgar ni inflar al kernel.
    let mut line = String::new();
    let read = BufReader::new(&stream)
        .take(1024 * 1024)
        .read_line(&mut line)
        .map_err(|_| "unreachable")?;
    if read == 0 {
        return Err("unreachable");
    }
    let value: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|_| "unreachable")?;
    if value.get("error").is_some() {
        return Err("unreachable");
    }
    parse_agent_list(&value).ok_or("unreachable")
}

#[cfg(not(unix))]
fn query_socket(
    _path: &std::path::Path,
    _timeout: Duration,
) -> Result<Vec<PanelPresence>, &'static str> {
    // Solo Linux/macOS en fase 1: en Windows Herdr usa named pipe y esa
    // vía la verifica el equipo en su máquina, no se adivina aquí.
    Err("unsupported_platform")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(enabled: bool, socket_path: &str) -> HerdrConfig {
        HerdrConfig {
            enabled,
            socket_path: socket_path.to_string(),
            timeout_ms: 500,
        }
    }

    #[test]
    fn herdr_apagado_por_defecto_y_sin_tocar_socket() {
        // Defecto del operador: apagado. Y apagado no abre ni un socket
        // que no existe: el estado es `disabled`, nunca `unreachable`.
        assert!(!HerdrConfig::default().enabled);
        let foto = read_presence(&cfg(false, "/no/existe/herdr.sock"));
        assert_eq!(foto.status, "disabled");
        assert!(!foto.enabled);
        assert!(foto.panels.is_empty());
    }

    #[test]
    fn herdr_idle_es_presencia_no_disponibilidad() {
        let respuesta = serde_json::json!({
            "id": "tylluan-herdr-f1",
            "result": {"type": "agent_list", "agents": [{
                "pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1",
                "agent": "claude", "name": "revisor", "agent_status": "idle",
                "cwd": "/home/operador/secreto", "terminal_title": "titulo",
                "agent_session": {"value": "sesion-nativa"}
            }]}
        });
        let panels = parse_agent_list(&respuesta).expect("lista valida");
        assert_eq!(panels.len(), 1);
        assert_eq!(panels[0].presence, PanelState::Idle);
        // La mutación que esto mata: derivar disponibilidad del panel.
        assert_eq!(panels[0].availability, "unknown");
        assert_eq!(panels[0].availability_source, "not_declared");
        // Ni cwd, ni título, ni sesión nativa salen de aquí.
        let pintado = serde_json::to_string(&panels[0]).unwrap();
        assert!(!pintado.contains("secreto"), "{pintado}");
        assert!(!pintado.contains("titulo"), "{pintado}");
        assert!(!pintado.contains("sesion-nativa"), "{pintado}");
    }

    #[test]
    fn herdr_estados_y_respuestas_rotas() {
        for (raw, esperado) in [
            ("working", PanelState::Working),
            ("blocked", PanelState::Blocked),
            ("done", PanelState::Done),
            ("unknown", PanelState::Unknown),
            ("inventado", PanelState::Unknown),
        ] {
            let r = serde_json::json!({"result": {"agents": [
                {"pane_id": "w1:p2", "agent_status": raw}]}});
            assert_eq!(parse_agent_list(&r).unwrap()[0].presence, esperado);
        }
        assert!(parse_agent_list(&serde_json::json!({"error": {"code": "x"}})).is_none());
        assert!(parse_agent_list(&serde_json::json!({"result": {}})).is_none());
    }

    #[test]
    fn herdr_socket_solo_manda_agent_list() {
        // REGLA 13: el `#[test]` compila en todos los SO; solo el cuerpo es de unix
        // (en Windows Herdr usa named pipe, fuera de la fase 1).
        #[cfg(unix)]
        {
            use std::io::{BufRead, BufReader, Write};
            use std::os::unix::net::UnixListener;

            let dir = std::env::temp_dir().join(format!(
                "tylluan_herdr_f1_{}_{}",
                std::process::id(),
                now_unix()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("herdr.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let servidor = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut lector = BufReader::new(&stream);
                let mut peticion = String::new();
                lector.read_line(&mut peticion).unwrap();
                let mut escritor = &stream;
                escritor
                    .write_all(b"{\"id\":\"tylluan-herdr-f1\",\"result\":{\"agents\":[{\"pane_id\":\"w1:p1\",\"agent\":\"opencode\",\"agent_status\":\"blocked\"}]}}\n")
                    .unwrap();
                peticion
            });
            let foto = read_presence(&cfg(true, &sock.to_string_lossy()));
            let peticion = servidor.join().unwrap();
            // Solo lectura de verdad: el método que viajó es agent.list y
            // ningún método de escritura aparece en la petición.
            assert!(peticion.contains("\"method\":\"agent.list\""), "{peticion}");
            for prohibido in ["agent.prompt", "send_keys", "agent.start", "pane.read"] {
                assert!(!peticion.contains(prohibido), "{peticion}");
            }
            assert_eq!(foto.status, "ok");
            assert_eq!(foto.panels[0].presence, PanelState::Blocked);
            assert_eq!(foto.panels[0].availability, "unknown");
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn herdr_interruptor_parseo_toml() {
        use crate::config::TylluanConfig;
        let sin_clave: TylluanConfig = toml::from_str("").expect("config existente");
        assert!(!sin_clave.herdr.enabled, "sin clave, apagado");
        assert_eq!(sin_clave.herdr.timeout_ms, 500);
        let encendido: TylluanConfig =
            toml::from_str("[herdr]\nenabled = true\n").expect("operador lo enciende");
        assert!(encendido.herdr.enabled);
        assert!(encendido.herdr.socket_path.is_empty());
    }

    #[test]
    fn herdr_encendido_sin_socket_es_desconocido_no_error() {
        let foto = read_presence(&cfg(true, "/no/existe/herdr.sock"));
        // Fuera de unix la fase 1 no habla con Herdr (named pipe sin verificar):
        // estado declarado `unsupported_platform`, igual de no-error.
        let esperado = if cfg!(unix) { "unreachable" } else { "unsupported_platform" };
        assert_eq!(foto.status, esperado);
        assert!(foto.panels.is_empty());
    }
}
