//! # TylluanLink P2P — Sovereign Peer-to-Peer Connection
//!
//! TCP-based P2P with HMAC-SHA256 challenge-response handshake.

pub mod capability;
pub mod dispatch;
pub mod dht;
pub mod gossip;
pub mod identity;
pub mod nat;
pub mod noise;
pub mod p2p;
pub mod transport;

use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::{info, warn};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Challenge {
    pub id: String,
    pub nonce: String,
    pub node_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub challenge_id: String,
    pub signature: String,
    pub node_id: String,
}

#[derive(Debug, Clone)]
pub struct Peer {
    pub id: String,
    pub addr: SocketAddr,
    pub connected_at: Instant,
    pub verified: bool,
}

pub struct PeerManager {
    node_id: String,
    master_token: Vec<u8>,
    peers: Arc<RwLock<HashMap<String, Peer>>>,
    #[allow(dead_code)]
    pending: Arc<RwLock<HashMap<String, (String, Instant)>>>,
}

impl PeerManager {
    pub fn new(node_id: String, master_token: String) -> Self {
        Self {
            node_id,
            master_token: master_token.into_bytes(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// C-03 (pentest DOS): challenges pendientes acotados y con poda
    /// por edad (antes solo se retiraban al verificar: flood de
    /// handshakes = memoria sin cota en este listener heredado).
    async fn insert_pending(&self, id: String, nonce: String) {
        let mut pending = self.pending.write().await;
        pending.retain(|_, (_, created)| created.elapsed().as_secs() <= 30);
        if pending.len() >= 1024 {
            // Desaloja el más antiguo; el handshake legítimo reintenta.
            if let Some(oldest) = pending.iter().min_by_key(|(_, (_, c))| *c).map(|(k, _)| k.clone()) {
                pending.remove(&oldest);
            }
        }
        pending.insert(id, (nonce, Instant::now()));
    }

    pub async fn create_challenge(&self, _peer_addr: SocketAddr) -> Challenge {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let mut nonce_bytes = [0u8; 16];
        rng.fill(&mut nonce_bytes);
        let nonce = STANDARD.encode(nonce_bytes);
        let challenge = Challenge {
            id: Uuid::new_v4().to_string(),
            nonce: nonce.clone(),
            node_id: self.node_id.clone(),
        };
        self.insert_pending(challenge.id.clone(), nonce.clone()).await;
        challenge
    }

    pub async fn verify_and_connect(&self, response: &ChallengeResponse, addr: SocketAddr) -> bool {
        let (nonce_stored, expired) = {
            let mut pending = self.pending.write().await;
            if let Some((nonce, created_at)) = pending.remove(&response.challenge_id) {
                if created_at.elapsed().as_secs() > 30 {
                    warn!("TylluanLink: Challenge '{}' expired", response.challenge_id);
                    (None, true)
                } else {
                    (Some(nonce), false)
                }
            } else {
                warn!("TylluanLink: Unknown challenge '{}'", response.challenge_id);
                (None, true)
            }
        };

        if expired {
            return false;
        }

        let nonce = nonce_stored.unwrap();
        let expected = self.sign_nonce(&nonce);
        
        if expected != response.signature {
            warn!("TylluanLink: Invalid signature from {}", addr);
            return false;
        }
        let peer = Peer {
            id: response.node_id.clone(),
            addr,
            connected_at: Instant::now(),
            verified: true,
        };
        if response.node_id.len() > 128 {
            return false;
        }
        {
            let mut peers = self.peers.write().await;
            if !peers.contains_key(&response.node_id) && peers.len() >= 1024 {
                return false;
            }
            peers.insert(response.node_id.clone(), peer);
        }
        info!("TylluanLink: Peer '{}' connected from {}", response.node_id, addr);
        true
    }

    fn sign_nonce(&self, nonce: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(&self.master_token)
            .expect("HMAC can take key of any size");
        mac.update(nonce.as_bytes());
        let result = mac.finalize();
        STANDARD.encode(result.into_bytes())
    }

    pub async fn get_peers(&self) -> Vec<(String, SocketAddr)> {
        let peers = self.peers.read().await;
        peers.values().map(|p| (p.id.clone(), p.addr)).collect()
    }

    pub async fn disconnect_peer(&self, peer_id: &str) {
        if self.peers.write().await.remove(peer_id).is_some() {
            info!("TylluanLink: Peer '{}' disconnected", peer_id);
        }
    }

    #[allow(dead_code)]
    pub async fn is_peer_connected(&self, peer_id: &str) -> bool {
        self.peers.read().await.contains_key(peer_id)
    }
}

// C-10 (D8): el listener/cliente P2P heredado en claro (sin tope de
// conexiones ni timeout de lectura) se borró: la única vía de red es
// `p2p::start_p2p_listener_noise` (Noise, semáforo y timeouts).

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_handshake() {
        let pm = PeerManager::new("node-b".into(), "secret-token".into());
        let addr: SocketAddr = "127.0.0.1:9001".parse().unwrap();

        // 1. Create challenge (Server side)
        let challenge = pm.create_challenge(addr).await;

        // 2. Generate response (Client side simulation)
        let signature = pm.sign_nonce(&challenge.nonce);
        
        let cr = ChallengeResponse {
            challenge_id: challenge.id,
            signature,
            node_id: "node-a".into(),
        };

        // 3. Verify (Server side)
        let result = pm.verify_and_connect(&cr, addr).await;
        
        assert!(result, "Handshake verification failed with real PeerManager API");
    }
}