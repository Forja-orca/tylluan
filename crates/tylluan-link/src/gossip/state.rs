use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use crate::dht::RoutingTable;
use crate::transport::{MeshTransport, TransportError};
use super::message::{
    GossipEntry, GossipMessage, HardwareCaps, MAX_GOSSIP_CLOCK, MAX_GOSSIP_CLOCK_AHEAD,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_GOSSIP_INTERVAL: Duration = Duration::from_secs(30);
pub const DEFAULT_FANOUT: usize = 3;
pub const DEFAULT_MAX_PEER_CURSORS: usize = 100;
pub const DEFAULT_MAX_ENTRIES: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    pub fanout: usize,
    pub max_peer_cursors: usize,
    pub max_entries: usize,
}

impl Default for GossipConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: DEFAULT_GOSSIP_INTERVAL.as_secs(),
            fanout: DEFAULT_FANOUT,
            max_peer_cursors: DEFAULT_MAX_PEER_CURSORS,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipState {
    pub local_node_id: String,
    pub local_clock: u64,
    pub peer_cursors: HashMap<String, u64>,
    #[serde(default)]
    pub seen_by_peers: HashMap<String, u64>,
    pub entries: HashMap<String, GossipEntry>,
    #[serde(default = "default_max_entries")]
    pub max_entries: usize,
    #[serde(default = "default_max_peer_cursors")]
    pub max_peer_cursors: usize,
}

fn default_max_entries() -> usize { DEFAULT_MAX_ENTRIES }
fn default_max_peer_cursors() -> usize { DEFAULT_MAX_PEER_CURSORS }

impl GossipState {
    pub fn new(local_node_id: String) -> Self {
        Self {
            local_node_id,
            local_clock: 0,
            peer_cursors: HashMap::new(),
            seen_by_peers: HashMap::new(),
            entries: HashMap::new(),
            max_entries: DEFAULT_MAX_ENTRIES,
            max_peer_cursors: DEFAULT_MAX_PEER_CURSORS,
        }
    }

    pub fn new_with_limits(local_node_id: String, max_entries: usize, max_peer_cursors: usize) -> Self {
        Self {
            local_node_id,
            local_clock: 0,
            peer_cursors: HashMap::new(),
            seen_by_peers: HashMap::new(),
            entries: HashMap::new(),
            max_entries,
            max_peer_cursors,
        }
    }

    pub fn tick(&mut self) -> u64 {
        // B17: nunca desborda ni supera el techo gossip.
        self.local_clock = self.local_clock.saturating_add(1).min(MAX_GOSSIP_CLOCK);
        self.local_clock
    }

    /// Techo de la ventana de clock sin firma respecto al local.
    fn clock_window_ceiling(&self) -> u64 {
        self.local_clock
            .saturating_add(MAX_GOSSIP_CLOCK_AHEAD)
            .min(MAX_GOSSIP_CLOCK)
    }

    pub fn update_cursor(&mut self, peer_id: &str, clock: u64) {
        // B17: un cursor envenenado (clock extremo) no se guarda; si se
        // guardara, entries_since no volveria a entregar nada de ese par.
        // Revisión ciclo 2: tampoco vale 10^9 bajo el techo — se acota a
        // la ventana local (reenviar de más es inocuo, callar no).
        if clock > MAX_GOSSIP_CLOCK {
            return;
        }
        let clock = clock.min(self.clock_window_ceiling());
        if self.peer_cursors.len() >= self.max_peer_cursors
            && !self.peer_cursors.contains_key(peer_id)
        {
            // Evict the peer with the lowest cursor (least recently synced)
            if let Some(oldest) = self.peer_cursors
                .iter()
                .min_by_key(|(_, c)| *c)
                .map(|(k, _)| k.clone())
            {
                self.peer_cursors.remove(&oldest);
            }
        }
        self.peer_cursors
            .entry(peer_id.to_string())
            .and_modify(|c| *c = (*c).max(clock))
            .or_insert(clock);
    }

    pub fn last_known(&self, peer_id: &str) -> u64 {
        self.peer_cursors.get(peer_id).copied().unwrap_or(0)
    }

    pub fn select_peers(&self, routing_table: &RoutingTable, fanout: usize) -> Vec<crate::dht::KBucketEntry> {
        let mut candidates: Vec<crate::dht::KBucketEntry> = routing_table
            .all_peers()
            .into_iter()
            .filter(|e| e.node_id != self.local_node_id)
            .collect();

        if candidates.len() <= fanout {
            return candidates;
        }

        use rand::seq::SliceRandom;
        let mut rng = rand::thread_rng();
        candidates.shuffle(&mut rng);
        candidates.truncate(fanout);
        candidates
    }

    pub fn store_entry(&mut self, mut entry: GossipEntry) {
        // B17/B30: clock extremo o pubkey anunciada sin prueba de
        // posesion no entran.
        if entry.clock > MAX_GOSSIP_CLOCK || !entry.claim_is_authentic() {
            return;
        }
        // Revisión ciclo 2 (ventana + autenticación):
        // - Firmada con prueba de posesión: sin ventana; su node_id
        //   deriva de su clave, solo puede envenenarse a sí misma.
        // - Sin firma: clock acotado a la ventana local. `10^9` ya no
        //   congela a la víctima: queda en local+128 y el par legítimo
        //   recupera en cuanto su clock supera la ventana.
        // - Sin firma NUNCA sustituye a una firmada del mismo node_id
        //   (quitar pubkey+signature y subir el clock secuestraba la
        //   identidad y su addr). Firmada sustituye a sin-firma aunque
        //   su clock sea menor: la autenticación manda sobre el clock.
        let signed = entry.has_valid_possession_proof();
        if !signed {
            entry.clock = entry.clock.min(self.clock_window_ceiling());
        }
        if let Some(existing) = self.entries.get(&entry.node_id) {
            let existing_signed = existing.has_valid_possession_proof();
            let replace = match (signed, existing_signed) {
                (false, true) => false,
                (true, false) => true,
                (true, true) => {
                    entry.clock > existing.clock
                        // Recuperación: el dueño de la clave puede
                        // des-envenenar su propia entrada con un clock
                        // dentro de ventana (replay de una firmada vieja
                        // solo restaura una addr que él mismo firmó).
                        || (existing.clock > self.clock_window_ceiling()
                            && entry.clock <= self.clock_window_ceiling()
                            && entry.ed25519_pubkey == existing.ed25519_pubkey)
                }
                (false, false) => {
                    entry.clock > existing.clock
                        // Entrada envenenada heredada (persistida antes
                        // de la ventana): la primera sana la sustituye.
                        || existing.clock > self.clock_window_ceiling()
                }
            };
            if replace {
                self.entries.insert(entry.node_id.clone(), entry);
            }
            return;
        }
        if self.entries.len() >= self.max_entries {
            // Evict the entry with the lowest clock (oldest known state)
            if let Some(oldest) = self.entries
                .iter()
                .min_by_key(|(_, e)| e.clock)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(entry.node_id.clone(), entry);
    }

    pub fn store_entries(&mut self, entries: &[GossipEntry]) {
        for e in entries {
            self.store_entry(e.clone());
        }
    }

    pub fn entries_since(&self, cursor: u64) -> Vec<GossipEntry> {
        // B17 recuperacion: un cursor extremo es veneno heredado, no un
        // par al dia; se resincroniza desde cero en vez de callar.
        let cursor = if cursor > self.clock_window_ceiling() {
            0
        } else {
            cursor
        };
        self.entries
            .values()
            .filter(|e| e.clock > cursor)
            .cloned()
            .collect()
    }

    pub fn all_entries(&self) -> Vec<GossipEntry> {
        self.entries.values().cloned().collect()
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn local_entry(&self, addr: &str, capabilities: Vec<String>, hardware: HardwareCaps) -> GossipEntry {
        GossipEntry {
            node_id: self.local_node_id.clone(),
            addr: addr.to_string(),
            capabilities,
            hardware,
            clock: self.local_clock,
            ed25519_pubkey: None,
            signature: None,
        }
    }

    pub fn seen_by(&self, peer_id: &str) -> u64 {
        self.seen_by_peers.get(peer_id).copied().unwrap_or(0)
    }

    pub fn record_seen_by(&mut self, peer_id: &str, clock: u64) {
        if clock > MAX_GOSSIP_CLOCK {
            return;
        }
        let clock = clock.min(self.clock_window_ceiling());
        self.seen_by_peers
            .entry(peer_id.to_string())
            .and_modify(|c| *c = (*c).max(clock))
            .or_insert(clock);
    }

    pub fn save_to(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn load_from(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let json = std::fs::read_to_string(path)?;
        let mut state: Self = serde_json::from_str(&json)?;
        // B17/B30 recuperacion al cargar: fuera entradas envenenadas
        // (clock extremo o pubkey sin prueba) y cursores extremos; el
        // par legitimo vuelve a entrar en el siguiente gossip.
        state.local_clock = state.local_clock.min(MAX_GOSSIP_CLOCK);
        let ceiling = state.clock_window_ceiling();
        // Sin firma sobre la ventana = veneno persistido: fuera, el par
        // legítimo vuelve a entrar en el siguiente gossip. Firmada se
        // conserva (tiene recuperación por su dueño).
        state.entries.retain(|_, e| {
            e.clock <= MAX_GOSSIP_CLOCK
                && e.claim_is_authentic()
                && (e.has_valid_possession_proof() || e.clock <= ceiling)
        });
        for cursor in state
            .peer_cursors
            .values_mut()
            .chain(state.seen_by_peers.values_mut())
        {
            *cursor = (*cursor).min(ceiling);
        }
        state.peer_cursors.retain(|_, c| *c <= MAX_GOSSIP_CLOCK);
        state.seen_by_peers.retain(|_, c| *c <= MAX_GOSSIP_CLOCK);
        Ok(state)
    }
}

pub struct GossipEngine {
    pub state: GossipState,
    pub config: GossipConfig,
}

impl GossipEngine {
    pub fn new(local_node_id: String, config: GossipConfig) -> Self {
        let state = GossipState::new_with_limits(
            local_node_id,
            config.max_entries,
            config.max_peer_cursors,
        );
        Self { state, config }
    }

    pub fn select_gossip_targets(&self, routing_table: &RoutingTable) -> Vec<crate::dht::KBucketEntry> {
        self.state.select_peers(routing_table, self.config.fanout)
    }

    pub fn record_peer_clock(&mut self, peer_id: &str, clock: u64) {
        self.state.update_cursor(peer_id, clock);
    }

    pub fn advance_clock(&mut self) -> u64 {
        self.state.tick()
    }

    pub fn store_entries(&mut self, entries: &[GossipEntry]) {
        self.state.store_entries(entries);
    }

    pub fn entries_since(&self, cursor: u64) -> Vec<GossipEntry> {
        self.state.entries_since(cursor)
    }

    pub fn local_node_id(&self) -> &str {
        &self.state.local_node_id
    }

    pub fn local_entry(&self, addr: &str, capabilities: Vec<String>, hardware: HardwareCaps) -> GossipEntry {
        self.state.local_entry(addr, capabilities, hardware)
    }

    pub async fn perform_sync<T: MeshTransport + ?Sized>(
        &mut self,
        transport: &mut T,
        peer_id: &str,
    ) -> Result<(), TransportError>
    {
        let cursor = self.state.last_known(peer_id);
        let pull = GossipMessage::pull(self.state.local_node_id.clone(), cursor);
        let data = serde_json::to_vec(&pull)
            .map_err(|e| TransportError::Serialize(e.to_string()))?;
        transport.send(&data).await?;

        let resp = transport.receive().await?;
        let msg: GossipMessage = serde_json::from_slice(&resp)
            .map_err(|e| TransportError::Deserialize(e.to_string()))?;
        let entries = match msg {
            GossipMessage::PullResponse { entries } => entries,
            _ => {
                return Err(TransportError::Protocol("expected PullResponse".into()));
            }
        };

        if let Some(max_clock) = entries.iter().map(|e| e.clock).max() {
            self.state.update_cursor(peer_id, max_clock);
        }
        self.state.store_entries(&entries);

        let their_cursor = self.state.seen_by(peer_id);
        let our_entries = self.state.entries_since(their_cursor);
        if !our_entries.is_empty() {
            let push = GossipMessage::push(
                self.state.local_node_id.clone(),
                self.state.local_clock,
                our_entries,
            );
            let data = serde_json::to_vec(&push)
                .map_err(|e| TransportError::Serialize(e.to_string()))?;
            transport.send(&data).await?;
        }

        Ok(())
    }

    pub async fn handle_incoming_message<T: MeshTransport + ?Sized>(
        &mut self,
        transport: &mut T,
        _peer_id: &str,
        msg: &GossipMessage,
    ) -> Result<(), TransportError>
    {
        match msg {
            GossipMessage::Pull { sender_id, cursor } => {
                let entries = self.state.entries_since(*cursor);
                self.state.record_seen_by(sender_id, *cursor);
                let resp = GossipMessage::pull_response(entries);
                let data = serde_json::to_vec(&resp)
                    .map_err(|e| TransportError::Serialize(e.to_string()))?;
                transport.send(&data).await?;
                Ok(())
            }
            GossipMessage::Push { sender_id, sender_clock, entries } => {
                self.state.store_entries(entries);
                self.state.update_cursor(sender_id, *sender_clock);
                Ok(())
            }
            GossipMessage::PullResponse { .. } => {
                Err(TransportError::Protocol("unexpected PullResponse — initiator already processed".into()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dht::RoutingTable;

    fn node_id_from_bytes(input: &[u8]) -> String {
        use sha2::{Sha256, Digest};
        let hash = Sha256::digest(input);
        hex::encode(&hash[..16])
    }

    fn make_entry(node_id: &str, clock: u64) -> GossipEntry {
        GossipEntry {
            node_id: node_id.to_string(),
            addr: format!("127.0.0.1:{}", 3000 + (clock % 1000)),
            capabilities: vec!["mesh".into()],
            hardware: HardwareCaps::default(),
            clock,
            ed25519_pubkey: None,
            signature: None,
        }
    }

    #[test]
    fn test_gossip_state_tick() {
        let mut state = GossipState::new("local".into());
        assert_eq!(state.local_clock, 0);
        assert_eq!(state.tick(), 1);
        assert_eq!(state.tick(), 2);
    }

    #[test]
    fn test_update_cursor() {
        let mut state = GossipState::new("local".into());
        state.update_cursor("peer1", 5);
        assert_eq!(state.last_known("peer1"), 5);
        state.update_cursor("peer1", 3);
        assert_eq!(state.last_known("peer1"), 5);
    }

    #[test]
    fn test_select_peers_excludes_self() {
        let local = node_id_from_bytes(b"local");
        let state = GossipState::new(local.clone());
        let rt = RoutingTable::new(local.clone());
        let peers = state.select_peers(&rt, 5);
        assert!(peers.is_empty());
    }

    #[test]
    fn test_select_peers_respects_fanout() {
        let local = node_id_from_bytes(b"local");
        let state = GossipState::new(local.clone());
        let mut rt = RoutingTable::new(local.clone());
        for i in 0..10 {
            let pid = node_id_from_bytes(format!("peer{i}").as_bytes());
            rt.insert(&pid, format!("192.168.1.{}:3000", i + 1).parse().unwrap(), vec!["mesh".into()], None);
        }
        let peers = state.select_peers(&rt, 3);
        assert_eq!(peers.len(), 3);
    }

    #[test]
    fn test_gossip_engine_new() {
        let engine = GossipEngine::new("local".into(), GossipConfig::default());
        assert_eq!(engine.state.local_node_id, "local");
        assert_eq!(engine.config.fanout, 3);
    }

    #[test]
    fn test_store_and_retrieve_entry() {
        let mut state = GossipState::new("local".into());
        let entry = make_entry("peer1", 1);
        state.store_entry(entry.clone());
        assert_eq!(state.entry_count(), 1);
        let all = state.all_entries();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].node_id, "peer1");
    }

    #[test]
    fn test_store_update_overwrites_if_newer() {
        let mut state = GossipState::new("local".into());
        state.store_entry(make_entry("peer1", 1));
        state.store_entry(make_entry("peer1", 5));
        assert_eq!(state.entry_count(), 1);
        assert_eq!(state.all_entries()[0].clock, 5);
    }

    #[test]
    fn test_store_entry_older_clock_ignored() {
        let mut state = GossipState::new("local".into());
        state.store_entry(make_entry("peer1", 5));
        state.store_entry(make_entry("peer1", 3));
        assert_eq!(state.all_entries()[0].clock, 5);
    }

    #[test]
    fn test_entries_since() {
        let mut state = GossipState::new("local".into());
        state.store_entry(make_entry("peer1", 1));
        state.store_entry(make_entry("peer2", 3));
        state.store_entry(make_entry("peer3", 5));

        let after_2 = state.entries_since(2);
        assert_eq!(after_2.len(), 2);
        assert!(after_2.iter().all(|e| e.clock > 2));

        let after_5 = state.entries_since(5);
        assert!(after_5.is_empty());
    }

    #[test]
    fn test_local_entry() {
        let mut state = GossipState::new("node42".into());
        state.tick();
        let hw = HardwareCaps { ram_mb: 8192, has_gpu: true, load_avg: 0.1, supports_p2p: false, tcp_port: None };
        let entry = state.local_entry("1.2.3.4:3030", vec!["mesh".into()], hw);
        assert_eq!(entry.node_id, "node42");
        assert_eq!(entry.addr, "1.2.3.4:3030");
        assert!(entry.hardware.has_gpu);
        assert_eq!(entry.clock, 1);
    }

    #[test]
    fn test_save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join("tylluan_gossip_test_saveload");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("gossip_state.json");

        let mut state = GossipState::new("node_save".into());
        state.tick();
        state.update_cursor("peer_x", 7);
        state.store_entry(make_entry("peer_y", 3));
        state.save_to(&path).unwrap();

        let loaded = GossipState::load_from(&path).unwrap();
        assert_eq!(loaded.local_node_id, "node_save");
        assert_eq!(loaded.local_clock, 1);
        assert_eq!(loaded.last_known("peer_x"), 7);
        assert_eq!(loaded.entry_count(), 1);
        assert_eq!(loaded.all_entries()[0].clock, 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn b17_clock_extremo_rechazado_y_recuperacion() {
        let mut state = GossipState::new("local".into());
        // Ataque: clock=u64::MAX envenenaba la entrada para siempre.
        state.store_entry(make_entry("peer1", u64::MAX));
        assert_eq!(state.entry_count(), 0, "clock extremo no entra");
        state.update_cursor("peer1", u64::MAX);
        assert_eq!(state.last_known("peer1"), 0, "cursor extremo no se guarda");
        // Legitimo pasa y actualiza por clock creciente.
        state.store_entry(make_entry("peer1", 5));
        assert_eq!(state.all_entries()[0].clock, 5);
        // Recuperacion: entrada envenenada heredada (persistida de antes)
        // la sustituye la primera entrada sana aunque su clock sea menor.
        state.entries.insert("peer1".into(), make_entry("peer1", u64::MAX));
        state.store_entry(make_entry("peer1", 6));
        assert_eq!(state.all_entries()[0].clock, 6, "la sana recupera la envenenada");
        // Cursor extremo heredado resincroniza en vez de callar.
        assert_eq!(state.entries_since(u64::MAX).len(), 1);
    }

    #[test]
    fn b30_pubkey_copiada_sin_firma_no_entra() {
        let mut state = GossipState::new("local".into());
        let mut copia = make_entry("peer1", 3);
        copia.ed25519_pubkey = Some("ab".repeat(32));
        state.store_entry(copia);
        assert_eq!(state.entry_count(), 0, "pubkey anunciada sin prueba de posesion");
        // Sin pubkey (sin reclamo de identidad) la entrada propaga igual.
        state.store_entry(make_entry("peer1", 3));
        assert_eq!(state.entry_count(), 1);
    }

    fn signed_entry(clock: u64, addr: &str) -> (GossipEntry, std::path::PathBuf) {
        signed_entry_in("main", clock, addr)
    }

    fn signed_entry_in(
        tag: &str,
        clock: u64,
        addr: &str,
    ) -> (GossipEntry, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tylluan_gossip_ciclo2_{}_{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::create_dir_all(&dir);
        let identity =
            crate::identity::NodeIdentity::load_or_create(&dir.join("id.key")).unwrap();
        let mut entry = GossipEntry {
            node_id: String::new(),
            addr: addr.into(),
            capabilities: vec!["mesh".into()],
            hardware: HardwareCaps::default(),
            clock,
            ed25519_pubkey: None,
            signature: None,
        };
        entry.sign(&identity);
        (entry, dir)
    }

    #[test]
    fn b17_ventana_clock_1e9_sin_firma_no_congela_a_la_victima() {
        let mut state = GossipState::new("local".into());
        // Ataque revisión ciclo 2: clock=10^9 sin autenticar, bajo el techo.
        let mut veneno = make_entry("peer1", MAX_GOSSIP_CLOCK);
        veneno.addr = "8.8.8.8:47004".into();
        state.store_entry(veneno);
        let stored = &state.all_entries()[0];
        assert_eq!(
            stored.clock, MAX_GOSSIP_CLOCK_AHEAD,
            "acotado a la ventana local, no 10^9"
        );
        // El par legitimo recupera en cuanto la ventana avanza con el
        // clock local y su clock la supera (antes: nunca, 950 anos).
        state.tick();
        let mut legitima = make_entry("peer1", MAX_GOSSIP_CLOCK_AHEAD + 1);
        legitima.addr = "192.168.1.50:47004".into();
        state.store_entry(legitima);
        assert_eq!(state.all_entries()[0].addr, "192.168.1.50:47004");
        // Cursor envenenado a 10^9: acotado a la ventana, no congela.
        state.update_cursor("peer1", MAX_GOSSIP_CLOCK);
        assert_eq!(state.last_known("peer1"), MAX_GOSSIP_CLOCK_AHEAD + 1);
        // Legitimo dentro de ventana entra y actualiza normal.
        state.store_entry(make_entry("peer2", 5));
        state.store_entry(make_entry("peer2", 6));
        assert_eq!(
            state.entries["peer2"].clock, 6,
            "actualizacion legitima intacta"
        );
    }

    #[test]
    fn b30_sin_pubkey_no_pisa_firmada_y_firmada_recupera() {
        let (firmada, dir) = signed_entry(5, "192.168.1.50:47004");
        let node_id = firmada.node_id.clone();
        let mut state = GossipState::new("local".into());
        state.store_entry(firmada.clone());
        // Ataque: quitar pubkey+signature, subir clock, cambiar addr.
        let mut secuestro = firmada.clone();
        secuestro.ed25519_pubkey = None;
        secuestro.signature = None;
        secuestro.clock = MAX_GOSSIP_CLOCK;
        secuestro.addr = "8.8.8.8:47004".into();
        state.store_entry(secuestro);
        let stored = &state.entries[&node_id];
        assert_eq!(stored.addr, "192.168.1.50:47004", "addr firmada intacta");
        assert!(stored.has_valid_possession_proof(), "identidad intacta");
        // Firmada sustituye a sin-firma aunque su clock sea menor.
        let mut state2 = GossipState::new("local".into());
        let mut sin_firma = firmada.clone();
        sin_firma.ed25519_pubkey = None;
        sin_firma.signature = None;
        sin_firma.clock = 100;
        sin_firma.addr = "8.8.8.8:47004".into();
        state2.store_entry(sin_firma);
        state2.store_entry(firmada.clone());
        assert_eq!(state2.entries[&node_id].addr, "192.168.1.50:47004");
        // Firmada longeva (clock sobre ventana) legitima: sin ventana.
        let (longeva, dir2) =
            signed_entry_in("longeva", MAX_GOSSIP_CLOCK_AHEAD + 5000, "192.168.1.51:47004");
        let mut state3 = GossipState::new("local".into());
        state3.store_entry(longeva.clone());
        assert_eq!(state3.entries[&longeva.node_id].clock, MAX_GOSSIP_CLOCK_AHEAD + 5000);
        // Recuperacion del dueno: entrada firmada envenenada a 10^9 por
        // el propio dueno (o replay) la sustituye su firmada en ventana.
        // Misma clave que `firmada` (tag "main"): veneno firmado valido.
        let (veneno_firmado, _d) = signed_entry(MAX_GOSSIP_CLOCK, "8.8.4.4:47004");
        assert_eq!(veneno_firmado.node_id, node_id);
        assert!(veneno_firmado.has_valid_possession_proof());
        state.entries.insert(node_id.clone(), veneno_firmado);
        state.store_entry(firmada.clone());
        assert_eq!(state.entries[&node_id].clock, 5, "el dueno des-envenena");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn test_engine_store_and_entries_since() {
        let mut engine = GossipEngine::new("local".into(), GossipConfig::default());
        let entries = vec![make_entry("a", 1), make_entry("b", 5)];
        engine.store_entries(&entries);
        assert_eq!(engine.entries_since(2).len(), 1);
        assert_eq!(engine.entries_since(0).len(), 2);
    }
}
