use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::gossip::{GossipEngine, HardwareCaps};

/// Hardware + software capabilities reported by a peer in the mesh.
#[derive(Debug, Clone)]
pub struct CapabilityRecord {
    /// Reachable address (IP:port or .onion).
    pub addr: String,
    /// Hardware specs (RAM, GPU, load).
    pub hardware: HardwareCaps,
    /// Guild capabilities (e.g. "bash", "git", "vision").
    pub capabilities: Vec<String>,
    /// Gossip clock — higher = newer.
    pub clock: u64,
}

/// Tracks peer capabilities with TTL expiry.
///
/// Ingested from GossipEngine entries. Expired peers are removed by
/// `prune_expired()` which should be called periodically (e.g. every 60s)
/// alongside the gossip background task.
pub struct CapabilityRegistry {
    peers: HashMap<String, (CapabilityRecord, Instant)>,
    ttl: Duration,
}

impl CapabilityRegistry {
    /// Create a new registry with the given TTL.
    /// Peers that haven't been heard from in `ttl` are pruned by `prune_expired()`.
    pub fn new(ttl: Duration) -> Self {
        Self {
            peers: HashMap::new(),
            ttl,
        }
    }

    /// Ingest a single peer entry (typically from a GossipEntry or sync result).
    /// Only updates if the clock is newer than the stored record.
    pub fn ingest(&mut self, node_id: &str, addr: &str, hardware: &HardwareCaps, capabilities: &[String], clock: u64) {
        let now = Instant::now();
        match self.peers.get(node_id) {
            Some((existing, _)) if existing.clock >= clock => return,
            _ => {}
        }
        self.peers.insert(
            node_id.to_string(),
            (
                CapabilityRecord {
                    addr: addr.to_string(),
                    hardware: hardware.clone(),
                    capabilities: capabilities.to_vec(),
                    clock,
                },
                now,
            ),
        );
    }

    /// Bulk-ingest all entries currently stored in a GossipEngine.
    pub fn ingest_from_engine(&mut self, engine: &GossipEngine) {
        for entry in engine.state.all_entries() {
            self.ingest(
                &entry.node_id,
                &entry.addr,
                &entry.hardware,
                &entry.capabilities,
                entry.clock,
            );
        }
    }

    /// Bulk-ingest, but only entries whose `ed25519_pubkey` is in `trusted_pubkeys`.
    ///
    /// This is the trust boundary the router itself deliberately does NOT enforce
    /// (see `DispatchRouter::route` — it is capability-aware, not identity-aware by
    /// design). An entry without a pubkey, or with one not in the trusted set, still
    /// propagates through gossip to other nodes (fortress, not cage — we don't cut
    /// off the network), but it never enters THIS registry, so `DispatchRouter` can
    /// never route compute to it. `trusted_pubkeys` should be built from
    /// `FederationPeer`s with `approved == true` and a non-empty `ed25519_pubkey`.
    pub fn ingest_from_engine_trusted(
        &mut self,
        engine: &GossipEngine,
        trusted_pubkeys: &std::collections::HashSet<String>,
    ) {
        for entry in engine.state.all_entries() {
            // B30: confianza = pubkey aprobada Y prueba de posesion.
            let is_trusted = entry.has_valid_possession_proof()
                && entry
                    .ed25519_pubkey
                    .as_deref()
                    .is_some_and(|pk| {
                        trusted_pubkeys.contains(&pk.trim().to_ascii_lowercase())
                    });
            if !is_trusted {
                continue;
            }
            self.ingest(
                &entry.node_id,
                &entry.addr,
                &entry.hardware,
                &entry.capabilities,
                entry.clock,
            );
        }
    }

    /// Remove all peers whose last update is older than TTL.
    /// Returns the number of pruned peers.
    ///
    /// Fail-closed on uptime: `Instant::now() - ttl` would panic if the
    /// machine has been up for less than `ttl` (Instant is uptime-based), and
    /// a would-be cutoff in the future would wipe EVERY ingested peer from a
    /// freshly booted mesh node (incident 2026-10-12: TTL=3600s test, TTL=300s
    /// production; kernel maintenance task died in cold boots). Correct
    /// semantics for uptime < ttl: nothing can have expired yet, so prune
    /// nothing this tick — the next tick (with enough uptime) expires
    /// normally.
    pub fn prune_expired(&mut self) -> usize {
        // Machine uptime < ttl: no peer can be expired yet; skip this tick.
        let Some(cutoff) = Instant::now().checked_sub(self.ttl) else {
            return 0;
        };
        let before = self.peers.len();
        self.peers.retain(|_, (_, last_seen)| *last_seen >= cutoff);
        before - self.peers.len()
    }

    /// Look up a peer by node_id.
    pub fn get_peer(&self, node_id: &str) -> Option<&(CapabilityRecord, Instant)> {
        self.peers.get(node_id)
    }

    /// Iterate over all known peers.
    pub fn all_peers(&self) -> impl Iterator<Item = (&String, &(CapabilityRecord, Instant))> {
        self.peers.iter()
    }

    /// Number of peers currently tracked.
    pub fn len(&self) -> usize {
        self.peers.len()
    }

    /// Returns true if no peers are tracked.
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gossip::{GossipConfig, GossipEngine};

    /// Incident 2026-10-12: `Instant::now() - ttl` overflows before the
    /// machine has been up for ttl, killing the kernel maintenance task in
    /// cold boots and wiping every freshly ingested peer. Behavior fix:
    /// with uptime < ttl, prune_expired must be a no-op (prune 0), never
    /// panic and never purge anything.
    #[test]
    fn test_prune_expired_before_ttl_uptime_is_noop() {
        let mut reg = CapabilityRegistry::new(Duration::from_secs(3600));
        let hw = HardwareCaps { ram_mb: 4096, has_gpu: false, load_avg: 0.5, supports_p2p: false, tcp_port: None };
        reg.ingest("node-cold-boot", "10.0.0.1:9000", &hw, &["bash".into()], 1);

        // CI runners and freshly booted dedicated nodes have < 3600s uptime;
        // on such hosts the old `Instant::now() - ttl` panicked here. On a
        // long-uptime machine the peer was just ingested (last_seen = now),
        // so it survives the cutoff either way; asserting 0 covers both.
        assert_eq!(reg.prune_expired(), 0, "fresh peer must survive prune_expired");
        assert_eq!(reg.len(), 1);
    }

    /// Deterministic on any machine: no `Instant` can be `Duration::MAX` old,
    /// so `checked_sub` is always `None` here, whatever the uptime.
    #[test]
    fn test_prune_expired_with_unrepresentable_cutoff_is_noop() {
        let mut reg = CapabilityRegistry::new(Duration::MAX);
        let hw = HardwareCaps { ram_mb: 4096, has_gpu: false, load_avg: 0.5, supports_p2p: false, tcp_port: None };
        reg.ingest("node-a", "10.0.0.1:9000", &hw, &["bash".into()], 1);
        assert_eq!(reg.prune_expired(), 0);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn test_capability_registry_new_is_empty() {
        let reg = CapabilityRegistry::new(Duration::from_secs(300));
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn test_capability_registry_ingest_and_lookup() {
        let mut reg = CapabilityRegistry::new(Duration::from_secs(300));
        let hw = HardwareCaps { ram_mb: 4096, has_gpu: false, load_avg: 0.5, supports_p2p: false, tcp_port: None };

        reg.ingest("node-a", "10.0.0.1:9000", &hw, &["bash".into(), "git".into()], 5);
        assert_eq!(reg.len(), 1);

        let (record, _) = reg.get_peer("node-a").unwrap();
        assert_eq!(record.addr, "10.0.0.1:9000");
        assert_eq!(record.hardware.ram_mb, 4096);
        assert_eq!(record.capabilities, vec!["bash", "git"]);
    }

    #[test]
    fn test_ingest_from_engine_trusted_filters_unapproved_peer() {
        use crate::gossip::message::GossipEntry;
        use std::collections::HashSet;

        let mut engine = GossipEngine::new("local".into(), GossipConfig::default());
        let hw = HardwareCaps { ram_mb: 32768, has_gpu: true, load_avg: 0.1, supports_p2p: false, tcp_port: None };
        // B30: las entradas que anuncian pubkey llevan prueba de posesion
        // (firma del dueno); el par de confianza y el extrano firman con
        // sus identidades reales, como en produccion.
        let dir = std::env::temp_dir().join(format!("tylluan_cap_sig_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let trusted_id =
            crate::identity::NodeIdentity::load_or_create(&dir.join("trusted.key")).unwrap();
        let stranger_id =
            crate::identity::NodeIdentity::load_or_create(&dir.join("stranger.key")).unwrap();
        let mut trusted_entry = GossipEntry {
            node_id: String::new(),
            addr: "10.0.0.1:9000".into(),
            capabilities: vec!["inference:llama-3-8b-q4".into()],
            hardware: hw.clone(),
            clock: 1,
            ed25519_pubkey: None,
            signature: None,
        };
        trusted_entry.sign(&trusted_id);
        let trusted_node = trusted_entry.node_id.clone();
        let mut stranger_entry = GossipEntry {
            node_id: String::new(),
            addr: "203.0.113.9:9000".into(),
            capabilities: vec!["inference:llama-3-8b-q4".into()],
            hardware: hw,
            clock: 1,
            ed25519_pubkey: None,
            signature: None,
        };
        stranger_entry.sign(&stranger_id);
        let stranger_node = stranger_entry.node_id.clone();
        engine.store_entries(&[trusted_entry, stranger_entry]);

        let trusted: HashSet<String> =
            [trusted_id.public_key_hex().to_string()].into_iter().collect();
        let mut reg = CapabilityRegistry::new(Duration::from_secs(300));
        reg.ingest_from_engine_trusted(&engine, &trusted);

        assert_eq!(reg.len(), 1, "only the trusted peer's capabilities should be ingested");
        assert!(reg.get_peer(&trusted_node).is_some());
        assert!(
            reg.get_peer(&stranger_node).is_none(),
            "an approved-less peer's capabilities must never reach the registry the router reads from"
        );
    }

    #[test]
    fn test_ingest_from_engine_trusted_rejects_missing_pubkey() {
        use crate::gossip::message::GossipEntry;
        use std::collections::HashSet;

        let mut engine = GossipEngine::new("local".into(), GossipConfig::default());
        let hw = HardwareCaps { ram_mb: 8192, has_gpu: false, load_avg: 0.2, supports_p2p: false, tcp_port: None };
        engine.store_entries(&[GossipEntry {
            node_id: "no-pubkey-peer".into(),
            addr: "10.0.0.5:9000".into(),
            capabilities: vec!["bash".into()],
            hardware: hw,
            clock: 1,
            ed25519_pubkey: None,
            signature: None,
        }]);

        // Even if this exact address string were (implausibly) in the trusted set,
        // a peer that never presented a pubkey cannot be matched to identity at all.
        let trusted: HashSet<String> = HashSet::new();
        let mut reg = CapabilityRegistry::new(Duration::from_secs(300));
        reg.ingest_from_engine_trusted(&engine, &trusted);

        assert!(reg.is_empty(), "entries without a pubkey must never be trusted by default");
    }

    #[test]
    fn test_capability_registry_stale_clock_ignored() {
        let mut reg = CapabilityRegistry::new(Duration::from_secs(300));
        let hw = HardwareCaps { ram_mb: 4096, has_gpu: false, load_avg: 0.5, supports_p2p: false, tcp_port: None };

        reg.ingest("node-a", "10.0.0.1:9000", &hw, &["bash".into()], 10);
        // stale write with lower clock
        reg.ingest("node-a", "10.0.0.1:9001", &hw, &["old".into()], 5);

        let (record, _) = reg.get_peer("node-a").unwrap();
        assert_eq!(record.addr, "10.0.0.1:9000", "stale write must not overwrite");
        assert_eq!(record.clock, 10);
    }

    #[test]
    fn test_capability_registry_prune_expired() {
        // Use a TTL of 0 so entries are immediately expired
        let mut reg = CapabilityRegistry::new(Duration::from_secs(0));
        let hw = HardwareCaps::default();

        reg.ingest("node-a", "10.0.0.1:9000", &hw, &[], 1);
        reg.ingest("node-b", "10.0.0.2:9000", &hw, &[], 2);

        // Sleep a tiny bit so Instant::now advances past TTL=0
        std::thread::sleep(std::time::Duration::from_millis(10));
        let pruned = reg.prune_expired();
        assert!(pruned >= 1, "should prune at least 1 expired peer, got {pruned}");
        assert!(reg.is_empty(), "all peers should be pruned with TTL=0");
    }

    #[tokio::test]
    async fn test_capability_registry_ingest_from_engine() {
        let mut engine = GossipEngine::new("self".into(), GossipConfig::default());
        engine.advance_clock();

        let entry = engine.local_entry("127.0.0.1:9000", vec!["bash".into()], HardwareCaps { ram_mb: 2048, has_gpu: false, load_avg: 0.3, supports_p2p: false, tcp_port: None });
        engine.store_entries(&[entry]);

        let mut reg = CapabilityRegistry::new(Duration::from_secs(300));
        reg.ingest_from_engine(&engine);
        assert!(!reg.is_empty(), "registry should have entries after ingestion");
        let (record, _) = reg.get_peer("self").unwrap();
        assert_eq!(record.hardware.ram_mb, 2048);
    }

    #[test]
    fn test_capability_registry_default_ttl() {
        let reg = CapabilityRegistry::new(Duration::from_secs(300));
        assert_eq!(reg.ttl, Duration::from_secs(300));
    }
}
