//! Autorizacion de circulos Nebula (oleada2-D bloque 9).
//!
//! LIMITE (F oleada2): `authorize` aun NO se consulta en la ruta viva de
//! federacion; es el contrato testeado pendiente de cableado con config
//! del circulo apagada por defecto. No es proteccion activa todavia.
//!
//! Nebula (MIT, sidecar externo) solo da alcanzabilidad: un tunel que llega
//! a otro hogar. Eso NO autoriza nada. Esta es la puerta que decide, con
//! los permisos de federacion que ya existen (`PeerPermissions`):
//!
//! - Circulo apagado por el operador -> deniega (y sin circulo, el uso
//!   normal de Tylluan no cambia: esta puerta solo se consulta para trafico
//!   que viene por el circulo).
//! - Miembro desconocido, revocado o con certificado caducado -> deniega,
//!   aunque el tunel siga alcanzando el hogar.
//! - Espacio compartido -> exige permiso explicito por espacio y direccion
//!   (el operador lo concede; sin permiso, deniega).
//! - Dispatch de herramienta normal -> exige estar en la lista exacta
//!   `guild.tool` del operador.
//! - Dispatch peligroso (bash/filesystem/code: ejecuta codigo) -> puerta
//!   dura extra: ademas de la lista, exige
//!   `allow_dangerous_dispatch = true` en el circulo. Apagado por defecto,
//!   encendible por el operador a sabiendas. Es la unica friccion extra y
//!   solo en el efecto peligroso, no en el uso normal.
//!
//! Las razones salen en lenguaje llano para que el operador entienda un
//! denegado sin leer codigo.

use tylluan_common::nebula_circle::Circle;

use super::permissions::{PeerPermissions, DANGEROUS_DISPATCH_FAMILIES};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CircleAction {
    /// Recibir notas de un espacio que el otro hogar empuja.
    ReceiveSpace(String),
    /// Enviar notas de un espacio al otro hogar.
    SendSpace(String),
    /// Ejecutar una herramienta de guild en este hogar a peticion del otro.
    Dispatch { guild: String, tool: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircleDecision {
    pub allowed: bool,
    /// Motivos en llano; en un denegado, el primero es la causa.
    pub reasons: Vec<String>,
}

fn deny(reason: impl Into<String>) -> CircleDecision {
    CircleDecision {
        allowed: false,
        reasons: vec![reason.into()],
    }
}

fn allow(reason: impl Into<String>) -> CircleDecision {
    CircleDecision {
        allowed: true,
        reasons: vec![reason.into()],
    }
}

/// Decide si `member_name` puede hacer `action` en este hogar.
/// `permissions` son los permisos de federacion que el operador concedio a
/// ese par; `now_unix` permite probar caducidad sin reloj real.
pub fn authorize(
    circle: &Circle,
    member_name: &str,
    permissions: &PeerPermissions,
    action: &CircleAction,
    now_unix: u64,
) -> CircleDecision {
    if !circle.enabled {
        return deny(
            "circulo apagado por el operador (enabled = false): sin red de circulo no hay autorizacion por esta via",
        );
    }
    let Some(member) = circle.member(member_name) else {
        return deny(format!(
            "'{member_name}' no es miembro del circulo '{}': alcanzable no es autorizado",
            circle.name
        ));
    };
    if member.revoked {
        return deny(format!(
            "'{member_name}' esta revocado por el operador: el tunel puede seguir llegando, la autorizacion no"
        ));
    }
    if let Some(not_after) = member.cert_not_after_unix
        && not_after <= now_unix
    {
        return deny(format!(
            "certificado de '{member_name}' caducado: renuevalo con el plan nebula-cert"
        ));
    }
    match action {
        CircleAction::ReceiveSpace(space) => {
            if permissions.may_receive_space(space) {
                allow(format!(
                    "espacio '{space}' compartido contigo por decision del operador"
                ))
            } else {
                deny(format!(
                    "sin permiso para recibir el espacio '{space}': el operador no lo ha compartido con este hogar"
                ))
            }
        }
        CircleAction::SendSpace(space) => {
            if permissions.may_send_space(space) {
                allow(format!(
                    "espacio '{space}' compartido hacia este hogar por decision del operador"
                ))
            } else {
                deny(format!(
                    "sin permiso para enviar el espacio '{space}' a este hogar"
                ))
            }
        }
        CircleAction::Dispatch { guild, tool } => {
            if !permissions.may_dispatch(guild, tool) {
                return deny(format!(
                    "herramienta '{guild}.{tool}' no esta en la lista que el operador concedio a este hogar"
                ));
            }
            if DANGEROUS_DISPATCH_FAMILIES.contains(&guild.as_str())
                && !circle.allow_dangerous_dispatch
            {
                return deny(format!(
                    "'{guild}.{tool}' ejecuta codigo: puerta dura cerrada. Si el operador lo decide, allow_dangerous_dispatch = true en el circulo"
                ));
            }
            allow(format!(
                "herramienta '{guild}.{tool}' concedida por el operador"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::permissions::{Direction, SpacePermission};
    use tylluan_common::nebula_circle::{CircleMember, DEFAULT_NEBULA_PORT, DEFAULT_TYLLUAN_PORT};

    fn circulo() -> Circle {
        Circle {
            name: "familia".into(),
            cidr: "10.42.0.0/24".into(),
            enabled: true,
            nebula_port: DEFAULT_NEBULA_PORT,
            tylluan_port: DEFAULT_TYLLUAN_PORT,
            lighthouse: "faro".into(),
            lighthouse_endpoint: "faro.ejemplo.invalid:4242".into(),
            members: ["faro", "casa-a", "casa-b"]
                .iter()
                .enumerate()
                .map(|(i, name)| CircleMember {
                    name: name.to_string(),
                    overlay_ip: format!("10.42.0.{}", i + 1),
                    groups: vec![],
                    cert_not_after_unix: None,
                    revoked: false,
                })
                .collect(),
            allow_dangerous_dispatch: false,
        }
    }

    fn permisos_familia() -> PeerPermissions {
        PeerPermissions {
            sync_spaces: vec![SpacePermission {
                space: "familia".into(),
                direction: Direction::Both,
            }],
            dispatch_allow: vec!["web.search".into(), "bash.execute".into()],
            coloquio_channels: vec![],
        }
    }

    #[test]
    fn alcanzable_no_es_autorizado() {
        let c = circulo();
        // La red llega (simulacion local)...
        assert!(c.reachable("casa-a", "casa-b", 47004));
        // ...pero sin permiso de espacio, la autorizacion deniega.
        let sin_permisos = PeerPermissions::default();
        let d = authorize(
            &c,
            "casa-a",
            &sin_permisos,
            &CircleAction::ReceiveSpace("familia".into()),
            1_000,
        );
        assert!(!d.allowed, "{d:?}");
        // Y un desconocido alcanzable por error de red tampoco pasa.
        let d = authorize(
            &c,
            "vecino",
            &permisos_familia(),
            &CircleAction::ReceiveSpace("familia".into()),
            1_000,
        );
        assert!(!d.allowed);
    }

    #[test]
    fn uso_normal_con_permiso_no_se_bloquea() {
        let c = circulo();
        let p = permisos_familia();
        assert!(
            authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000)
                .allowed
        );
        assert!(
            authorize(&c, "casa-a", &p, &CircleAction::SendSpace("familia".into()), 1_000)
                .allowed
        );
        assert!(
            authorize(
                &c,
                "casa-a",
                &p,
                &CircleAction::Dispatch { guild: "web".into(), tool: "search".into() },
                1_000
            )
            .allowed
        );
    }

    #[test]
    fn puerta_dura_solo_en_dispatch_peligroso_y_operador_manda() {
        let mut c = circulo();
        let p = permisos_familia();
        let bash = CircleAction::Dispatch {
            guild: "bash".into(),
            tool: "execute".into(),
        };
        // En la lista del operador, pero ejecuta codigo: denegado por defecto.
        let d = authorize(&c, "casa-a", &p, &bash, 1_000);
        assert!(!d.allowed);
        assert!(d.reasons[0].contains("allow_dangerous_dispatch"), "{d:?}");
        // El operador puede encenderlo a sabiendas.
        c.allow_dangerous_dispatch = true;
        assert!(authorize(&c, "casa-a", &p, &bash, 1_000).allowed);
        // Y puede apagar el circulo entero: deniega todo por esta via.
        c.enabled = false;
        assert!(
            !authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000)
                .allowed
        );
    }

    #[test]
    fn revocado_y_caducado_deniegan_aunque_haya_tunel() {
        let mut c = circulo();
        let p = permisos_familia();
        c.members[1].revoked = true;
        assert!(c.reachable("casa-a", "casa-b", 47004));
        assert!(
            !authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000)
                .allowed
        );
        c.members[1].revoked = false;
        c.members[1].cert_not_after_unix = Some(500);
        assert!(
            !authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000)
                .allowed
        );
        // Antes de caducar, el mismo miembro pasa: es caducidad, no jaula.
        assert!(
            authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 400)
                .allowed
        );
    }
}
