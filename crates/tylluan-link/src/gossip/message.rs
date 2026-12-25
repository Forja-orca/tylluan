use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareCaps {
    pub ram_mb: u32,
    pub has_gpu: bool,
    pub load_avg: f32,
    #[serde(default)]
    pub supports_p2p: bool,
    #[serde(default)]
    pub tcp_port: Option<u16>,
}

impl Default for HardwareCaps {
    fn default() -> Self {
        Self {
            ram_mb: 0,
            has_gpu: false,
            load_avg: 0.0,
            supports_p2p: false,
            tcp_port: None,
        }
    }
}

/// B17 (pentest oleada 3): techo del clock gossip. El clock avanza una
/// vez por intervalo de gossip (30 s por defecto): 10^9 ticks son
/// ~950 años. Un clock mayor es veneno (`u64::MAX` dejaba la entrada
/// inmutable para siempre), no un par longevo.
pub const MAX_GOSSIP_CLOCK: u64 = 1_000_000_000;

/// Revisión ciclo 2 (ventana de clock): cuánto puede adelantarse el
/// clock de una entrada SIN firma al clock local observado. El techo
/// solo no bastaba: `clock = 10^9` sin autenticar congelaba la
/// entrada de la víctima para siempre. Una entrada firmada con prueba
/// de posesión no tiene ventana (su `node_id` deriva de su clave: solo
/// puede envenenarse a sí misma, y tiene recuperación). 128 ticks a
/// 30 s son ~64 minutos de adelanto tolerado; lo que pase se acota a
/// la ventana, así el par legítimo recupera su entrada en cuanto su
/// clock supera la ventana, no dentro de 950 años.
pub const MAX_GOSSIP_CLOCK_AHEAD: u64 = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipEntry {
    pub node_id: String,
    pub addr: String,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub hardware: HardwareCaps,
    pub clock: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_pubkey: Option<String>,
    /// B30: prueba de posesion de `ed25519_pubkey`: firma Ed25519 (hex)
    /// del dueno de la clave sobre la entrada completa. Copiar la pubkey
    /// publica de un par aprobado ya no basta para anunciar su direccion
    /// privada ni para suplantarlo; la firma viaja con la entrada, asi
    /// que un rele puede reenviarla sin tener la clave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl GossipEntry {
    fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = String::from("tylluan-gossip-entry-v1");
        for field in [
            self.node_id.as_str(),
            self.addr.as_str(),
            self.ed25519_pubkey.as_deref().unwrap_or(""),
        ] {
            out.push_str(&format!("|{}:{field}", field.len()));
        }
        out.push_str(&format!("|clock:{}", self.clock));
        for cap in &self.capabilities {
            out.push_str(&format!("|cap:{}:{cap}", cap.len()));
        }
        out.push_str(&format!(
            "|hw:{}:{}:{}:{}:{}",
            self.hardware.ram_mb,
            self.hardware.has_gpu as u8,
            self.hardware.load_avg.to_bits(),
            self.hardware.supports_p2p as u8,
            self.hardware.tcp_port.map(|p| p.to_string()).unwrap_or_default(),
        ));
        out.into_bytes()
    }

    /// Firma la entrada con la identidad del nodo: fija pubkey y
    /// `node_id` derivados de ella y deja la prueba de posesion.
    pub fn sign(&mut self, identity: &crate::identity::NodeIdentity) {
        self.node_id = identity.node_id().to_string();
        self.ed25519_pubkey = Some(identity.public_key_hex().to_string());
        self.signature = Some(hex::encode(identity.sign(&self.canonical_bytes()).to_bytes()));
    }

    /// ¿La entrada demuestra poseer la pubkey que anuncia? Exige firma
    /// valida sobre la entrada completa y que `node_id` sea el derivado
    /// de esa pubkey (la misma derivacion que `NodeIdentity`).
    pub fn has_valid_possession_proof(&self) -> bool {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
        use sha2::{Digest, Sha256};
        let (Some(pubkey), Some(signature)) = (&self.ed25519_pubkey, &self.signature) else {
            return false;
        };
        let Ok(pubkey_bytes) = hex::decode(pubkey.trim()) else { return false };
        if pubkey_bytes.len() != 32 {
            return false;
        }
        let derived_node_id = hex::encode(&Sha256::digest(&pubkey_bytes)[..16]);
        if derived_node_id != self.node_id {
            return false;
        }
        let Ok(sig_bytes) = hex::decode(signature.trim()) else { return false };
        if sig_bytes.len() != 64 {
            return false;
        }
        let mut key_arr = [0u8; 32];
        key_arr.copy_from_slice(&pubkey_bytes);
        let Ok(verifying_key) = VerifyingKey::from_bytes(&key_arr) else { return false };
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(&sig_bytes);
        verifying_key
            .verify(&self.canonical_bytes(), &Signature::from_bytes(&sig_arr))
            .is_ok()
    }

    /// Una entrada sin pubkey no reclama identidad (propaga, no se
    /// confia en ella para rutas privadas ni dispatch). Una que anuncia
    /// pubkey tiene que demostrar que la posee.
    pub fn claim_is_authentic(&self) -> bool {
        match &self.ed25519_pubkey {
            None => true,
            Some(pk) if pk.trim().is_empty() => true,
            Some(_) => self.has_valid_possession_proof(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum GossipMessage {
    Push {
        sender_id: String,
        sender_clock: u64,
        entries: Vec<GossipEntry>,
    },
    Pull {
        sender_id: String,
        cursor: u64,
    },
    PullResponse {
        entries: Vec<GossipEntry>,
    },
}

impl GossipMessage {
    pub fn push(sender_id: String, sender_clock: u64, entries: Vec<GossipEntry>) -> Self {
        Self::Push { sender_id, sender_clock, entries }
    }

    pub fn pull(sender_id: String, cursor: u64) -> Self {
        Self::Pull { sender_id, cursor }
    }

    pub fn pull_response(entries: Vec<GossipEntry>) -> Self {
        Self::PullResponse { entries }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gossip_message_serde() {
        let msg = GossipMessage::push(
            "node1".into(),
            42,
            vec![GossipEntry {
                node_id: "peer1".into(),
                addr: "192.168.1.1:3030".into(),
                capabilities: vec!["mesh".into()],
                hardware: HardwareCaps { ram_mb: 4096, has_gpu: false, load_avg: 0.3, supports_p2p: false, tcp_port: None },
                clock: 1,
                ed25519_pubkey: None,
                signature: None,
            }],
        );
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: GossipMessage = serde_json::from_str(&json).unwrap();
        match decoded {
            GossipMessage::Push { sender_id, sender_clock, entries } => {
                assert_eq!(sender_id, "node1");
                assert_eq!(sender_clock, 42);
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].node_id, "peer1");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn b30_prueba_de_posesion_firma_y_copia_rechazada() {
        let dir = std::env::temp_dir().join(format!("tylluan_gossip_sig_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let identity =
            crate::identity::NodeIdentity::load_or_create(&dir.join("id.key")).unwrap();
        let mut entry = GossipEntry {
            node_id: "lo-que-sea".into(),
            addr: "192.168.1.50:47004".into(),
            capabilities: vec!["mesh".into()],
            hardware: HardwareCaps::default(),
            clock: 7,
            ed25519_pubkey: None,
            signature: None,
        };
        entry.sign(&identity);
        assert!(entry.has_valid_possession_proof(), "par legitimo firmado pasa");
        assert_eq!(entry.node_id, identity.node_id());

        // Ataque B30: copiar la pubkey publica sin tener la clave.
        let mut copia = entry.clone();
        copia.signature = None;
        assert!(!copia.claim_is_authentic(), "pubkey copiada sin firma no vale");
        // Manipular la direccion tras firmar rompe la prueba.
        let mut manipulada = entry.clone();
        manipulada.addr = "127.0.0.1:47004".into();
        assert!(!manipulada.claim_is_authentic());
        // Subir el clock tras firmar tambien.
        let mut clock_falso = entry.clone();
        clock_falso.clock = u64::MAX;
        assert!(!clock_falso.claim_is_authentic());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_pull_serde() {
        let msg = GossipMessage::pull("node1".into(), 10);
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: GossipMessage = serde_json::from_str(&json).unwrap();
        match decoded {
            GossipMessage::Pull { sender_id, cursor } => {
                assert_eq!(sender_id, "node1");
                assert_eq!(cursor, 10);
            }
            _ => panic!("wrong variant"),
        }
    }
}
