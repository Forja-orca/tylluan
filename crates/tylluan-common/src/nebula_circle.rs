//! Circulos Nebula (oleada2-D bloque 9): Tylluan emite certs/YAML, Nebula
//! (slackhq/nebula, MIT) corre como sidecar externo del operador.
//!
//! Frontera de licencias y de responsabilidad, en llano:
//! - Nebula es MIT y NUNCA se enlaza ni se empaqueta aqui: es un binario que
//!   el operador instala en cada hogar. Tylluan solo genera la configuracion
//!   (YAML por miembro) y el plan de comandos `nebula-cert` (CA + firma).
//! - Alcanzable != autorizado. Que el tunel llegue a un hogar (ruta overlay
//!   + firewall) no autoriza nada. La autorizacion la decide el kernel
//!   (`federation::nebula::authorize`, cableado en la ruta viva de
//!   federacion desde oleada3-D: recepcion, envio/export y dispatch P2P,
//!   con el miembro ligado al par autenticado, nunca autodeclarado).
//!   Este modulo modela la parte de red y la simulacion local honesta de
//!   dos hogares; no afirma tunel real.
//! - Todo es decision del operador: circulo apagado por defecto
//!   (`enabled = false`), puerto y grupos configurables, y emitir ficheros
//!   es un comando explicito de CLI que no sobrescribe sin `--force`.
//!   El uso normal de Tylluan sin circulos no cambia en nada.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

/// Puerto overlay por defecto de Nebula (UDP). Configurable por el operador.
pub const DEFAULT_NEBULA_PORT: u16 = 4242;
/// Puerto del kernel Tylluan que el firewall del circulo deja pasar.
pub const DEFAULT_TYLLUAN_PORT: u16 = 47004;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CircleMember {
    /// Nombre corto del hogar/nodo, p.ej. `casa-a`. Slug: [a-z0-9-].
    pub name: String,
    /// IP dentro de la red overlay del circulo, p.ej. `10.42.0.2`.
    /// Solo hace falta para emitir YAML/certs; la puerta de autorizacion
    /// en `tylluan.toml` puede omitirla (la identidad no viene de la IP).
    #[serde(default)]
    pub overlay_ip: String,
    /// Nombre del par de federacion AUTENTICADO al que este miembro esta
    /// ligado (el que el kernel resuelve por token/Noise, nunca un nombre
    /// que el remoto declare en el payload). Vacio = mismo que `name`.
    #[serde(default)]
    pub peer: String,
    /// Grupos Nebula del certificado, p.ej. `["tylluan-familia"]`.
    #[serde(default)]
    pub groups: Vec<String>,
    /// Caducidad del certificado (unix segundos). `None` = sin caducidad
    /// declarada (el plan de firma usa la duracion por defecto de nebula-cert).
    #[serde(default)]
    pub cert_not_after_unix: Option<u64>,
    /// Revocado por el operador: la autorizacion deniega aunque el tunel
    /// siga alcanzando el hogar hasta que rote el certificado/blocklist.
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Circle {
    /// Nombre del circulo, p.ej. `familia`. Slug: [a-z0-9-].
    #[serde(default = "default_circle_name")]
    pub name: String,
    /// Red overlay, p.ej. `10.42.0.0/24`. Debe ser privada (RFC1918).
    /// Solo para emitir YAML/certs; la puerta en `tylluan.toml` puede
    /// omitirla y quedarse con este defecto.
    #[serde(default = "default_cidr")]
    pub cidr: String,
    /// Interruptor del operador. Apagado por defecto: sin circulo no hay
    /// red nueva ni friccion en el uso normal.
    #[serde(default)]
    pub enabled: bool,
    /// Puerto UDP de Nebula en cada hogar.
    #[serde(default = "default_nebula_port")]
    pub nebula_port: u16,
    /// Puerto TCP del kernel que el firewall deja pasar entre miembros.
    #[serde(default = "default_tylluan_port")]
    pub tylluan_port: u16,
    /// Nombre del miembro faro (lighthouse): debe estar en `members` y su
    /// `public_endpoint` es la unica direccion publica del circulo.
    #[serde(default)]
    pub lighthouse: String,
    /// Endpoint publico del faro, `host:puerto` (IP o DNS del operador).
    /// Solo para emitir YAML; la puerta de autorizacion no lo necesita.
    #[serde(default)]
    pub lighthouse_endpoint: String,
    #[serde(default)]
    pub members: Vec<CircleMember>,
    /// Interruptor del operador en llano: que espacios pueden replicarse
    /// por el circulo. Vacio (defecto) = ninguno: encender el circulo sin
    /// listar espacios no replica nada (fail-closed). Es una interseccion
    /// con los permisos por par: un espacio necesita estar aqui Y concedido
    /// al par en sus permisos de federacion, en la direccion correcta.
    #[serde(default)]
    pub shared_spaces: Vec<String>,
    /// Puerta dura SOLO para herramientas peligrosas (bash/filesystem/code)
    /// via dispatch entre hogares. Apagado por defecto; el operador puede
    /// encenderlo a sabiendas. Compartir espacios normales no lo necesita.
    #[serde(default)]
    pub allow_dangerous_dispatch: bool,
}

fn default_circle_name() -> String {
    "circulo".to_string()
}
fn default_cidr() -> String {
    "10.42.0.0/24".to_string()
}
fn default_nebula_port() -> u16 {
    DEFAULT_NEBULA_PORT
}
fn default_tylluan_port() -> u16 {
    DEFAULT_TYLLUAN_PORT
}

fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// Parsea `a.b.c.d/n` y devuelve (red, mascara) o error en llano.
fn parse_cidr(cidr: &str) -> Result<(Ipv4Addr, u8), String> {
    let (ip, prefix) = cidr
        .split_once('/')
        .ok_or_else(|| format!("cidr '{cidr}': falta /prefijo, p.ej. 10.42.0.0/24"))?;
    let ip: Ipv4Addr = ip
        .parse()
        .map_err(|_| format!("cidr '{cidr}': IP no valida"))?;
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| format!("cidr '{cidr}': prefijo no valido"))?;
    if !(8..=30).contains(&prefix) {
        return Err(format!(
            "cidr '{cidr}': prefijo /{prefix} fuera de /8../30 para un circulo de hogares"
        ));
    }
    if !ip.is_private() {
        return Err(format!(
            "cidr '{cidr}': la red overlay debe ser privada (10/8, 172.16/12, 192.168/16)"
        ));
    }
    Ok((ip, prefix))
}

fn ip_in_cidr(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX << (32 - prefix as u32);
    (u32::from(ip) & mask) == (u32::from(network) & mask)
}

impl CircleMember {
    /// Par de federacion autenticado ligado a este miembro.
    pub fn peer_name(&self) -> &str {
        if self.peer.trim().is_empty() {
            &self.name
        } else {
            self.peer.trim()
        }
    }
}

impl Circle {
    pub fn member(&self, name: &str) -> Option<&CircleMember> {
        self.members.iter().find(|m| m.name == name)
    }

    /// Miembros ligados a un par autenticado. La ruta viva exige
    /// exactamente uno: cero = no es del circulo, mas de uno = vinculo
    /// ambiguo del operador y se deniega en llano (nunca se elige uno).
    pub fn members_for_peer<'a>(&'a self, peer_name: &str) -> Vec<&'a CircleMember> {
        self.members
            .iter()
            .filter(|m| m.peer_name() == peer_name)
            .collect()
    }

    /// Validacion completa antes de emitir nada. Errores en llano, para el
    /// operador, no para un log de depuracion.
    pub fn validate(&self) -> Result<(), String> {
        if !is_slug(&self.name) {
            return Err(format!(
                "nombre de circulo '{}': usa minusculas, numeros y guiones",
                self.name
            ));
        }
        let (network, prefix) = parse_cidr(&self.cidr)?;
        if self.members.len() < 2 {
            return Err("un circulo necesita al menos 2 hogares/miembros".into());
        }
        if self.nebula_port == 0 || self.tylluan_port == 0 {
            return Err("los puertos no pueden ser 0".into());
        }
        if self.lighthouse_endpoint.trim().is_empty()
            || !self.lighthouse_endpoint.contains(':')
        {
            return Err(
                "lighthouse_endpoint debe ser host:puerto publico del faro".into(),
            );
        }
        let mut names = BTreeSet::new();
        let mut peers = BTreeSet::new();
        let mut ips = BTreeSet::new();
        for m in &self.members {
            if !is_slug(&m.name) {
                return Err(format!(
                    "miembro '{}': usa minusculas, numeros y guiones",
                    m.name
                ));
            }
            if !names.insert(m.name.clone()) {
                return Err(format!("miembro duplicado '{}'", m.name));
            }
            if !peers.insert(m.peer_name().to_string()) {
                return Err(format!(
                    "par de federacion '{}' ligado a dos miembros: vinculo ambiguo",
                    m.peer_name()
                ));
            }
            let ip: Ipv4Addr = m
                .overlay_ip
                .parse()
                .map_err(|_| format!("miembro '{}': overlay_ip no valida", m.name))?;
            if !ip_in_cidr(ip, network, prefix) {
                return Err(format!(
                    "miembro '{}': {} esta fuera de {}",
                    m.name, m.overlay_ip, self.cidr
                ));
            }
            if !ips.insert(m.overlay_ip.clone()) {
                return Err(format!("overlay_ip duplicada '{}'", m.overlay_ip));
            }
            for g in &m.groups {
                if !is_slug(g) {
                    return Err(format!(
                        "miembro '{}': grupo '{}' no es slug [a-z0-9-]",
                        m.name, g
                    ));
                }
            }
        }
        if self.member(&self.lighthouse).is_none() {
            return Err(format!(
                "el faro '{}' no esta en members",
                self.lighthouse
            ));
        }
        Ok(())
    }

    fn lighthouse_ip(&self) -> &str {
        self.member(&self.lighthouse)
            .map(|m| m.overlay_ip.as_str())
            .unwrap_or("")
    }

    /// YAML de Nebula para un miembro. Determinista (mismo circulo -> mismo
    /// texto) y sin secretos: solo rutas relativas a cert/clave que el
    /// operador genera con el plan `nebula-cert` y guarda en su hogar.
    /// Firewall minimo: entra solo el puerto de Tylluan desde el grupo del
    /// circulo; nada mas se abre por estar en la red overlay.
    pub fn render_member_yaml(&self, member_name: &str) -> Result<String, String> {
        self.validate()?;
        let m = self
            .member(member_name)
            .ok_or_else(|| format!("miembro '{member_name}' no esta en el circulo"))?;
        let am_lighthouse = m.name == self.lighthouse;
        let group = format!("tylluan-{}", self.name);
        // El faro no se lista a si mismo como host; los demas lo buscan a el.
        let lh_hosts = if am_lighthouse {
            String::new()
        } else {
            format!("  hosts:\n    - \"{}\"\n", self.lighthouse_ip())
        };
        Ok(format!(
            "# Generado por Tylluan (circulo {circle}, miembro {name}).\n\
             # Nebula (MIT) es un sidecar externo del operador: instalalo tu,\n\
             # Tylluan no lo empaqueta ni lo arranca solo.\n\
             # Alcanzable != autorizado: este firewall solo deja llegar al\n\
             # puerto de Tylluan; los permisos por espacio/herramienta los\n\
             # decide el kernel. Revisa con: nebula -config {name}.yml -test\n\
             pki:\n  \
               ca: ca.crt\n  \
               cert: {name}.crt\n  \
               key: {name}.key\n\
             static_host_map:\n  \
               \"{lh_ip}\": [\"{endpoint}\"]\n\
             lighthouse:\n  \
               am_lighthouse: {am_lighthouse}\n  \
               interval: 60\n\
             {lh_hosts}\
             listen:\n  \
               host: 0.0.0.0\n  \
               port: {nebula_port}\n\
             punchy:\n  \
               punch: true\n  \
               respond: true\n\
             tun:\n  \
               disabled: false\n  \
               dev: nebula-{circle}\n\
             firewall:\n  \
               outbound:\n    \
                 - port: {tylluan_port}\n      \
                   proto: tcp\n      \
                   group: {group}\n    \
                 - port: any\n      \
                   proto: icmp\n      \
                   host: any\n  \
               inbound:\n    \
                 - port: {tylluan_port}\n      \
                   proto: tcp\n      \
                   group: {group}\n    \
                 - port: any\n      \
                   proto: icmp\n      \
                   host: any\n",
            circle = self.name,
            name = m.name,
            lh_ip = self.lighthouse_ip(),
            endpoint = self.lighthouse_endpoint,
            am_lighthouse = am_lighthouse,
            nebula_port = self.nebula_port,
            tylluan_port = self.tylluan_port,
            group = group,
        ))
    }

    /// Plan de comandos `nebula-cert` (CA + un certificado por miembro).
    /// Tylluan NO lo ejecuta: la clave de la CA es del operador y se genera
    /// en su maquina, nunca viaja en un fichero emitido por Tylluan.
    pub fn cert_plan(&self) -> Result<Vec<Vec<String>>, String> {
        self.validate()?;
        let prefix = self.cidr.split('/').nth(1).unwrap_or("24");
        let mut plan = vec![vec![
            "nebula-cert".into(),
            "ca".into(),
            "-name".into(),
            format!("tylluan-{}", self.name),
            "-out-crt".into(),
            "ca.crt".into(),
            "-out-key".into(),
            "ca.key".into(),
        ]];
        for m in &self.members {
            let mut groups: Vec<String> = m.groups.clone();
            let circle_group = format!("tylluan-{}", self.name);
            if !groups.contains(&circle_group) {
                groups.push(circle_group);
            }
            plan.push(vec![
                "nebula-cert".into(),
                "sign".into(),
                "-ca-crt".into(),
                "ca.crt".into(),
                "-ca-key".into(),
                "ca.key".into(),
                "-name".into(),
                m.name.clone(),
                "-ip".into(),
                format!("{}/{prefix}", m.overlay_ip),
                "-groups".into(),
                groups.join(","),
                "-out-crt".into(),
                format!("{}.crt", m.name),
                "-out-key".into(),
                format!("{}.key", m.name),
            ]);
        }
        Ok(plan)
    }

    /// Alcanzabilidad de red (simulacion local honesta): hay ruta overlay y
    /// el firewall deja pasar ese puerto entre ambos miembros. Esto NO es
    /// autorizacion: un hogar alcanzado puede seguir sin permiso para un
    /// espacio o una herramienta, y el kernel deniega igual.
    pub fn reachable(&self, from: &str, to: &str, port: u16) -> bool {
        if !self.enabled || from == to {
            return false;
        }
        let (Some(a), Some(b)) = (self.member(from), self.member(to)) else {
            return false;
        };
        let _ = (a, b);
        // El grupo del circulo lo pone el plan de firma siempre, asi que el
        // firewall deja pasar el puerto de Tylluan entre miembros. Los
        // grupos extra del operador importan en autorizacion, no aqui.
        port == self.tylluan_port
    }

    /// Emite YAML por miembro + plan de certificados (JSON) en `dir`.
    /// No sobrescribe ficheros existentes salvo `force` (decision explicita
    /// del operador). Devuelve las rutas escritas.
    pub fn emit_to_dir(&self, dir: &Path, force: bool) -> Result<Vec<PathBuf>, String> {
        self.validate()?;
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("no se pudo crear {}: {e}", dir.display()))?;
        let mut written = Vec::new();
        let mut write_one = |path: PathBuf, content: &str| -> Result<(), String> {
            if path.exists() && !force {
                return Err(format!(
                    "{} ya existe; usa --force si quieres regenerarlo",
                    path.display()
                ));
            }
            std::fs::write(&path, content)
                .map_err(|e| format!("no se pudo escribir {}: {e}", path.display()))?;
            written.push(path);
            Ok(())
        };
        for m in &self.members {
            let yaml = self.render_member_yaml(&m.name)?;
            write_one(dir.join(format!("{}.yml", m.name)), &yaml)?;
        }
        let plan = serde_json::json!({
            "circulo": self.name,
            "nebula": "sidecar externo MIT (slackhq/nebula), lo instala el operador",
            "nota": "Tylluan no ejecuta esto: la clave CA se genera en tu maquina y no viaja.",
            "comandos": self.cert_plan()?,
        });
        write_one(
            dir.join("plan-certificados.json"),
            &serde_json::to_string_pretty(&plan).unwrap_or_default(),
        )?;
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn circulo_dos_hogares() -> Circle {
        Circle {
            name: "familia".into(),
            cidr: "10.42.0.0/24".into(),
            enabled: true,
            nebula_port: DEFAULT_NEBULA_PORT,
            tylluan_port: DEFAULT_TYLLUAN_PORT,
            lighthouse: "faro".into(),
            lighthouse_endpoint: "faro.ejemplo.invalid:4242".into(),
            members: vec![
                CircleMember {
                    name: "faro".into(),
                    overlay_ip: "10.42.0.1".into(),
                    peer: String::new(),
                    groups: vec![],
                    cert_not_after_unix: None,
                    revoked: false,
                },
                CircleMember {
                    name: "casa-a".into(),
                    overlay_ip: "10.42.0.2".into(),
                    peer: String::new(),
                    groups: vec![],
                    cert_not_after_unix: None,
                    revoked: false,
                },
                CircleMember {
                    name: "casa-b".into(),
                    overlay_ip: "10.42.0.3".into(),
                    peer: String::new(),
                    groups: vec![],
                    cert_not_after_unix: None,
                    revoked: false,
                },
            ],
            shared_spaces: vec!["familia".into()],
            allow_dangerous_dispatch: false,
        }
    }

    #[test]
    fn yaml_determinista_sin_secretos_y_firewall_minimo() {
        let c = circulo_dos_hogares();
        let a = c.render_member_yaml("casa-a").unwrap();
        let b = c.render_member_yaml("casa-a").unwrap();
        assert_eq!(a, b);
        assert!(a.contains("am_lighthouse: false"));
        assert!(a.contains("\"10.42.0.1\": [\"faro.ejemplo.invalid:4242\"]"));
        assert!(a.contains("port: 47004"));
        assert!(a.contains("group: tylluan-familia"));
        // Sin material de clave: solo rutas relativas.
        assert!(!a.contains("PRIVATE KEY"));
        let faro = c.render_member_yaml("faro").unwrap();
        assert!(faro.contains("am_lighthouse: true"));
    }

    #[test]
    fn plan_certificados_ca_y_firma_por_miembro() {
        let c = circulo_dos_hogares();
        let plan = c.cert_plan().unwrap();
        assert_eq!(plan.len(), 4); // CA + 3 miembros
        assert_eq!(plan[0][1], "ca");
        let casa_a = &plan[2];
        assert!(casa_a.contains(&"10.42.0.2/24".to_string()));
        assert!(casa_a.contains(&"tylluan-familia".to_string()));
    }

    #[test]
    fn validacion_rechaza_red_publica_y_duplicados() {
        let mut c = circulo_dos_hogares();
        c.cidr = "8.8.8.0/24".into();
        assert!(c.validate().unwrap_err().contains("privada"));
        let mut c = circulo_dos_hogares();
        c.members[2].overlay_ip = "10.42.0.2".into();
        assert!(c.validate().unwrap_err().contains("duplicada"));
        let mut c = circulo_dos_hogares();
        c.members[1].overlay_ip = "10.99.0.2".into();
        assert!(c.validate().unwrap_err().contains("fuera de"));
    }

    #[test]
    fn simulacion_dos_hogares_alcanzabilidad_no_es_autorizacion() {
        // Simulacion local honesta: matriz de alcanzabilidad de red. Que
        // casa-a alcance casa-b en 47004 no dice nada de permisos; eso lo
        // prueba federation::nebula::authorize en el kernel.
        let c = circulo_dos_hogares();
        assert!(c.reachable("casa-a", "casa-b", 47004));
        assert!(c.reachable("casa-b", "casa-a", 47004));
        // Otros puertos no pasan el firewall aunque haya tunel.
        assert!(!c.reachable("casa-a", "casa-b", 22));
        assert!(!c.reachable("casa-a", "casa-b", 4242));
        // Desconocido y uno mismo: no.
        assert!(!c.reachable("casa-a", "vecino", 47004));
        assert!(!c.reachable("casa-a", "casa-a", 47004));
        // Interruptor del operador: circulo apagado = sin red nueva.
        let mut apagado = c.clone();
        apagado.enabled = false;
        assert!(!apagado.reachable("casa-a", "casa-b", 47004));
    }

    #[test]
    fn emitir_no_sobrescribe_sin_force() {
        let c = circulo_dos_hogares();
        let dir = std::env::temp_dir().join(format!(
            "tylluan-nebula-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let written = c.emit_to_dir(&dir, false).unwrap();
        assert_eq!(written.len(), 4);
        assert!(c.emit_to_dir(&dir, false).is_err());
        assert!(c.emit_to_dir(&dir, true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_del_operador_apagados() {
        // JSON minimo del operador: enabled y allow_dangerous_dispatch
        // nacen apagados; encenderlos es su decision explicita.
        let c: Circle = serde_json::from_str(
            r#"{"name":"familia","cidr":"10.42.0.0/24","lighthouse":"faro",
                "lighthouse_endpoint":"faro.ejemplo.invalid:4242",
                "members":[
                  {"name":"faro","overlay_ip":"10.42.0.1"},
                  {"name":"casa-a","overlay_ip":"10.42.0.2"}]}"#,
        )
        .unwrap();
        assert!(!c.enabled);
        assert!(!c.allow_dangerous_dispatch);
        assert!(c.shared_spaces.is_empty(), "sin listar espacios no se replica nada");
        assert_eq!(c.members[1].peer_name(), "casa-a", "vinculo por defecto = nombre");
        assert_eq!(c.nebula_port, 4242);
        assert_eq!(c.tylluan_port, 47004);
        c.validate().unwrap();
    }
}
