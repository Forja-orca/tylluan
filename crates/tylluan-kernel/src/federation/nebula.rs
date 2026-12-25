//! Autorizacion de circulos Nebula (oleada2-D bloque 9; cableado en ruta
//! viva oleada3-D).
//!
//! Cableado vivo: recepcion (`ingest_from_peer`: receive/pull/both/
//! auto-sync), envio (`push_body_for_peer`: push/both/auto-sync), export
//! HTTP y dispatch P2P consultan `authorize_peer` antes de aceptar/enviar
//! hechos o ejecutar una herramienta de otro hogar. La identidad del
//! miembro sale del par AUTENTICADO (token bearer o clave Noise resuelta
//! a la fila del par), nunca de un nombre que el remoto declare.
//!
//! Interruptor del operador (anti-jaula): sin `[federation.circle]` en
//! `tylluan.toml`, o con `enabled = false`, esta puerta NO manda y la
//! federacion sigue como siempre con los permisos por par (uso normal sin
//! friccion). Con `enabled = true` es puerta dura SOLO sobre el efecto
//! externo (replicar a/desde otro hogar y dispatch remoto): la lectura y
//! escritura local no se tocan. Apagarlo devuelve el mando al operador.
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
//! - Espacio compartido -> exige interseccion: el espacio listado en
//!   `shared_spaces` del circulo (que puede replicarse) Y permiso explicito
//!   por espacio y direccion en el par. Sin una de las dos, deniega.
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

use tylluan_common::nebula_circle::{Circle, CircleMember};

use super::permissions::{PeerPermissions, DANGEROUS_DISPATCH_FAMILIES};
use super::FederationPeer;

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
///
/// El nombre solo vale si es unico: con dos miembros llamados igual, buscar
/// por nombre elegiria al primero y un segundo revocado pasaria como el
/// primero. Nombre duplicado = ambiguo y deniega en llano; la ruta viva
/// (`authorize_peer`) no pasa por aqui, comprueba el miembro ya resuelto
/// desde el par autenticado, por referencia.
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
    let mut matches = circle.members.iter().filter(|m| m.name == member_name);
    let member = match (matches.next(), matches.next()) {
        (Some(member), None) => member,
        (None, _) => {
            return deny(format!(
                "'{member_name}' no es miembro del circulo '{}': alcanzable no es autorizado",
                circle.name
            ));
        }
        (Some(_), Some(_)) => {
            return deny(format!(
                "hay varios miembros llamados '{member_name}' en el circulo '{}': nombre duplicado, ambiguo. Renombra uno en la config; por nombre no se puede saber cual es",
                circle.name
            ));
        }
    };
    authorize_resolved(circle, member, permissions, action, now_unix)
}

/// Como `authorize`, pero sobre el miembro YA resuelto (por referencia,
/// nunca re-buscado por nombre): es la ruta viva del par autenticado, asi
/// un miembro revocado no hereda el estado de otro con su mismo nombre.
fn authorize_resolved(
    circle: &Circle,
    member: &CircleMember,
    permissions: &PeerPermissions,
    action: &CircleAction,
    now_unix: u64,
) -> CircleDecision {
    if !circle.enabled {
        return deny(
            "circulo apagado por el operador (enabled = false): sin red de circulo no hay autorizacion por esta via",
        );
    }
    if let Err(decision) = check_resolved_member(member, now_unix) {
        return decision;
    }
    match action {
        CircleAction::ReceiveSpace(space) => {
            if !circle.shared_spaces.iter().any(|s| s == space) {
                deny(format!(
                    "el espacio '{space}' no esta en shared_spaces del circulo '{}': el operador no lo ha puesto a replicar por el circulo",
                    circle.name
                ))
            } else if permissions.may_receive_space(space) {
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
            if !circle.shared_spaces.iter().any(|s| s == space) {
                deny(format!(
                    "el espacio '{space}' no esta en shared_spaces del circulo '{}': el operador no lo ha puesto a replicar por el circulo",
                    circle.name
                ))
            } else if permissions.may_send_space(space) {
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

/// Comprobacion del miembro resuelto (no revocado, certificado vigente),
/// sobre ESA fila por referencia: nunca re-busca por nombre, que con un
/// nombre duplicado devolveria al primer miembro y dejaria pasar a un
/// segundo revocado o caducado. Separada para que las rutas de envio
/// puedan denegar una vez por par (auditable) en vez de una vez por nodo.
fn check_resolved_member(member: &CircleMember, now_unix: u64) -> Result<(), CircleDecision> {
    if member.revoked {
        return Err(deny(format!(
            "'{}' esta revocado por el operador: el tunel puede seguir llegando, la autorizacion no",
            member.name
        )));
    }
    if let Some(not_after) = member.cert_not_after_unix
        && not_after <= now_unix
    {
        return Err(deny(format!(
            "certificado de '{}' caducado: renuevalo con el plan nebula-cert",
            member.name
        )));
    }
    Ok(())
}

/// Resuelve el miembro desde el par autenticado. `Err(decision)` = denegado
/// en llano (sin vinculo o vinculo ambiguo); nunca se acepta un nombre
/// declarado por el remoto.
fn member_for_authenticated_peer<'a>(
    circle: &'a Circle,
    peer: &FederationPeer,
) -> Result<&'a CircleMember, CircleDecision> {
    let bound = circle.members_for_peer(&peer.name);
    match bound.as_slice() {
        [member] => Ok(member),
        [] => Err(deny(format!(
            "el par autenticado '{}' no esta ligado a ningun miembro del circulo '{}': con el circulo encendido solo replican sus miembros (ligalo con peer = \"{}\" en un miembro, o apaga el circulo)",
            peer.name, circle.name, peer.name
        ))),
        _ => Err(deny(format!(
            "el par autenticado '{}' esta ligado a varios miembros del circulo '{}': vinculo ambiguo, deja uno solo en la config",
            peer.name, circle.name
        ))),
    }
}

/// Puerta viva de circulo para un par ya autenticado.
///
/// - `None`: no hay circulo o esta apagado por el operador -> esta puerta
///   no manda; la ruta sigue con los permisos por par de siempre (uso
///   normal sin friccion ni regresion).
/// - `Some(decision)`: circulo encendido -> decide sobre el miembro
///   ligado al par autenticado (por referencia, nunca re-buscado por
///   nombre) con los permisos de ese par.
pub fn authorize_peer(
    circle: Option<&Circle>,
    peer: &FederationPeer,
    action: &CircleAction,
    now_unix: u64,
) -> Option<CircleDecision> {
    let circle = circle.filter(|c| c.enabled)?;
    Some(match member_for_authenticated_peer(circle, peer) {
        // Por referencia: re-buscar por member.name devolveria al primer
        // miembro con ese nombre y un segundo revocado pasaria como el.
        Ok(member) => {
            authorize_resolved(circle, member, &peer.permissions, action, now_unix)
        }
        Err(decision) => decision,
    })
}

/// Como `authorize_peer` pero solo la parte de miembro (sin accion): para
/// que envio/export denieguen y auditen una vez por par antes de mirar
/// nodos. `None` = circulo ausente/apagado, no manda.
pub fn authorize_peer_member(
    circle: Option<&Circle>,
    peer: &FederationPeer,
    now_unix: u64,
) -> Option<CircleDecision> {
    let circle = circle.filter(|c| c.enabled)?;
    Some(match member_for_authenticated_peer(circle, peer) {
        Ok(member) => match check_resolved_member(member, now_unix) {
            Ok(()) => allow(format!(
                "'{}' es miembro vigente del circulo '{}'",
                member.name, circle.name
            )),
            Err(decision) => decision,
        },
        Err(decision) => decision,
    })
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
                    peer: String::new(),
                    groups: vec![],
                    cert_not_after_unix: None,
                    revoked: false,
                })
                .collect(),
            shared_spaces: vec!["familia".into()],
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

    fn par_autenticado(name: &str, permissions: PeerPermissions) -> FederationPeer {
        FederationPeer {
            name: name.into(),
            url: "http://10.42.0.3:47004".into(),
            auth_token: "tok".into(),
            shared_secret: String::new(),
            last_sync: None,
            approved: true,
            added_at: 0,
            ed25519_pubkey: String::new(),
            external_address: String::new(),
            permissions,
        }
    }

    #[test]
    fn shared_spaces_es_interseccion_con_permisos_del_par() {
        let mut c = circulo();
        let p = permisos_familia();
        // Permiso del par si, pero el operador no lo puso a replicar: deniega.
        c.shared_spaces = vec!["otro".into()];
        let d = authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000);
        assert!(!d.allowed && d.reasons[0].contains("shared_spaces"), "{d:?}");
        // En shared_spaces pero sin permiso del par: deniega igual.
        c.shared_spaces = vec!["familia".into()];
        let sin = PeerPermissions::default();
        assert!(
            !authorize(&c, "casa-a", &sin, &CircleAction::SendSpace("familia".into()), 1_000)
                .allowed
        );
        // Vacio = no se replica nada por el circulo (fail-closed).
        c.shared_spaces = vec![];
        assert!(
            !authorize(&c, "casa-a", &p, &CircleAction::ReceiveSpace("familia".into()), 1_000)
                .allowed
        );
    }

    #[test]
    fn authorize_peer_sin_circulo_o_apagado_no_manda() {
        let p = permisos_familia();
        let peer = par_autenticado("casa-a", p);
        let accion = CircleAction::ReceiveSpace("familia".into());
        assert!(authorize_peer(None, &peer, &accion, 1_000).is_none());
        let mut apagado = circulo();
        apagado.enabled = false;
        assert!(authorize_peer(Some(&apagado), &peer, &accion, 1_000).is_none());
        assert!(authorize_peer_member(Some(&apagado), &peer, 1_000).is_none());
    }

    #[test]
    fn authorize_peer_liga_al_par_autenticado_no_al_nombre_declarado() {
        let mut c = circulo();
        // El miembro se llama casa-b pero esta ligado al par "hogar-b".
        c.members[2].peer = "hogar-b".into();
        let p = permisos_familia();
        let accion = CircleAction::ReceiveSpace("familia".into());
        // Par autenticado hogar-b: pasa como miembro casa-b.
        let hogar_b = par_autenticado("hogar-b", p.clone());
        assert!(authorize_peer(Some(&c), &hogar_b, &accion, 1_000).unwrap().allowed);
        // Un par que se llame casa-b (nombre del miembro) pero sin vinculo:
        // deniega; llamarse como el miembro no basta.
        let impostor = par_autenticado("casa-b", p.clone());
        let d = authorize_peer(Some(&c), &impostor, &accion, 1_000).unwrap();
        assert!(!d.allowed && d.reasons[0].contains("no esta ligado"), "{d:?}");
        // Par aprobado con permisos pero fuera del circulo: deniega.
        let vecino = par_autenticado("vecino", p);
        assert!(!authorize_peer(Some(&c), &vecino, &accion, 1_000).unwrap().allowed);
        assert!(!authorize_peer_member(Some(&c), &vecino, 1_000).unwrap().allowed);
    }

    #[test]
    fn authorize_peer_vinculo_ambiguo_deniega_en_llano() {
        let mut c = circulo();
        c.members[1].peer = "casa-a".into();
        c.members[2].peer = "casa-a".into();
        let peer = par_autenticado("casa-a", permisos_familia());
        let d = authorize_peer(
            Some(&c),
            &peer,
            &CircleAction::ReceiveSpace("familia".into()),
            1_000,
        )
        .unwrap();
        assert!(!d.allowed && d.reasons[0].contains("ambiguo"), "{d:?}");
    }

    #[test]
    fn nombre_duplicado_segundo_revocado_deniega_y_legitimo_pasa() {
        // Regresion revision F oleada3-D: dos miembros con el mismo name,
        // ligados a pares distintos; el segundo esta revocado. Re-buscar
        // por nombre devolvia al primero (vigente) y el revocado pasaba.
        let mut c = circulo();
        c.members[1].peer = "hogar-legitimo".into();
        c.members[2].name = c.members[1].name.clone();
        c.members[2].peer = "hogar-revocado".into();
        c.members[2].revoked = true;
        let accion = CircleAction::ReceiveSpace("familia".into());

        // El legitimo (primero, vigente) sigue pasando: sin jaula.
        let legitimo = par_autenticado("hogar-legitimo", permisos_familia());
        assert!(
            authorize_peer(Some(&c), &legitimo, &accion, 1_000).unwrap().allowed,
            "el miembro legitimo no debe pagar el duplicado ajeno"
        );
        assert!(authorize_peer_member(Some(&c), &legitimo, 1_000).unwrap().allowed);

        // El segundo, revocado, deniega en ambas puertas vivas.
        let revocado = par_autenticado("hogar-revocado", permisos_familia());
        let d = authorize_peer(Some(&c), &revocado, &accion, 1_000).unwrap();
        assert!(!d.allowed && d.reasons[0].contains("revocado"), "{d:?}");
        let d = authorize_peer_member(Some(&c), &revocado, 1_000).unwrap();
        assert!(!d.allowed && d.reasons[0].contains("revocado"), "{d:?}");

        // Y por nombre a secas es ambiguo: deniega en llano, no elige uno.
        let d = authorize(&c, "casa-a", &permisos_familia(), &accion, 1_000);
        assert!(!d.allowed && d.reasons[0].contains("duplicado"), "{d:?}");
    }
}
