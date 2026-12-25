use serde::{Deserialize, Serialize};
use chacha20poly1305::{
    aead::{Aead, KeyInit, OsRng},
    ChaCha20Poly1305, Nonce,
};
use rand::RngCore;
use rusqlite::params;
use std::sync::Arc;
use tylluan_link::identity::NodeIdentity;

pub mod nebula;
pub mod permissions;

pub use permissions::PeerPermissions;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationPeer {
    pub name: String,
    pub url: String,
    /// HTTP bearer token used to authenticate TO this peer (and FROM this peer on receive).
    #[serde(alias = "token")]
    pub auth_token: String,
    /// Material del que se deriva (HKDF, ver `derive_encryption_key`) la
    /// clave ChaCha20-Poly1305. Si está vacío se deriva del auth_token:
    /// la clave resultante ya no es el token ni permite recuperarlo, pero
    /// sigue compartiendo raíz — se recomienda fijar un secreto propio
    /// o usar Noise con pubkey (H-15).
    #[serde(default)]
    pub shared_secret: String,
    pub last_sync: Option<i64>,
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub added_at: u64,
    /// Ed25519 public key (hex) fetched from peer's /api/v1/federation/identity on approval.
    #[serde(default)]
    pub ed25519_pubkey: String,
    /// External IP:port discovered via STUN, used for hole-punching direct connections.
    /// Format: "ip:port" e.g. "203.0.113.5:3001". Empty string means unknown.
    #[serde(default)]
    pub external_address: String,
    /// ADR-019 step 2: per-peer and per-space permissions. Fail-closed:
    /// default is deny-all. Stored as JSON TEXT in `federation_peers.permissions`.
    #[serde(default)]
    pub permissions: PeerPermissions,
}

impl FederationPeer {
    /// Material de entrada para derivar la clave de cifrado (HKDF).
    /// Usa shared_secret si está fijado; si no, el auth_token como raíz
    /// (compatibilidad), nunca como clave directa.
    pub fn encryption_key(&self) -> &str {
        if self.shared_secret.is_empty() {
            &self.auth_token
        } else {
            &self.shared_secret
        }
    }
}

// --- SQL persistence layer --------------------------------------------------

pub struct PeerDb {
    conn: Arc<std::sync::Mutex<rusqlite::Connection>>,
}

/// SQLite reports an already-applied `ALTER TABLE ... ADD COLUMN` with
/// "duplicate column name". That is the ONLY expected error of the three safe
/// migrations; anything else must be warned (T-DSH-75).
fn is_duplicate_column_error(message: &str) -> bool {
    message.contains("duplicate column name")
}

/// B17/B29: pubkey canónica (recortada, minúsculas) para comparar y
/// guardar; dos grafías de la misma clave son la misma clave.
pub fn canonical_pubkey(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn duplicate_error(message: String) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(message.into())
}

impl PeerDb {
    /// B17/B29 (pentest oleada 3): una pubkey o un token de par solo
    /// pueden pertenecer a UN par. Antes la pubkey duplicada resolvía a
    /// la primera fila (revocar una dejaba viva la otra) y el token
    /// duplicado a la última. Devuelve el conflicto en llano si el
    /// token/pubkey ya son de otro par distinto de `name`.
    pub fn duplicate_conflict(
        &self,
        name: &str,
        auth_token: Option<&str>,
        ed25519_pubkey: Option<&str>,
    ) -> rusqlite::Result<Option<String>> {
        let token = auth_token.map(str::trim).filter(|t| !t.is_empty() && *t != "mdns-auto");
        let pubkey = ed25519_pubkey.map(canonical_pubkey).filter(|k| !k.is_empty());
        if token.is_none() && pubkey.is_none() {
            return Ok(None);
        }
        for peer in self.load_all()? {
            if peer.name == name {
                continue;
            }
            if let Some(token) = token
                && peer.auth_token.trim() == token
            {
                return Ok(Some(format!(
                    "token de par duplicado: ya lo usa el par '{}'; cada par necesita su propio token, genera uno nuevo para '{name}'",
                    peer.name
                )));
            }
            if let Some(pubkey) = &pubkey
                && canonical_pubkey(&peer.ed25519_pubkey) == *pubkey
            {
                return Ok(Some(format!(
                    "pubkey duplicada: ya la usa el par '{}'; una clave solo puede ser de un par, revisa cuál es el bueno y borra el otro",
                    peer.name
                )));
            }
        }
        Ok(None)
    }

    fn reject_duplicates(
        &self,
        name: &str,
        auth_token: Option<&str>,
        ed25519_pubkey: Option<&str>,
    ) -> rusqlite::Result<()> {
        match self.duplicate_conflict(name, auth_token, ed25519_pubkey)? {
            Some(conflict) => Err(duplicate_error(conflict)),
            None => Ok(()),
        }
    }

    pub fn open(db_path: &str) -> anyhow::Result<Self> {
        let conn = crate::config::open_db(std::path::Path::new(db_path))?;
         conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS federation_peers (
                 name          TEXT PRIMARY KEY,
                 url           TEXT NOT NULL,
                 auth_token    TEXT NOT NULL,
                 shared_secret TEXT NOT NULL DEFAULT '',
                 approved      INTEGER NOT NULL DEFAULT 0,
                 last_sync     INTEGER,
                 added_at      INTEGER NOT NULL,
                   ed25519_pubkey TEXT NOT NULL DEFAULT '',
                   external_address TEXT NOT NULL DEFAULT '',
                   permissions   TEXT NOT NULL DEFAULT '{}'
              );",
        )?;
        // Safe migrations: add columns if they don't exist yet (existing databases).
        // T-DSH-75: "duplicate column name" is the only EXPECTED error here; any
        // other failure (locked DB, column ceiling, corrupt schema...) is logged
        // non-fatally instead of being discarded.
        for alter_sql in [
            "ALTER TABLE federation_peers ADD COLUMN ed25519_pubkey TEXT NOT NULL DEFAULT '';",
            "ALTER TABLE federation_peers ADD COLUMN external_address TEXT NOT NULL DEFAULT '';",
            // ADR-019 step 2: existing rows default to deny-all (DEFAULT '{}').
            "ALTER TABLE federation_peers ADD COLUMN permissions TEXT NOT NULL DEFAULT '{}';",
        ] {
            if let Err(error) = conn.execute_batch(alter_sql)
                && !is_duplicate_column_error(&error.to_string())
            {
                tracing::warn!(
                    error = %error,
                    sql = alter_sql,
                    "federation: safe migration failed (non-fatal; continuing)"
                );
            }
        }
        Ok(Self { conn: Arc::new(std::sync::Mutex::new(conn)) })
    }

    pub fn insert(&self, peer: &FederationPeer) -> rusqlite::Result<()> {
        // B17/B29: ni token ni pubkey pueden ser de otro par.
        self.reject_duplicates(&peer.name, Some(&peer.auth_token), Some(&peer.ed25519_pubkey))?;
        let pubkey = canonical_pubkey(&peer.ed25519_pubkey);
        let added_at = if peer.added_at > 0 {
            peer.added_at as i64
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
        };
        // NOTE: `permissions` is intentionally NOT in the ON CONFLICT update —
        // re-adding a peer (TOML seed, mDNS) must never clobber permissions set
        // via the dedicated endpoint.
        self.conn.lock().expect("peers db mutex").execute(
             "INSERT INTO federation_peers(name,url,auth_token,shared_secret,approved,last_sync,added_at,ed25519_pubkey,external_address,permissions)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
              ON CONFLICT(name) DO UPDATE SET
                  url=excluded.url,
                  auth_token=excluded.auth_token,
                  shared_secret=excluded.shared_secret,
                  approved=excluded.approved,
                  ed25519_pubkey=excluded.ed25519_pubkey,
                  external_address=excluded.external_address",
            params![
                peer.name, peer.url, peer.auth_token, peer.shared_secret,
                peer.approved as i64, peer.last_sync, added_at, pubkey,
                peer.external_address, permissions::permissions_to_json(&peer.permissions)
            ],
        )?;
        Ok(())
    }

    /// ADR-019 step 2: persist the permissions JSON for a peer. Returns false
    /// when the peer does not exist.
    pub fn update_permissions(&self, name: &str, permissions_json: &str) -> rusqlite::Result<bool> {
        // B16: a DB solo llega la forma canónica de los permisos.
        let canonical =
            permissions::permissions_to_json(&permissions::parse_permissions(permissions_json));
        let n = self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET permissions=?2 WHERE name=?1",
            params![name, canonical],
        )?;
        Ok(n > 0)
    }

    pub fn remove(&self, name: &str) -> rusqlite::Result<bool> {
        let n = self.conn.lock().expect("peers db mutex").execute(
            "DELETE FROM federation_peers WHERE name=?1",
            params![name],
        )?;
        Ok(n > 0)
    }

    pub fn update_approved(
        &self,
        name: &str,
        auth_token: &str,
        shared_secret: Option<&str>,
        approved: bool,
    ) -> rusqlite::Result<bool> {
        // B29: aprobar con el token de otro par se rechaza.
        self.reject_duplicates(name, Some(auth_token), None)?;
        let secret = shared_secret.unwrap_or("");
        let n = self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET auth_token=?2, shared_secret=?3, approved=?4 WHERE name=?1",
            params![name, auth_token, secret, approved as i64],
        )?;
        Ok(n > 0)
    }

    /// D-56: cambia solo `approved`, conservando token/secreto/pubkey. Se usa
    /// para revertir una aprobación si falla una escritura posterior.
    pub fn set_approved(&self, name: &str, approved: bool) -> rusqlite::Result<bool> {
        let n = self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET approved=?2 WHERE name=?1",
            params![name, approved as i64],
        )?;
        Ok(n > 0)
    }

    pub fn update_external_address(&self, name: &str, addr: &str) -> rusqlite::Result<bool> {
        let n = self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET external_address=?2 WHERE name=?1",
            params![name, addr],
        )?;
        Ok(n > 0)
    }

    pub fn update_ed25519_pubkey(&self, name: &str, pubkey: &str) -> rusqlite::Result<bool> {
        // B17: pubkey con formato válido, canónica y de un solo par. Una
        // pubkey ilegible guardada dejaría al par sin verificación útil.
        let pubkey = canonical_pubkey(pubkey);
        if !pubkey.is_empty()
            && (pubkey.len() != 64 || !pubkey.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(duplicate_error(format!(
                "pubkey no válida para '{name}': se esperaban 64 caracteres hexadecimales"
            )));
        }
        self.reject_duplicates(name, None, Some(&pubkey))?;
        let n = self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET ed25519_pubkey=?2 WHERE name=?1",
            params![name, pubkey],
        )?;
        Ok(n > 0)
    }

    pub fn update_last_sync(&self, name: &str, ts: i64) -> rusqlite::Result<()> {
        self.conn.lock().expect("peers db mutex").execute(
            "UPDATE federation_peers SET last_sync=?2 WHERE name=?1",
            params![name, ts],
        )?;
        Ok(())
    }

    pub fn load_all(&self) -> rusqlite::Result<Vec<FederationPeer>> {
        let conn = self.conn.lock().expect("peers db mutex");
        let mut stmt = conn.prepare(
            "SELECT name,url,auth_token,shared_secret,approved,last_sync,added_at,ed25519_pubkey,external_address,permissions
             FROM federation_peers",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(FederationPeer {
                name: row.get(0)?,
                url: row.get(1)?,
                auth_token: row.get(2)?,
                shared_secret: row.get(3)?,
                approved: row.get::<_, i64>(4)? != 0,
                last_sync: row.get(5)?,
                added_at: row.get::<_, i64>(6)? as u64,
                ed25519_pubkey: row.get::<_, String>(7).unwrap_or_default(),
                external_address: row.get::<_, String>(8).unwrap_or_default(),
                // Fail-closed: invalid stored JSON degrades to deny-all with a warn.
                permissions: permissions::parse_permissions(
                    &row.get::<_, String>(9).unwrap_or_default(),
                ),
            })
        })?;
        rows.collect()
    }
}

// --- Crypto -----------------------------------------------------------------

/// Contexto HKDF de la clave de cifrado de federación (H-15). Separa la
/// clave ChaCha20 del material de entrada: aunque un par legacy no tenga
/// `shared_secret` y se derive del `auth_token`, la clave de cifrado no
/// es el token, no sirve como credencial HTTP y no permite recuperarlo.
const FEDERATION_KDF_INFO: &[u8] = b"tylluan-federation-encryption-v1";
const FEDERATION_KDF_SALT: &[u8] = b"tylluan-federation-v1";

/// HKDF-SHA256 (RFC 5869) de 32 bytes con contexto fijo. Sin dependencia
/// nueva: `hmac`+`sha2` ya están en el árbol.
pub fn derive_encryption_key(material: &str) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    // Extract: PRK = HMAC(salt, IKM)
    let mut extract =
        <HmacSha256 as Mac>::new_from_slice(FEDERATION_KDF_SALT).expect("HMAC acepta cualquier clave");
    extract.update(material.as_bytes());
    let prk = extract.finalize().into_bytes();
    // Expand: T(1) = HMAC(PRK, info || 0x01); 32 bytes = un bloque.
    let mut expand = <HmacSha256 as Mac>::new_from_slice(&prk).expect("HMAC acepta cualquier clave");
    expand.update(FEDERATION_KDF_INFO);
    expand.update(&[1u8]);
    expand.finalize().into_bytes().into()
}

/// Clave legacy pre-H-15: SHA-256 directo del material. Solo para LEER
/// payloads cifrados por versiones anteriores; nunca para cifrar.
fn legacy_key(material: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(material.as_bytes()).into()
}

fn encrypt_with_key(data: &[u8], key_bytes: &[u8; 32]) -> anyhow::Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new_from_slice(key_bytes)?;
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, data)
        .map_err(|e| anyhow::anyhow!("encrypt failed: {e}"))?;
    let mut result = nonce_bytes.to_vec();
    result.extend_from_slice(&ciphertext);
    Ok(result)
}

fn decrypt_with_key(data: &[u8], key_bytes: &[u8; 32]) -> anyhow::Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new_from_slice(key_bytes)?;
    let nonce = Nonce::from_slice(&data[..12]);
    cipher
        .decrypt(nonce, &data[12..])
        .map_err(|e| anyhow::anyhow!("decrypt failed: {e}"))
}

/// Cifra con ChaCha20-Poly1305 y clave derivada por HKDF (H-15).
/// Migración: un par con versión anterior no podrá descifrar payloads
/// nuevos por la vía ChaCha (la vía Noise con pubkey no cambia); un par
/// nuevo sí descifra los antiguos (lectura legacy en `decrypt_payload`).
/// Actualizar ambos extremos, o fijar pubkey/Noise, antes de depender
/// de la vía ChaCha entre versiones mezcladas.
pub fn encrypt_payload(data: &[u8], shared_secret: &str) -> anyhow::Result<Vec<u8>> {
    encrypt_with_key(data, &derive_encryption_key(shared_secret))
}

/// Descifra probando primero la clave HKDF y, si falla, la legacy
/// SHA-256 directo (payloads de versiones anteriores a H-15).
pub fn decrypt_payload(data: &[u8], shared_secret: &str) -> anyhow::Result<Vec<u8>> {
    if data.len() < 12 {
        anyhow::bail!("payload too short");
    }
    decrypt_with_key(data, &derive_encryption_key(shared_secret))
        .or_else(|_| decrypt_with_key(data, &legacy_key(shared_secret)))
}

// --- Crypto dispatch: Noise NK when pubkey available, ChaCha20 fallback ----------

/// Encrypt payload using best available crypto.
/// Uses Noise NK when this peer knows the target's Ed25519 pubkey (forward secrecy),
/// falls back to ChaCha20-Poly1305 with shared_secret for legacy peers.
pub fn encrypt_for_peer(
    data: &[u8],
    identity: &NodeIdentity,
    peer: &FederationPeer,
) -> anyhow::Result<Vec<u8>> {
    if !peer.ed25519_pubkey.is_empty() {
        tylluan_link::noise::noise_encrypt_payload(data, identity, &peer.ed25519_pubkey)
    } else {
        encrypt_payload(data, peer.encryption_key())
    }
}

/// Decrypt payload using best available crypto.
/// Matches the encryption method used by the sender.
pub fn decrypt_from_peer(
    data: &[u8],
    identity: &NodeIdentity,
    peer: &FederationPeer,
) -> anyhow::Result<Vec<u8>> {
    if !peer.ed25519_pubkey.is_empty() {
        tylluan_link::noise::noise_decrypt_payload(data, identity, &peer.ed25519_pubkey)
    } else {
        decrypt_payload(data, peer.encryption_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt_roundtrip() {
        let data = b"hello federation";
        let secret = "test-secret-42";
        let enc = encrypt_payload(data, secret).expect("encrypt failed");
        let dec = decrypt_payload(&enc, secret).expect("decrypt failed");
        assert_eq!(dec, data);
    }

    #[test]
    fn test_decrypt_wrong_key_fails() {
        let data = b"sensitive data";
        let enc = encrypt_payload(data, "correct-key").unwrap();
        assert!(decrypt_payload(&enc, "wrong-key").is_err());
    }

    #[test]
    fn test_encrypt_produces_different_ciphertext() {
        let data = b"same input";
        let e1 = encrypt_payload(data, "key").unwrap();
        let e2 = encrypt_payload(data, "key").unwrap();
        assert_ne!(e1, e2);
    }

    #[test]
    fn test_hkdf_key_is_not_token_nor_legacy_hash() {
        // H-15: la clave derivada no es el material ni su SHA-256 directo,
        // y es determinista (ambos extremos derivan la misma).
        let k1 = derive_encryption_key("auth-tok");
        let k2 = derive_encryption_key("auth-tok");
        assert_eq!(k1, k2);
        assert_ne!(k1, legacy_key("auth-tok"));
        assert_ne!(&k1[..8], b"auth-tok");
        assert_ne!(derive_encryption_key("auth-tok"), derive_encryption_key("otro"));
    }

    #[test]
    fn test_decrypt_legacy_payload_still_works() {
        // H-15 migración: un payload cifrado por la versión anterior
        // (clave = SHA-256 directo) se sigue leyendo.
        let data = b"payload antiguo";
        let legacy = encrypt_with_key(data, &legacy_key("secreto")).unwrap();
        assert_eq!(decrypt_payload(&legacy, "secreto").unwrap(), data);
        // Y el cifrado nuevo ya no usa la clave legacy: descifrarlo con
        // ella a pelo falla.
        let nuevo = encrypt_payload(data, "secreto").unwrap();
        assert!(decrypt_with_key(&nuevo, &legacy_key("secreto")).is_err());
        assert_eq!(decrypt_payload(&nuevo, "secreto").unwrap(), data);
    }

    #[test]
    fn test_encryption_key_fallback() {
        let peer = FederationPeer {
            name: "test".into(),
            url: "http://x".into(),
            auth_token: "auth-tok".into(),
            shared_secret: "".into(),
            last_sync: None,
            approved: true,
            added_at: 0,
            ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        assert_eq!(peer.encryption_key(), "auth-tok", "empty shared_secret falls back to auth_token");
    }

    #[test]
    fn test_encryption_key_uses_shared_secret() {
        let peer = FederationPeer {
            name: "test".into(),
            url: "http://x".into(),
            auth_token: "auth-tok".into(),
            shared_secret: "my-secret".into(),
            last_sync: None,
            approved: true,
            added_at: 0,
            ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        assert_eq!(peer.encryption_key(), "my-secret");
    }

    #[test]
    fn test_peer_db_roundtrip() {
        let db = PeerDb::open(":memory:").expect("in-memory db");
        let peer = FederationPeer {
            name: "alice".into(),
            url: "http://alice:3000".into(),
            auth_token: "tok-alice".into(),
            shared_secret: "secret-alice".into(),
            last_sync: None,
            approved: true,
            added_at: 1000,
            ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        db.insert(&peer).expect("insert");
        let loaded = db.load_all().expect("load_all");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "alice");
        assert_eq!(loaded[0].auth_token, "tok-alice");
        assert_eq!(loaded[0].shared_secret, "secret-alice");
        assert!(loaded[0].approved);
    }

    #[test]
    fn test_peer_db_remove() {
        let db = PeerDb::open(":memory:").expect("in-memory db");
        let peer = FederationPeer {
            name: "bob".into(), url: "http://bob:3000".into(),
            auth_token: "tok-bob".into(), shared_secret: "".into(),
            last_sync: None, approved: false, added_at: 0, ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        db.insert(&peer).expect("insert");
        assert!(db.remove("bob").expect("remove"));
        assert!(!db.remove("bob").expect("remove again"));
        assert_eq!(db.load_all().expect("load").len(), 0);
    }

    #[test]
    fn test_peer_db_update_approved() {
        let db = PeerDb::open(":memory:").expect("in-memory db");
        let peer = FederationPeer {
            name: "carol".into(), url: "http://carol:3000".into(),
            auth_token: "old-tok".into(), shared_secret: "".into(),
            last_sync: None, approved: false, added_at: 0, ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        db.insert(&peer).expect("insert");
        let found = db.update_approved("carol", "new-tok", Some("new-secret"), true)
            .expect("update");
        assert!(found);
        let loaded = db.load_all().expect("load");
        assert_eq!(loaded[0].auth_token, "new-tok");
        assert_eq!(loaded[0].shared_secret, "new-secret");
        assert!(loaded[0].approved);
    }

    #[test]
    fn test_peer_db_last_sync() {
        let db = PeerDb::open(":memory:").expect("in-memory db");
        let peer = FederationPeer {
            name: "dave".into(), url: "http://dave:3000".into(),
            auth_token: "tok-dave".into(), shared_secret: "".into(),
            last_sync: None, approved: true, added_at: 0, ed25519_pubkey: "".into(),
            external_address: "".into(), permissions: PeerPermissions::default(),
        };
        db.insert(&peer).expect("insert");
        db.update_last_sync("dave", 9999).expect("update_last_sync");
        let loaded = db.load_all().expect("load");
        assert_eq!(loaded[0].last_sync, Some(9999));
    }

    fn peer_fixture(name: &str, token: &str, pubkey: &str) -> FederationPeer {
        FederationPeer {
            name: name.into(),
            url: format!("http://{name}:3000"),
            auth_token: token.into(),
            shared_secret: String::new(),
            last_sync: None,
            approved: true,
            added_at: 0,
            ed25519_pubkey: pubkey.into(),
            external_address: String::new(),
            permissions: PeerPermissions::default(),
        }
    }

    #[test]
    fn b17_b29_duplicados_pubkey_y_token_rechazados() {
        let db = PeerDb::open(":memory:").expect("in-memory db");
        let pubkey = "ab".repeat(32);
        db.insert(&peer_fixture("casa-a", "token-a-0123456789abcdef01234567", &pubkey))
            .expect("par legitimo");
        // Mismo token, otro nombre: rechazado (antes ganaba el ultimo).
        let err = db
            .insert(&peer_fixture("impostor", "token-a-0123456789abcdef01234567", ""))
            .unwrap_err();
        assert!(err.to_string().contains("duplicado"), "{err}");
        // Misma pubkey con otra grafia: rechazada (antes ganaba el primero).
        let err = db
            .insert(&peer_fixture("clon", "token-b-0123456789abcdef01234567", &pubkey.to_uppercase()))
            .unwrap_err();
        assert!(err.to_string().contains("duplicada"), "{err}");
        // Aprobar otro par con el token ajeno: rechazado.
        db.insert(&peer_fixture("casa-b", "token-b-0123456789abcdef01234567", ""))
            .expect("segundo par legitimo con su token");
        assert!(db
            .update_approved("casa-b", "token-a-0123456789abcdef01234567", None, true)
            .is_err());
        // Fijar la pubkey ajena o una ilegible: rechazado.
        assert!(db.update_ed25519_pubkey("casa-b", &pubkey).is_err());
        assert!(db.update_ed25519_pubkey("casa-b", "no-es-hex").is_err());
        // Legitimo: reinsertar el mismo par y darle su propia pubkey pasa.
        db.insert(&peer_fixture("casa-a", "token-a-0123456789abcdef01234567", &pubkey))
            .expect("mismo par, sin conflicto consigo mismo");
        assert!(db.update_ed25519_pubkey("casa-b", &"cd".repeat(32)).unwrap());
        assert_eq!(db.load_all().unwrap().len(), 2);
    }

    #[test]
    fn migration_error_classification() {
        assert!(is_duplicate_column_error("duplicate column name: ed25519_pubkey"));
        assert!(!is_duplicate_column_error("too many columns on federation_peers"));
        assert!(!is_duplicate_column_error("database is locked"));
        assert!(!is_duplicate_column_error("no such table: federation_peers"));
    }

    /// T-DSH-75: re-running the safe migrations on an already-migrated DB is
    /// the normal path (all three ALTERs are "duplicate column") and must NOT
    /// emit a warning.
    #[test]
    fn migration_duplicate_column_is_ignored_without_warn() {
        let path = std::env::temp_dir().join(format!("federation_mig_dup_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let path_str = path.to_str().expect("utf8 temp path");

        let captured = crate::test_support::capture_warns(|| {
            let first = PeerDb::open(path_str).expect("first open creates the DB");
            drop(first);
            // Second open re-runs the three safe migrations: all duplicates.
            let second = PeerDb::open(path_str).expect("second open re-runs migrations");
            drop(second);
        });

        let _ = std::fs::remove_file(&path);
        assert!(
            !captured.contains("safe migration failed"),
            "duplicate-column migrations must not warn, got: {captured}"
        );
    }

    /// T-DSH-75: a non-duplicate migration failure (here: SQLite's column
    /// ceiling) is logged non-fatally instead of discarded; `open` still works.
    #[test]
    fn migration_non_duplicate_error_warns() {
        let path = std::env::temp_dir().join(format!("federation_mig_err_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            // Pre-create `federation_peers` at SQLite's default column ceiling
            // (2000) so ALTER ADD COLUMN fails with "too many columns".
            let raw = rusqlite::Connection::open(&path).expect("raw sqlite open");
            let columns: Vec<String> = (0..2000).map(|i| format!("c{i} INTEGER")).collect();
            raw.execute_batch(&format!("CREATE TABLE federation_peers ({});", columns.join(", ")))
                .expect("pre-create table at column ceiling");
        }
        let path_str = path.to_str().expect("utf8 temp path");

        let captured = crate::test_support::capture_warns(|| {
            let db = PeerDb::open(path_str).expect("migration errors are non-fatal");
            drop(db);
        });

        let _ = std::fs::remove_file(&path);
        assert!(
            captured.contains("safe migration failed"),
            "a non-duplicate ALTER failure must warn, got: {captured}"
        );
    }
}
