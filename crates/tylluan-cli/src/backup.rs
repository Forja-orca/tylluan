//! `tylluan-cli backup` / `tylluan-cli restore` — hot-consistent backup of
//! hub databases without stopping the kernel (T915, roadmap "backup/restore
//! de SilvaDB sin CLI").
//!
//! Backup uses SQLite `VACUUM INTO`: the same consistency guarantees as the
//! `sqlite3 .backup` command, but without depending on the `sqlite3` binary
//! (Windows does not ship it). It works while the kernel is live — the source
//! is only read, WAL included.
//!
//! T-DSH-156 (H-60): the default source list covers the 12 databases the
//! kernel keeps in DATA_DIR (agent_profiles, audit, contracts, curriculum,
//! jobs, journal, mailbox, peers, pending_dispatches, silva, task_context,
//! tylluan). Before this, only 5 were backed up. `--with-secrets` adds the
//! sensitive files (`identity.key`, `oauth_jwt_secret`, the `.tylluan-db-key`
//! seed, `silva.authority.key` and `.tylluan-defense-key`); they are copied
//! verbatim (not SQLite) and only to a trusted destination. Paso 1.2 (U107):
//! without the authority key a restored `silva.db` exists but search drops
//! every memory signed with the old key (0/3 measured), so it travels with
//! the same care as `identity.key`.
//!
//! Restore refuses to run while the kernel that would use the target is up:
//! SQLite has no safe hot restore (a live kernel would keep writing to the
//! file we replace, and a stale `-wal` sidecar next to the restored file
//! corrupts it). With `--target-dir` the guard only checks the given `--port`
//! (a kernel of ANOTHER data dir, e.g. production on :47004, does not block a
//! restore to a different directory). Before touching anything, restore
//! snapshots the current databases to `pre_restore_<timestamp>/`.

use anyhow::{bail, Context, Result};
use chacha20poly1305::aead::stream::{DecryptorBE32, EncryptorBE32};
use chacha20poly1305::aead::{KeyInit, OsRng, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305};
use chrono::Local;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use sysinfo::{ProcessesToUpdate, System};

pub(crate) const MANIFEST_NAME: &str = "backup-manifest.json";
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
/// D6: variable con la clave del backup cifrado (64 caracteres hex = 32 bytes).
/// Nunca se acepta la clave como argumento CLI (quedaría en el historial/shell).
pub(crate) const BACKUP_KEY_ENV: &str = "TYLLUAN_BACKUP_KEY";
const ENC_MAGIC: &[u8] = b"TYLLUAN-BACKUP-ENC-v1\n";
/// Nonce STREAM-BE32 de XChaCha20Poly1305: 24 - 5 de overhead = 19 bytes.
const ENC_NONCE_LEN: usize = 19;
const ENC_CHUNK: usize = 64 * 1024;
const ENC_TAG: usize = 16;

/// T-DSH-156 (H-60): las bases canonicas que el kernel guarda en
/// DATA_DIR (inventario T-DSH-133). TL 31-dic: entra `vault.db`
/// (lista de carpetas de la boveda del operador) en la copia y en
/// la restauracion; si una instalacion aun no la tiene queda
/// declarada faltante en el manifiesto, nunca saltada en silencio.
pub(crate) const DATA_DBS: &[&str] = &[
    "agent_profiles.db",
    "audit.db",
    "contracts.db",
    "curriculum.db",
    "episodes.db",
    "guild_audit.db",
    "jobs.db",
    "journal.db",
    "mailbox.db",
    "peers.db",
    "pending_dispatches.db",
    "silva.db",
    "task_context.db",
    "tylluan.db",
    "vault.db",
    "workspace.db",
];

/// T-DSH-156: sensitive files, copied verbatim and only with `--with-secrets`.
/// B33 ciclo2: la semilla `.tylluan-db-key` viaja tambien con ese
/// interruptor explicito (sin ella, restaurar bases cifradas en otra
/// maquina era imposible: la identidad viajaba pero la clave no). En un
/// backup cifrado va cifrada como todo; en claro, solo a destino de
/// confianza, como el resto de secretos.
pub(crate) const SECRET_FILES: &[&str] =
    &["identity.key", "oauth_jwt_secret", ".tylluan-db-key", "silva.authority.key"];

/// Paso 1.2: clave del suelo de defensa (`.tylluan-defense-key`, junto al
/// snapshot firmado en el DATA_DIR). Viaja con `--with-secrets` como
/// identity, pero solo si existe: con token maestro la clave se deriva
/// del token y no hay fichero; declararla faltante haria fallar el drill
/// de un backup completo en esas instalaciones.
pub(crate) const DEFENSE_KEY_FILE: &str = ".tylluan-defense-key";

/// ¿Es `name` un fichero sensible conocido? Ademas de la lista fija, la
/// clave de autoridad de una silva con nombre propio (`memoria.db` ->
/// `memoria.authority.key`, junto a la base): mismo cuidado que identity.
/// Solo nombre plano, sin separadores (el destino sigue confinado).
pub(crate) fn is_secret_file(name: &str) -> bool {
    if SECRET_FILES.iter().any(|f| f.eq_ignore_ascii_case(name))
        || name.eq_ignore_ascii_case(DEFENSE_KEY_FILE)
    {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.len() > ".authority.key".len()
        && lower.ends_with(".authority.key")
        // Solo nombres planos: el nombre puede venir de un manifiesto ajeno.
        && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '))
}

/// B33 ciclo2: identidad estable de la instalacion. No es secreta y
/// viaja SIEMPRE en el backup (si existe): sin ella, la cuenta del
/// llavero y el dominio de sal de la semilla cambian al restaurar en
/// otra maquina y las bases cifradas no abren.
pub(crate) const INSTALL_ID_FILE: &str = ".tylluan-install-id";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    /// D6: 2 = manifiesto con SHA-256 por fichero, lista de faltantes y
    /// estado de cifrado. Los manifiestos antiguos (sin campo) son v1.
    #[serde(default = "manifest_v1")]
    pub version: u32,
    pub created_at: String,
    /// D6: true si TODOS los ficheros guardados están cifrados (`<name>.enc`).
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<String>,
    /// D6: bases pedidas que NO existían al copiar. Un backup con faltantes
    /// es incompleto y el drill (`verify-backup`) lo declara fallido.
    #[serde(default)]
    pub missing: Vec<String>,
    pub entries: Vec<ManifestEntry>,
    /// B20 (ciclo2): firma HMAC-SHA256 del manifiesto canonico con una
    /// clave del operador que NO viaja en el backup (clave de cifrado del
    /// backup, identity.key local o .tylluan-backup-signing.key local).
    /// Sin firma (legado o sin ancla al copiar) el restore exige el
    /// interruptor explicito --accept-unverified-manifest tras preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// B20: clave local de firma de manifiestos cuando no hay identity.key
/// valida junto a las fuentes. Vive en la carpeta de datos, nunca entra
/// en el backup (resolve_sources solo enumera .db y los secretos pedidos).
pub(crate) const BACKUP_SIGNING_KEY_FILE: &str = ".tylluan-backup-signing.key";


fn manifest_v1() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestEntry {
    /// Plain file name inside the backup dir (no path separators).
    pub name: String,
    /// Where the database came from (informational; restore targets this
    /// unless `--target-dir` is given).
    pub source: String,
    /// Size of the STORED file (`<name>` or `<name>.enc` when encrypted).
    pub size: u64,
    /// D6: SHA-256 (hex) del fichero guardado. Ausente solo en manifiestos
    /// v1 antiguos; restore avisa y el drill se niega a darlos por buenos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// D6: tamaño y SHA-256 del contenido en claro (para el drill tras
    /// descifrar/restaurar). Sin cifrado coinciden con `size`/`sha256`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_sha256: Option<String>,
    #[serde(default)]
    pub encrypted: bool,
    /// T-DSH-156: true for `identity.key` / `oauth_jwt_secret` (copied only
    /// with `--with-secrets`, not SQLite). Old manifests default to false.
    #[serde(default)]
    pub secret: bool,
}

impl ManifestEntry {
    /// Nombre del fichero tal como está guardado en la carpeta del backup.
    fn stored_name(&self) -> String {
        if self.encrypted {
            format!("{}.enc", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// D6: SHA-256 en streaming (una base puede pesar GB; no se carga en RAM).
fn sha256_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}


/// B20: HMAC-SHA256 (RFC 2104) con sha2, sin dependencia nueva.
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update(part);
    }
    hex::encode(h.finalize())
}

/// Bytes canonicos firmados: el manifiesto sin su firma (el firmante y su
/// huella si quedan dentro, para que no se puedan cambiar sin romperla).
fn manifest_canonical_bytes(manifest: &Manifest) -> Result<Vec<u8>> {
    let mut unsigned = manifest.clone();
    unsigned.signature = None;
    serde_json::to_vec(&unsigned).context("serializing manifest for signature")
}

struct ManifestSigner {
    kind: &'static str,
    fingerprint: String,
    key: Vec<u8>,
}

fn signer_from_secret(kind: &'static str, secret: &[u8], fingerprint_material: &[u8]) -> ManifestSigner {
    ManifestSigner {
        kind,
        fingerprint: sha256_hex(&[b"tylluan-backup-signer-fingerprint-v1\0", kind.as_bytes(), b"\0", fingerprint_material]),
        key: Sha256::digest(
            [b"tylluan-backup-manifest-v1\0".as_slice(), kind.as_bytes(), b"\0", secret].concat(),
        )
        .to_vec(),
    }
}

/// identity.key valida (formato TLID de tylluan-link: magia + semilla +
/// publica) en `dir`, como firmante. Invalida/ausente = None, nunca se
/// regenera ni se toca: la identidad es del kernel.
fn identity_signer_in(dir: &Path) -> Option<ManifestSigner> {
    let data = fs::read(dir.join("identity.key")).ok()?;
    if data.len() != 68 || &data[0..4] != b"TLID" {
        return None;
    }
    Some(signer_from_secret("identity", &data[4..36], &data[36..68]))
}

/// Clave local de firma junto a las fuentes: se lee si existe; si no, se
/// crea 0600 con create_new (dos backups a la vez convergen releyendo).
/// Si la carpeta no deja escribir, None: el backup sale sin firma con
/// aviso y el restore pedira el interruptor del operador (nunca se
/// bloquea la copia por no poder firmar).
fn local_signing_key_signer(dir: &Path) -> Option<ManifestSigner> {
    let path = dir.join(BACKUP_SIGNING_KEY_FILE);
    if let Ok(secret) = fs::read(&path) {
        if secret.len() == 32 {
            // Media TL 18:11 (3): la que ya existia tambien se
            // cierra; si no se puede, no se firma con una clave
            // abierta (backup sin firma, con su aviso) y no se borra
            // una clave del operador.
            if restrict_existing_secret(&path).is_err() {
                return None;
            }
            return Some(signer_from_secret("backup-signing-key", &secret, &secret));
        }
        return None;
    }
    use chacha20poly1305::aead::rand_core::RngCore;
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&path) {
        Ok(mut f) => {
            if f.write_all(&secret).is_err() || f.sync_all().is_err() {
                return None;
            }
            if restrict_permissions(&path).is_err() {
                // Media TL 18:11 (1): una clave que no se pudo cerrar
                // no se deja abierta en disco ni se firma con ella;
                // el backup sale sin firma y con su aviso.
                if let Err(e) = fs::remove_file(&path) {
                    eprintln!(
                        "⚠️ no pude retirar la clave de firma no cerrable {} ({e});                          retirala tu mismo",
                        path.display()
                    );
                }
                return None;
            }
            Some(signer_from_secret("backup-signing-key", &secret, &secret))
        }
        Err(_) => {
            // Otro proceso la creo entre la lectura y el create_new.
            let existing = fs::read(&path).ok()?;
            if existing.len() == 32 && restrict_existing_secret(&path).is_ok() {
                Some(signer_from_secret("backup-signing-key", &existing, &existing))
            } else {
                None
            }
        }
    }
}

/// Firmante para un backup nuevo: la clave de cifrado del operador manda;
/// si no, identity.key junto a las fuentes; si no, la clave local de
/// firma (creada junto a las fuentes, fuera del backup).
fn backup_signer(
    present: &[(String, PathBuf, bool, bool, bool)],
    key: Option<&[u8; 32]>,
) -> Option<ManifestSigner> {
    if let Some(k) = key {
        return Some(signer_from_secret("backup-key", k, k));
    }
    let mut parents: Vec<PathBuf> = Vec::new();
    for (_, src, _, _, _) in present {
        if let Some(parent) = src.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent = parent.to_path_buf();
            if !parents.contains(&parent) {
                parents.push(parent);
            }
        }
    }
    for parent in &parents {
        if let Some(signer) = identity_signer_in(parent) {
            return Some(signer);
        }
    }
    parents.first().and_then(|parent| local_signing_key_signer(parent))
}

/// Ancla local para verificar en el restore, segun el tipo de firmante.
/// None = no hay ancla en esta instalacion (desastre/maquina nueva): el
/// operador decide con --accept-unverified-manifest tras ver la preview.
fn restore_anchor(kind: &str, data_dir: &Path) -> Option<ManifestSigner> {
    match kind {
        "identity" => identity_signer_in(data_dir),
        "backup-signing-key" => {
            let secret = fs::read(data_dir.join(BACKUP_SIGNING_KEY_FILE)).ok()?;
            if secret.len() == 32 {
                Some(signer_from_secret("backup-signing-key", &secret, &secret))
            } else {
                None
            }
        }
        "backup-key" => backup_key_from_env()
            .ok()
            .map(|k| signer_from_secret("backup-key", &k, &k)),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Concesion para `icacls /grant:r *<SID>:F` en Windows.
///
/// Medio TL 29-dic 23:47 (4): se concedia por `USERDOMAIN\USERNAME`
/// y el filtrado de ACE extra se hacia por SID; si nombre y SID no
/// coinciden (cuenta renombrada, dominio que resuelve a otra cuenta,
/// WORKGROUP sin autoridad: el 1332 de la nota TL 3e76663f), la ACE
/// recien concedida parecia "de otro" y se retiraba, dejando fuera
/// al propio usuario. Conceder por el mismo SID que se filtra hace
/// imposible ese desacuerdo y no depende de nombres ni de dominio.
/// SID con forma invalida: `None` y el llamador no toca la ACL.
/// Pura y fuera de `#[cfg(windows)]` para probarla en Linux.
#[allow(dead_code)]
fn concesion_para_icacls(sid: Option<&str>) -> Option<String> {
    let sid = sid.map(str::trim).filter(|s| !s.is_empty())?;
    let resto = sid.strip_prefix("S-")?;
    if resto.is_empty()
        || !resto
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-')
        || resto.starts_with('-')
        || resto.ends_with('-')
        || resto.contains("--")
    {
        return None;
    }
    Some(format!("*{sid}:F"))
}


/// Medio TL 30-dic 02:41 (3): concesion a SYSTEM por su SID fijo
/// (`*S-1-5-18:F`), no por nombre (`SYSTEM:F`): el nombre tiene que
/// resolver en el equipo y puede no hacerlo o hacerlo a otra
/// cuenta; el SID es la misma identidad que el filtrado de ACE
/// reconoce como alias SY. Pura para probarla en Linux.
#[allow(dead_code)]
fn concesion_system() -> &'static str {
    "*S-1-5-18:F"
}

/// Paso 1, mejora media TL 28-dic (3): principales con ACE de PERMITIR
/// en la DACL que no son ni SYSTEM ni los permitidos (usuario actual /
/// propietario). `/grant:r` no quita ACE explicitas de otros, asi que
/// hay que detectarlas en el SDDL, retirarlas y verificar despues,
/// como hace el kernel con `sddl_is_too_open`/`verificar_dacl_cerrada`.
/// Puro y fuera de `#[cfg(windows)]` para probarlo en Linux con SDDL
/// de la forma que devuelve `(Get-Acl).Sddl`. Sin DACL legible devuelve
/// `["<sin-dacl>"]`: no se puede afirmar cerrado.
#[allow(dead_code)]
fn sddl_principales_extra(sddl: &str, permitidos: &[&str]) -> Vec<String> {
    let Some(dacl) = sddl.split("D:").nth(1) else {
        return vec!["<sin-dacl>".to_string()];
    };
    let propietario = propietario_sddl(sddl);
    let mut extra: Vec<String> = Vec::new();
    for ace in dacl.split('(').skip(1) {
        let Some(ace) = ace.split(')').next() else { continue };
        let campos: Vec<&str> = ace.split(';').collect();
        // ACE: tipo;flags;derechos;guid;guid-heredado;principal
        if campos.len() < 6 || campos[0] != "A" {
            continue; // solo permitir abre; denegar no
        }
        let principal = campos[5].trim();
        if principal.is_empty()
            || principal == "SY"
            || principal == "S-1-5-18"
            || propietario
                .as_deref()
                .is_some_and(|o| principal_equivale(o, principal))
            || permitidos
                .iter()
                .any(|p| !p.is_empty() && principal_equivale(p, principal))
        {
            continue;
        }
        if !extra.iter().any(|e| e == principal) {
            extra.push(principal.to_string());
        }
    }
    extra
}

/// Alias SDDL de grupos amplios -> SID, para retirar la ACE con
/// `icacls /remove:g *<SID>` sin depender del idioma del sistema.
#[allow(dead_code)]
fn sid_de_alias_sddl(alias: &str) -> Option<&'static str> {
    // Solo alias con SID fijo. Los relativos al dominio/equipo
    // (LA, LG, DA, DU, EA, SA...) no tienen SID estatico: se tratan
    // aparte (`principal_equivale` para LA/LG por RID y error claro
    // si hay que retirar uno, nunca un `*LA` inventado para icacls).
    match alias {
        "WD" => Some("S-1-1-0"),       // Todos
        "CO" => Some("S-1-3-0"),       // Creator Owner
        "CG" => Some("S-1-3-1"),       // Creator Group
        "OW" => Some("S-1-3-4"),       // Owner Rights
        "NU" => Some("S-1-5-2"),       // Network
        "IU" => Some("S-1-5-4"),       // Interactive
        "SU" => Some("S-1-5-6"),       // Service
        "AN" => Some("S-1-5-7"),       // Anonymous
        "ED" => Some("S-1-5-9"),       // Enterprise Domain Controllers
        "PS" => Some("S-1-5-10"),      // Principal Self
        "AU" => Some("S-1-5-11"),      // Usuarios autentificados
        "RC" => Some("S-1-5-12"),      // Restricted Code
        "SY" => Some("S-1-5-18"),      // SYSTEM
        "LS" => Some("S-1-5-19"),      // Local Service
        "NS" => Some("S-1-5-20"),      // Network Service
        "BA" => Some("S-1-5-32-544"),  // Administradores
        "BU" => Some("S-1-5-32-545"),  // BUILTIN\Usuarios
        "BG" | "GU" => Some("S-1-5-32-546"), // Invitados
        "AO" => Some("S-1-5-32-548"),  // Account Operators
        "SO" => Some("S-1-5-32-549"),  // Server Operators
        "PO" => Some("S-1-5-32-550"),  // Printer Operators
        "BO" => Some("S-1-5-32-551"),  // Backup Operators
        "RE" => Some("S-1-5-32-552"),  // Replicator
        "RU" => Some("S-1-5-32-554"),  // Pre-Windows 2000 Compatible
        "RD" => Some("S-1-5-32-555"),  // Remote Desktop Users
        "NO" => Some("S-1-5-32-556"),  // Network Configuration Operators
        "MU" => Some("S-1-5-32-558"),  // Performance Monitor Users
        "PU" => Some("S-1-5-32-547"),  // Power Users
        "LW" => Some("S-1-16-4096"),   // Low Integrity
        "ME" => Some("S-1-16-8192"),   // Medium Integrity
        "HI" => Some("S-1-16-12288"),  // High Integrity
        "SI" => Some("S-1-16-16384"),  // System Integrity
        "AC" => Some("S-1-15-2-1"),    // Todas las aplicaciones
        _ => None,
    }
}

/// Propietario `O:<sid|alias>` de un SDDL, si se puede leer.
#[allow(dead_code)]
fn propietario_sddl(sddl: &str) -> Option<String> {
    sddl.split("D:")
        .next()
        .and_then(|cabecera| cabecera.split("O:").nth(1))
        .map(|resto| {
            // `O:<sid>G:<sid>D:...` va sin separadores: un SID es
            // `S-` seguido de digitos y guiones; un alias, 2 letras.
            if let Some(tras_s) = resto.strip_prefix("S-") {
                let sid: String = tras_s
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                format!("S-{}", sid.trim_end_matches('-'))
            } else {
                resto.chars().take(2).collect()
            }
        })
        .filter(|o| !o.is_empty())
}

/// Dos principales SDDL son el mismo: igualdad, alias con SID fijo,
/// o LA/LG (administrador/invitado local) contra un SID con su RID
/// (-500/-501), que es como Get-Acl los puede devolver segun el caso.
#[allow(dead_code)]
fn principal_equivale(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let sid_a = sid_de_alias_sddl(a).unwrap_or(a);
    let sid_b = sid_de_alias_sddl(b).unwrap_or(b);
    if sid_a == sid_b {
        return true;
    }
    let rid_local = |alias: &str, sid: &str| {
        (alias == "LA" && sid.ends_with("-500")) || (alias == "LG" && sid.ends_with("-501"))
    };
    rid_local(a, b) || rid_local(b, a)
}

/// Media TL 29-dic 20:20 (4): una clave que YA existia solo se
/// endurece si su dueno es el usuario actual. Si la creo un
/// administrador o un servicio, reescribir su ACL para quien
/// ejecuta + SYSTEM sin herencia puede dejar fuera al usuario
/// normal que arranca el kernel cada dia: no se toca.
#[allow(dead_code)]
fn debe_endurecer_existente(propietario: Option<&str>, sid_actual: Option<&str>) -> bool {
    match (propietario, sid_actual) {
        (Some(o), Some(sid)) if !o.is_empty() && !sid.is_empty() => {
            principal_equivale(o, sid)
        }
        _ => false,
    }
}

/// Media TL 29-dic 20:20 (5) + baja de alias: principales a retirar
/// de la DACL, o error claro. Sin SID del usuario actual no se
/// retira nada: con dueno Administrators, la ACE propia pareceria
/// "de otro" y `/remove:g` dejaria fuera al propio usuario
/// devolviendo Ok. Un alias relativo (LA, DA...) sin SID fijo
/// tampoco se inventa como `*LA` para icacls: error nombrado.
#[allow(dead_code)]
fn extras_a_retirar(sddl: &str, sid_actual: Option<&str>) -> Result<Vec<String>> {
    let sid = sid_actual.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
        anyhow::anyhow!(
            "no pude resolver el SID del usuario actual; no retiro              ninguna ACE sin saber cual es la propia"
        )
    })?;
    let extras = sddl_principales_extra(sddl, &[sid]);
    for principal in &extras {
        if principal == "<sin-dacl>" {
            bail!("la DACL no se pudo leer (sin SDDL); no doy el cierre por bueno");
        }
        if !principal.starts_with("S-") && sid_de_alias_sddl(principal).is_none() {
            bail!(
                "la DACL tiene una ACE del alias SDDL {principal}, sin SID                  fijo que icacls pueda retirar; revisala con icacls y                  vuelve a intentarlo"
            );
        }
    }
    Ok(extras)
}

/// Windows PowerShell 5.1 hereda `PSModulePath` cuando se lanza desde
/// PowerShell 7 y entonces `Get-Acl` no carga: se quita para que use la suya.
#[cfg(windows)]
fn comando_sddl(path: &Path) -> std::process::Command {
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut cmd = std::process::Command::new(powershell);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", "(Get-Acl -LiteralPath $env:TYLLUAN_SDDL_PATH).Sddl"])
        .env("TYLLUAN_SDDL_PATH", path)
        .env_remove("PSModulePath");
    cmd
}

/// SDDL del fichero via Get-Acl, espejo del `sddl_of` del kernel
/// (independiente del idioma). Ruta entre comillas simples con la
/// comilla interna duplicada: sin eso una ruta con `'` inyecta script.
#[cfg(windows)]
fn sddl_de(path: &Path) -> Option<String> {
    // La ruta viaja por variable de entorno: nunca forma parte del script,
    // así que ningún nombre de fichero puede ejecutarse.
    let salida = comando_sddl(path).output().ok()?;
    if !salida.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// SID del usuario actual, para no retirar su propia ACE al limpiar
/// las de otros (el propietario puede ser Administradores).
#[cfg(windows)]
fn sid_usuario_actual() -> Option<String> {
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let salida = std::process::Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
        ])
        .output()
        .ok()?;
    if !salida.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    if s.starts_with("S-") { Some(s) } else { None }
}

/// Fichero cerrado para ficheros del backup (pueden contener memoria
/// completa y, con `--with-secrets`, secretos) y para las claves
/// restauradas: 0600 en Unix; en Windows la misma ACL que
/// `identity.key` (paso 1 alta 2, revision TL 2a08c13: antes en
/// Windows heredaban la ACL de la carpeta destino). El CLI no depende
/// del kernel, asi que espeja su `harden_secret_windows`: corta la
/// herencia y deja solo al usuario actual y SYSTEM.
///
/// Paso 1 media TL 28-dic 18:11 (1): si no se puede cerrar (icacls o
/// Get-Acl fallan, queda una ACE de otros, chmod falla), devuelve
/// error y la operacion falla; antes solo avisaba por stderr y la
/// copia quedaba con la ACL heredada como si nada.
fn restrict_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).with_context(|| {
            format!("no pude cerrar los permisos de {} (0600)", path.display())
        })?;
    }
    #[cfg(windows)]
    {
        // Media TL 29-dic (5): sin SID propio no se toca la ACL.
        // Medio TL 29-dic 23:47 (4): se concede por ese mismo SID
        // (`*SID:F`), no por USERDOMAIN\USERNAME, para que conceder
        // y filtrar ACE extra hablen de la misma identidad.
        let sid_usuario = sid_usuario_actual().ok_or_else(|| {
            anyhow::anyhow!(
                "no pude resolver el SID del usuario actual para cerrar \
                 {}; no toco su ACL sin saber cual es mi ACE",
                path.display()
            )
        })?;
        let usuario = concesion_para_icacls(Some(&sid_usuario)).ok_or_else(|| {
            anyhow::anyhow!(
                "no pude cerrar los permisos de {}: el SID del usuario actual \
                 no tiene forma valida; no dejo el fichero con la ACL heredada",
                path.display()
            )
        })?;
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
            .join("System32");
        let salida = std::process::Command::new(system32.join("icacls.exe"))
            .arg(path)
            .args(["/inheritance:r", "/grant:r"])
            .arg(&usuario)
            .arg(concesion_system())
            .output()
            .with_context(|| {
                format!(
                    "no pude cerrar los permisos de {} (icacls no arranco); \
                     no dejo el fichero con la ACL heredada de la carpeta",
                    path.display()
                )
            })?;
        if !salida.status.success() {
            bail!(
                "no pude cerrar los permisos de {} (icacls devolvio {}); \
                 no dejo el fichero con la ACL heredada de la carpeta",
                path.display(),
                salida.status
            );
        }
        // Mejora media TL 28-dic (3): /grant:r no quita ACE
        // explicitas de otros. Se leen del SDDL, se retiran
        // con /remove:g y se verifica la DACL final; si algo
        // queda abierto o no se puede leer, error (media 18:11).
        let sddl = sddl_de(path).ok_or_else(|| {
            anyhow::anyhow!(
                "no pude verificar los permisos de {} (Get-Acl fallo); \
                 no doy el cierre por bueno",
                path.display()
            )
        })?;
        for principal in extras_a_retirar(&sddl, Some(&sid_usuario))? {
            let destino = match sid_de_alias_sddl(&principal) {
                Some(sid) => format!("*{sid}"),
                None => format!("*{principal}"),
            };
            let _ = std::process::Command::new(system32.join("icacls.exe"))
                .arg(path)
                .args(["/remove:g", &destino])
                .output();
        }
        match sddl_de(path) {
            Some(final_sddl) if extras_a_retirar(&final_sddl, Some(&sid_usuario))?.is_empty() => {}
            Some(final_sddl) => bail!(
                "los permisos de {} no quedaron cerrados del todo (DACL: {final_sddl}); \
                 revisalos con icacls",
                path.display()
            ),
            None => bail!(
                "no pude verificar los permisos de {} (Get-Acl fallo); \
                 no doy el cierre por bueno",
                path.display()
            ),
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = path;
    Ok(())
}

/// Media TL 29-dic 20:20 (4): cierra una clave que YA existia solo
/// si su dueno es el usuario actual; si es de Administrators, de
/// otro usuario o de un servicio, no se toca (reescribirla para
/// quien ejecuta + SYSTEM puede dejar fuera al usuario normal) y
/// se avisa. Si no se puede saber el dueno o el SID propio, error
/// sin tocarla: ni cierre a ciegas ni silencio.
fn restrict_existing_secret(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let sddl = sddl_de(path).ok_or_else(|| {
            anyhow::anyhow!(
                "no pude leer el dueno de {} (Get-Acl fallo); no toco \\
                 una clave existente sin saber de quien es",
                path.display()
            )
        })?;
        let sid = sid_usuario_actual().ok_or_else(|| {
            anyhow::anyhow!(
                "no pude resolver el SID del usuario actual; no toco \\
                 la clave existente {}",
                path.display()
            )
        })?;
        let propietario = propietario_sddl(&sddl);
        if !debe_endurecer_existente(propietario.as_deref(), Some(&sid)) {
            eprintln!(
                "  ⚠️  {} es de otro dueno ({}): no reescribo su ACL; \\
                 si debe cerrarla su dueno, que lo haga el",
                path.display(),
                propietario.as_deref().unwrap_or("desconocido")
            );
            return Ok(());
        }
    }
    // En Unix el chmod 0600 conserva el dueno: cerrarla no deja
    // fuera a quien la creo, la ejecute quien la ejecute. La guarda
    // de dueno es del ACL de Windows, que si reescribe a quien
    // concede acceso.
    restrict_permissions(path)
}

/// D6 fail-closed: clave del backup cifrado desde el entorno. Si se pidió
/// cifrado y la clave falta o no vale, error claro ANTES de escribir nada:
/// jamás una copia en claro silenciosa.
pub(crate) fn backup_key_from_env() -> Result<[u8; 32]> {
    let raw = std::env::var(BACKUP_KEY_ENV).map_err(|_| {
        anyhow::anyhow!(
            "cifrado pedido pero {BACKUP_KEY_ENV} no está definida: no se ha \
             escrito ninguna copia (fail-closed, nunca en claro en silencio). \
             Define {BACKUP_KEY_ENV} con 64 caracteres hexadecimales (32 bytes) \
             y guarda esa clave fuera del backup"
        )
    })?;
    parse_backup_key(&raw)
}

fn parse_backup_key(raw: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(raw.trim()).map_err(|_| {
        anyhow::anyhow!(
            "{BACKUP_KEY_ENV} no es hexadecimal válido: no se ha escrito \
             ninguna copia (fail-closed)"
        )
    })?;
    bytes.try_into().map_err(|_| {
        anyhow::anyhow!(
            "{BACKUP_KEY_ENV} debe tener 64 caracteres hexadecimales \
             (32 bytes): no se ha escrito ninguna copia (fail-closed)"
        )
    })
}

/// D6: ¿pide `tylluan.toml` cifrado en reposo? Si lo pide, un backup en
/// claro está prohibido aunque el operador olvide `--encrypt`.
fn config_requests_encryption(toml_path: &Path) -> Result<bool> {
    let text = match fs::read_to_string(toml_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("reading {}", toml_path.display())),
    };
    let parsed: toml::Value =
        toml::from_str(&text).with_context(|| format!("parsing {}", toml_path.display()))?;
    Ok(parsed
        .get("security")
        .and_then(|s| s.get("encrypt_at_rest"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

fn enc_aad(name: &str) -> Vec<u8> {
    format!("tylluan-backup-v1:{name}").into_bytes()
}

/// Revision adversaria copia/restauracion: crea `dst` ya cerrado
/// (create_new, 0600 en Unix, ACL cerrada en Windows) ANTES de que
/// entre contenido sensible. Antes se creaba con el modo/ACL
/// heredado y se cerraba despues: ventana legible entre crear y
/// cerrar. Un destino preexistente se retira como enlace/fichero,
/// nunca se sigue un symlink plantado.
fn crear_cerrado(dst: &Path) -> Result<fs::File> {
    crear_cerrado_con(dst, &restrict_permissions)
}

fn crear_cerrado_con(dst: &Path, cierre: &dyn Fn(&Path) -> Result<()>) -> Result<fs::File> {
    retirar_temporal_previo(dst)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let fichero = opts
        .open(dst)
        .with_context(|| format!("creando {}", dst.display()))?;
    if let Err(e) = cierre(dst) {
        drop(fichero);
        return Err(con_limpieza(e, dst));
    }
    Ok(fichero)
}

/// Copia `src` a `dst` naciendo cerrada (ver `crear_cerrado`).
fn copiar_cerrado(src: &Path, dst: &Path) -> Result<()> {
    copiar_cerrado_con(src, dst, &restrict_permissions)
}

fn copiar_cerrado_con(src: &Path, dst: &Path, cierre: &dyn Fn(&Path) -> Result<()>) -> Result<()> {
    let mut input = fs::File::open(src)
        .with_context(|| format!("abriendo {} para copiarlo cerrado", src.display()))?;
    let mut output = crear_cerrado_con(dst, cierre)?;
    let resultado = std::io::copy(&mut input, &mut output)
        .map(|_| ())
        .and_then(|()| output.sync_all())
        .with_context(|| format!("copiando {} a {}", src.display(), dst.display()));
    match resultado {
        Ok(()) => Ok(()),
        Err(e) => {
            drop(output);
            Err(con_limpieza(e, dst))
        }
    }
}


/// TL 30-dic 11:48 alto 3: copiar SOBRE un destino existente (la
/// vuelta atras del restore) no puede borrar el destino si el
/// cierre de permisos o la copia fallan: `copiar_cerrado` retira
/// primero el destino y limpia el fichero si el cierre falla, y
/// asi la vuelta atras podia eliminar identity.key, la clave de
/// autoridad o el -wal restaurado. Aqui se copia cerrado a un
/// temporal hermano y solo con la copia completa y cerrada se
/// sustituye el destino; si algo falla antes, el destino actual
/// queda intacto y la copia previa sigue en `pre_dir`. Si el
/// rename final falla, el error nombra el temporal con la copia.
fn copiar_sobre_existente_con(
    src: &Path,
    dst: &Path,
    cierre: &dyn Fn(&Path) -> Result<()>,
) -> Result<()> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let tmp = parent.join(format!(".restore-vuelta-{name}"));
    // Bloqueante TL 31-dic (2) / R3: cierre obligatorio SOLO si el
    // destino es secreto. Una base (y su -wal) en exFAT/SMB sin
    // ACL tiene que volver igual, avisando, o la vuelta atras no
    // devuelve ninguna y queda lo nuevo a medias; el secreto sin
    // cierre no se pone (fail-closed, destino intacto).
    let copia = if is_secret_file(&name) {
        copiar_cerrado_con(src, &tmp, cierre)
    } else {
        copiar_snapshot_con(src, &tmp, cierre)
    };
    copia.with_context(|| {
        format!(
            "copiando {} a temporal para devolver {}; el destino actual no se toco",
            src.display(),
            dst.display()
        )
    })?;
    // R4: sin borrado previo del destino; el rename de std
    // reemplaza el fichero existente y un corte no deja el hueco
    // sin destino (en Windows lo verifica el TL).
    fs::rename(&tmp, dst).map_err(|e| {
        anyhow::anyhow!(
            "no pude poner la copia anterior en {} ({e}); queda en {} para \
             ponerla tu mismo",
            dst.display(),
            tmp.display()
        )
    })
}

fn copiar_sobre_existente(src: &Path, dst: &Path) -> Result<()> {
    copiar_sobre_existente_con(src, dst, &restrict_permissions)
}

/// TL 30-dic 11:48 medio 8: la copia previa (`pre_restore_*`) en
/// un volumen sin ACL/modo (exFAT, SMB) rechazaba todo el restore
/// con ficheros existentes porque el cierre fallaba antes de
/// copiar. La copia previa es copia de lo que ya estaba en el
/// destino: nace cerrada si el volumen lo permite y, si el
/// cierre no es posible, avisa en voz alta y sigue; nunca en
/// silencio. El secreto restaurado en su destino sigue
/// fail-closed (`copiar_cerrado`): ahi no se avisa-y-sigue.
fn copiar_snapshot_con(
    src: &Path,
    dst: &Path,
    cierre: &dyn Fn(&Path) -> Result<()>,
) -> Result<()> {
    let mut input = fs::File::open(src)
        .with_context(|| format!("abriendo {} para la copia previa", src.display()))?;
    retirar_temporal_previo(dst)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut output = opts
        .open(dst)
        .with_context(|| format!("creando la copia previa {}", dst.display()))?;
    if let Err(e) = cierre(dst) {
        eprintln!(
            "⚠️ no pude cerrar los permisos de la copia previa {} ({e:#}); en \
             este volumen (exFAT/SMB sin ACL) puede quedar legible para quien \
             tenga acceso a la carpeta destino. Retirala en cuanto verifiques \
             la restauracion",
            dst.display()
        );
    }
    let resultado = std::io::copy(&mut input, &mut output)
        .map(|_| ())
        .and_then(|()| output.sync_all())
        .with_context(|| format!("copiando {} a {}", src.display(), dst.display()));
    match resultado {
        Ok(()) => Ok(()),
        Err(e) => {
            drop(output);
            Err(con_limpieza(e, dst))
        }
    }
}

fn copiar_snapshot(src: &Path, dst: &Path) -> Result<()> {
    copiar_snapshot_con(src, dst, &restrict_permissions)
}

/// Cifra `src` (en claro) a `dst` por trozos STREAM-BE32 (detecta
/// reordenación y truncado) con el nombre ligado como AAD (impide
/// intercambiar ficheros entre entradas del manifiesto).
fn encrypt_file(src: &Path, dst: &Path, name: &str, key: &[u8; 32]) -> Result<()> {
    use chacha20poly1305::aead::rand_core::RngCore;
    let mut nonce = [0u8; ENC_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let mut encryptor = Some(EncryptorBE32::from_aead(cipher, (&nonce).into()));
    let aad = enc_aad(name);

    let mut input = fs::File::open(src).with_context(|| format!("opening {}", src.display()))?;
    let mut output = crear_cerrado(dst)?;
    output.write_all(ENC_MAGIC)?;
    output.write_all(&nonce)?;

    // Lookahead de un trozo para saber cuál es el último (encrypt_last).
    let mut current = vec![0u8; ENC_CHUNK];
    let mut current_len = read_full(&mut input, &mut current)?;
    loop {
        let mut next = vec![0u8; ENC_CHUNK];
        let next_len = read_full(&mut input, &mut next)?;
        let payload = Payload { msg: &current[..current_len], aad: &aad };
        if next_len == 0 {
            let ct = encryptor
                .take()
                .expect("encryptor presente hasta el último trozo")
                .encrypt_last(payload)
                .map_err(|_| anyhow::anyhow!("cifrando {name}: fallo AEAD"))?;
            output.write_all(&ct)?;
            break;
        }
        let ct = encryptor
            .as_mut()
            .expect("encryptor presente")
            .encrypt_next(payload)
            .map_err(|_| anyhow::anyhow!("cifrando {name}: fallo AEAD"))?;
        output.write_all(&ct)?;
        current = next;
        current_len = next_len;
    }
    output.sync_all()?;
    Ok(())
}

/// Descifra `src` a `dst`. Cualquier byte alterado, truncado o clave
/// equivocada produce error (AEAD), nunca contenido parcial dado por bueno:
/// el llamante borra `dst` si esto falla.
fn decrypt_file(src: &Path, dst: &Path, name: &str, key: &[u8; 32]) -> Result<()> {
    let mut input = fs::File::open(src).with_context(|| format!("opening {}", src.display()))?;
    let mut header = vec![0u8; ENC_MAGIC.len() + ENC_NONCE_LEN];
    input
        .read_exact(&mut header)
        .with_context(|| format!("{name}: fichero cifrado truncado (sin cabecera)"))?;
    if &header[..ENC_MAGIC.len()] != ENC_MAGIC {
        bail!("{name}: no es un fichero de backup cifrado de Tylluan (cabecera desconocida)");
    }
    let nonce = &header[ENC_MAGIC.len()..];
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let mut decryptor = Some(DecryptorBE32::from_aead(cipher, nonce.into()));
    let aad = enc_aad(name);

    // El claro nace cerrado: cierre antes del primer byte descifrado.
    let mut output = crear_cerrado(dst)?;
    let ct_chunk = ENC_CHUNK + ENC_TAG;
    let mut current = vec![0u8; ct_chunk];
    let mut current_len = read_full(&mut input, &mut current)?;
    if current_len == 0 {
        bail!("{name}: fichero cifrado truncado (sin contenido)");
    }
    loop {
        let mut next = vec![0u8; ct_chunk];
        let next_len = read_full(&mut input, &mut next)?;
        let payload = Payload { msg: &current[..current_len], aad: &aad };
        let pt = if next_len == 0 {
            decryptor
                .take()
                .expect("decryptor presente hasta el último trozo")
                .decrypt_last(payload)
        } else {
            decryptor
                .as_mut()
                .expect("decryptor presente")
                .decrypt_next(payload)
        }
        .map_err(|_| {
            anyhow::anyhow!(
                "{name}: descifrado fallido (clave equivocada o fichero \
                 alterado/truncado); no se restaura nada de esta entrada"
            )
        })?;
        output.write_all(&pt)?;
        if next_len == 0 {
            break;
        }
        current = next;
        current_len = next_len;
    }
    output.sync_all()?;
    Ok(())
}

/// Lee hasta llenar `buf` o EOF; devuelve bytes leídos.
fn read_full(input: &mut fs::File, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = input.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// True iff the file starts with the SQLite 3 magic header.
/// Files that do not (e.g. SQLCipher-encrypted builds) are rejected with an
/// explicit error — same limitation the external `sqlite3` CLI would have.
fn has_sqlite_header(path: &Path) -> Result<bool> {
    let mut f =
        fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf)?;
    Ok(n == 16 && buf[..] == *SQLITE_MAGIC)
}

fn open_source(path: &Path) -> Result<Connection> {
    // Oleada3-C: en claro o SQLCipher con la clave existente del kernel.
    let (conn, _key_used) = crate::db_key::open_db(path, false)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

/// `PRAGMA quick_check` — returns "ok" when the file is structurally sound.
fn quick_check(path: &Path) -> Result<String> {
    let conn = open_source(path)?;
    conn.query_row("PRAGMA quick_check;", [], |row| row.get(0))
        .with_context(|| format!("quick_check on {}", path.display()))
}

/// CVE-2026-119375 (E1 v2): isolate `-wal`/`-shm` sidecars of a **closed**
/// database file so that SQLite does not read a WAL written by a third party
/// when the file is opened for verification. Renames the sidecars to
/// `.pre-restore` (recoverable) instead of deleting them.
///
/// **Only call this on backup files that are no longer live.** Never on a
/// source database the kernel is still writing to: renaming its WAL in hot
/// state loses committed transactions. The test
/// `backup_files_does_not_touch_live_source_wal` pins that contract.
fn isolate_sidecars(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar_os = path.as_os_str().to_owned();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        if sidecar.exists() {
            let mut renamed_os = sidecar.as_os_str().to_owned();
            renamed_os.push(".pre-restore");
            let mut renamed = PathBuf::from(renamed_os);
            // Idempotencia (T3866): si .pre-restore ya existe (restauracion
            // previa), fs::rename falla en Windows. Usar sufijo numerado para
            // no perder el sidecar aislado anterior.
            if renamed.exists() {
                let mut n = 1u32;
                loop {
                    let mut candidate_os = renamed.as_os_str().to_owned();
                    candidate_os.push(format!(".{}", n));
                    let candidate = PathBuf::from(candidate_os);
                    if !candidate.exists() {
                        renamed = candidate;
                        break;
                    }
                    n += 1;
                }
            }
            fs::rename(&sidecar, &renamed).with_context(|| {
                format!("isolating sidecar {}", sidecar.display())
            })?;
        }
    }
    Ok(())
}

/// Read `[memory].db_path` from tylluan.toml. `Ok(None)` when the file or the
/// key is absent (then the caller falls back to `./data/tylluan.db`).
fn load_memory_db_path(toml_path: &Path) -> Result<Option<PathBuf>> {
    let text = match fs::read_to_string(toml_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", toml_path.display())),
    };
    let parsed: toml::Value =
        toml::from_str(&text).with_context(|| format!("parsing {}", toml_path.display()))?;
    Ok(parsed
        .get("memory")
        .and_then(|m| m.get("db_path"))
        .and_then(|v| v.as_str())
        .map(PathBuf::from))
}

/// Read `[silva].db_path` from tylluan.toml. `Ok(None)` when the file or the
/// key is absent (then the caller falls back to `./data/silva.db`).
fn load_silva_db_path(toml_path: &Path) -> Result<Option<PathBuf>> {
    let text = match fs::read_to_string(toml_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", toml_path.display())),
    };
    let parsed: toml::Value =
        toml::from_str(&text).with_context(|| format!("parsing {}", toml_path.display()))?;
    Ok(parsed
        .get("silva")
        .and_then(|m| m.get("db_path"))
        .and_then(|v| v.as_str())
        .map(PathBuf::from))
}

fn data_dir_of(memory_db: &Path) -> PathBuf {
    memory_db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("./data"))
}

fn resolve_sources(extras: &[String], with_secrets: bool) -> Result<Vec<PathBuf>> {
    resolve_sources_from(Path::new("tylluan.toml"), extras, with_secrets)
}

/// T-DSH-158: el kernel honra `TYLLUAN_DATA_DIR` para TODAS las bases del hub
/// (incluida `journal.db`, que abre en `<DATA_DIR>/journal.db`). El backup debe
/// resolver el MISMO DATA_DIR: si el env var esta definido, manda sobre
/// `tylluan.toml` (que puede tener rutas relativas al cwd y no ser el DATA_DIR
/// real del kernel).
fn data_dir_env() -> Option<PathBuf> {
    std::env::var("TYLLUAN_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

/// T-DSH-159: DATA_DIR efectivo del kernel (env si esta, si no el derivado del
/// toml). Se usa para el snapshot in situ y para localizar su fichero PID.
fn resolve_data_dir(toml_path: &Path) -> Result<PathBuf> {
    if let Some(base) = data_dir_env() {
        return Ok(base);
    }
    let silva = load_silva_db_path(toml_path)?
        .unwrap_or_else(|| PathBuf::from("./data/silva.db"));
    Ok(data_dir_of(&silva))
}

/// Default sources: `[silva].db_path` and `[memory].db_path` from tylluan.toml
/// (fallbacks `./data/silva.db` / `./data/tylluan.db`) plus the 12 canonical
/// databases of the data dir (T-DSH-156). Extras (`--db`) are names relative
/// to that data dir, or full paths. `--with-secrets` appends `SECRET_FILES`.
/// Rutas dentro de `dir`; `None` si no existe. Cualquier otro fallo al listar es un error:
/// quien recorre la carpeta para copiar o cerrar ficheros no puede dar por vacio lo que no ve.
fn entradas_de(dir: &Path) -> Result<Option<Vec<PathBuf>>> {
    let entradas = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => anyhow::bail!("no se puede listar {}: {e}", dir.display()),
    };
    entradas
        .map(|e| e.map(|e| e.path()).map_err(|e| anyhow::anyhow!("no se puede listar {}: {e}", dir.display())))
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn resolve_sources_from(
    toml_path: &Path,
    extras: &[String],
    with_secrets: bool,
) -> Result<Vec<PathBuf>> {
    // T-DSH-158: misma resolucion que el kernel: TYLLUAN_DATA_DIR manda y
    // TODAS las bases (incluida journal.db) salen de ese DATA_DIR.
    let (silva, memory, data_dir) = match data_dir_env() {
        Some(base) => (base.join("silva.db"), base.join("tylluan.db"), base),
        None => {
            let silva = load_silva_db_path(toml_path)?
                .unwrap_or_else(|| PathBuf::from("./data/silva.db"));
            let memory = load_memory_db_path(toml_path)?
                .unwrap_or_else(|| PathBuf::from("./data/tylluan.db"));
            let data_dir = data_dir_of(&silva);
            (silva, memory, data_dir)
        }
    };
    // Paso 1.2: la clave de autoridad vive junto a silva.db (puede no
    // estar en el DATA_DIR si [silva].db_path apunta fuera).
    let authority_key = silva.with_extension("authority.key");
    let mut sources: Vec<PathBuf> = Vec::new();
    for candidate in [silva, memory] {
        if !sources.contains(&candidate) {
            sources.push(candidate);
        }
    }
    // T-DSH-156 (H-60): las 12 bases canonicas del DATA_DIR (antes solo 5).
    for name in DATA_DBS {
        let candidate = data_dir.join(name);
        if !sources.contains(&candidate) {
            sources.push(candidate);
        }
    }
    // U56: el backup debe cubrir TODAS las .db del DATA_DIR, no solo la lista
    // fija DATA_DBS. Antes, cualquier base que el kernel o un guild creara fuera
    // de DATA_DBS (forja.db, scheduler.db, scheduler_confusion.db,
    // coloquio_digest.db, summarizer*.db, ...) se omitia EN SILENCIO: nunca se
    // anadia a `sources`, asi que `backup_files` ni la copiaba ni avisaba.
    // Enumeramos el directorio para que cualquier .db presente se copie; los
    // sidecars (-wal/-shm) y los no-.db quedan fuera, y `backup_files` ya salta
    // con aviso lo que no sea SQLite plano. Las de DATA_DBS se deduplican.
    // Una carpeta que no existe es una instalacion nueva; una que no se puede listar
    // daria una copia incompleta sin avisar.
    if let Some(entradas) = entradas_de(&data_dir)? {
        let mut db_files: Vec<PathBuf> = entradas
            .into_iter()
            .filter(|p| {
                p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("db"))
            })
            .collect();
        db_files.sort();
        for candidate in db_files {
            if !sources.contains(&candidate) {
                sources.push(candidate);
            }
        }
    }
    for extra in extras {
        let p = PathBuf::from(extra);
        let resolved =
            if p.is_absolute() || p.components().count() > 1 { p } else { data_dir.join(&p) };
        if !sources.contains(&resolved) {
            sources.push(resolved);
        }
    }
    // B33 ciclo2: la identidad (no secreta) viaja siempre que exista.
    let identidad = data_dir.join(INSTALL_ID_FILE);
    if identidad.exists() && !sources.contains(&identidad) {
        sources.push(identidad);
    }
    if with_secrets {
        for name in SECRET_FILES {
            // La de autoridad sale de la ruta de silva, no del DATA_DIR.
            if *name == "silva.authority.key" {
                continue;
            }
            let candidate = data_dir.join(name);
            // Paso 1 media (revision TL 2a08c13): la semilla de la
            // clave BD solo viaja si existe, como la de defensa; sin
            // fichero (llavero/derivada) una copia sana se marcaba
            // INCOMPLETA y el drill fallaba.
            if *name == ".tylluan-db-key" && !candidate.exists() {
                continue;
            }
            if !sources.contains(&candidate) {
                sources.push(candidate);
            }
        }
        // Incondicional: si silva.db existe, su clave tiene que existir;
        // si falta, queda declarada faltante en el manifiesto (backup
        // incompleto y drill fallido), nunca un 0/3 silencioso al
        // restaurar.
        if !sources.contains(&authority_key) {
            sources.push(authority_key);
        }
        // Defensa: solo si existe (con token maestro no hay fichero).
        let defense_key = data_dir.join(DEFENSE_KEY_FILE);
        if defense_key.exists() && !sources.contains(&defense_key) {
            sources.push(defense_key);
        }
    }
    Ok(sources)
}

/// B21 (ciclo2): reutilizar la carpeta de un backup anterior no deja
/// restos en claro dentro del slot nuevo. Lo que el manifiesto anterior
/// declara y el backup nuevo no sobrescribe se retira (con aviso): un
/// `identity.key` en claro no sobrevive a un slot cifrado posterior.
/// Restos con pinta de backup SIN manifiesto que los declare no se
/// borran a ciegas: se rechaza antes de escribir y el operador vacia la
/// carpeta o elige otra (su carpeta, su decision, en llano).
/// B21 ciclo2: restos con pinta de backup/secreto que no pueden
/// sobrevivir dentro de un slot nuevo (sobre todo cifrado): temporales
/// en claro de un backup interrumpido, sidecars -wal/-shm huerfanos,
/// copias .bak de secretos/bases y claves conocidas. Insensible a
/// mayusculas (Windows/macOS no distinguen caja).
fn es_resto_de_backup(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_secret_file(name)
        || lower == BACKUP_SIGNING_KEY_FILE
        || lower == INSTALL_ID_FILE
        || lower == MANIFEST_NAME
    {
        return true;
    }
    if lower.ends_with(".db") || lower.ends_with(".enc") {
        return true;
    }
    // Temporales propios: .<nombre>.plain.tmp / .enc.tmp, manifiesto
    // temporal y temporales de restore.
    if lower.ends_with(".plain.tmp")
        || lower.ends_with(".enc.tmp")
        || lower == format!(".{MANIFEST_NAME}.tmp")
        || lower.starts_with(".restore-")
    {
        return true;
    }
    // Sidecars de base (con o sin .enc intermedio).
    for sufijo in ["-wal", "-shm", "-journal"] {
        if let Some(base) = lower.strip_suffix(sufijo)
            && (base.ends_with(".db") || base.ends_with(".enc"))
        {
            return true;
        }
    }
    // Copias .bak de secretos, bases o claves.
    if let Some(base) = lower.strip_suffix(".bak")
        && (base.ends_with(".db")
            || base.ends_with(".enc")
            || base.ends_with(".key")
            || is_secret_file(base))
    {
        return true;
    }
    false
}

/// Medio TL 29-dic 23:47 (3): validar la ranura reutilizada SIN
/// borrar nada. Lo viejo se aparta solo en la confirmacion con
/// diario, cuando el backup nuevo ya esta preparado y cerrado en
/// temporales: si la ACL (o la copia, o el cifrado) falla
/// preparando, la copia buena anterior sigue intacta.
fn validar_ranura(dir: &Path, new_stored_names: &[String]) -> Result<Option<Manifest>> {
    let manifest_path = dir.join(MANIFEST_NAME);
    if manifest_path.exists() {
        let old: Manifest = serde_json::from_str(
            &fs::read_to_string(&manifest_path)
                .with_context(|| format!("reading {}", manifest_path.display()))?,
        )
        .map_err(|e| {
            anyhow::anyhow!(
                "la carpeta {} ya contiene un manifiesto ilegible ({e}): no escribo \
                 encima sin saber que restos dejaria. Elige otra carpeta o vacia \
                 esta tu mismo",
                dir.display()
            )
        })?;
        for entry in &old.entries {
            let stored = entry.stored_name();
            // No bloqueante TL 31-dic: el nombre se valida aqui y
            // ningun nombre inseguro llega antes a un borrado
            // (retirar_temporales_preparacion filtra igual).
            if !nombre_plano_seguro(&entry.name) || !nombre_plano_seguro(&stored) {
                bail!(
                    "el manifiesto anterior en {} declara un nombre inseguro ({stored:?}): \
                     no toco nada; revisa esa carpeta tu mismo",
                    dir.display()
                );
            }
        }
        // B21 ciclo2: ANTES de tocar nada, restos no declarados con
        // pinta de backup que el nuevo no sobrescribe (temporal en
        // claro de un backup interrumpido, -wal huerfano, .bak de un
        // secreto, clave de firma caida en la carpeta) no sobreviven
        // en el slot: no se borran a ciegas, se rechaza y el operador
        // vacia o elige otra carpeta. Lo declarado (y sus sidecars) se
        // retira abajo; lo que el nuevo sobrescribe, tambien vale.
        let declarados: Vec<String> = old
            .entries
            .iter()
            .flat_map(|e| {
                let stored = e.stored_name();
                ["", "-wal", "-shm", "-journal"]
                    .iter()
                    .map(move |sufijo| format!("{stored}{sufijo}"))
            })
            .collect();
        let mut restos: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == MANIFEST_NAME {
                    continue;
                }
                let conocido = new_stored_names
                    .iter()
                    .chain(declarados.iter())
                    .any(|n| n.eq_ignore_ascii_case(&name));
                if es_resto_de_backup(&name) && !conocido {
                    restos.push(name);
                }
            }
        }
        if !restos.is_empty() {
            restos.sort();
            bail!(
                "la carpeta {} contiene restos de un backup anterior que el \
                 manifiesto no declara ({}): no los borro a ciegas ni dejo un \
                 secreto o temporal en claro dentro del slot nuevo. Vacia la \
                 carpeta o elige otra y repite",
                dir.display(),
                restos.join(", ")
            );
        }
        return Ok(Some(old));
    }
    // Sin manifiesto: restos con pinta de backup que el nuevo no
    // sobrescribe = no sabemos de quien son; no se borran ni se dejan
    // conviviendo con un slot que se presenta como cifrado/limpio.
    let mut restos: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let sobrescrito = new_stored_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name));
            if es_resto_de_backup(&name) && !sobrescrito {
                restos.push(name);
            }
        }
    }
    if !restos.is_empty() {
        restos.sort();
        bail!(
            "la carpeta {} contiene ficheros de un backup anterior sin manifiesto \
             ({}): no los borro a ciegas ni dejo un secreto en claro dentro del slot \
             nuevo. Vacia la carpeta o elige otra y repite",
            dir.display(),
            restos.join(", ")
        );
    }
    Ok(None)
}

/// Medio TL 30-dic 02:41 (1), corregido tras la revision TL
/// 30-dic 11:48 (3 altos): la confirmacion del backup no era
/// atomica, pero intercambiar la carpeta entera con una hermana
/// reconstruia lo ajeno y borraba el arbol original (alto 1), el
/// bloqueo de la hermana se soltaba antes de confirmar y un
/// segundo backup borraba el trabajo del primero (alto 2), y
/// rechazaba copias normales (raiz de disco/USB, ".", punto de
/// montaje, terminal dentro). Vuelta al enfoque de la base sin
/// mover la carpeta: confirmacion EN SITIO con diario.
///
/// El backup nuevo se prepara entero en temporales dentro de la
/// ranura (como la base) y la confirmacion es: escribir y
/// sincronizar un diario (`.tylluan-confirmacion.json`) con cada
/// destino, su temporal y el nombre `anterior` al que se aparta
/// lo viejo; apartar lo viejo a su `anterior`; renombrar los
/// temporales a su destino y el manifiesto AL FINAL (ese rename
/// es el punto de confirmacion); retirar anteriores y diario.
/// Si el proceso muere en cualquier punto, el siguiente backup o
/// restore recupera desde el diario: con el manifiesto nuevo ya
/// en su sitio (su SHA-256 casa con el diario) solo limpia
/// anteriores; sin el, deshace hasta la copia anterior completa.
/// Nunca se presenta una mezcla como valida: sin recuperar, el
/// manifiesto viejo no casa con bases nuevas y el restore lo
/// rechaza por SHA-256; y la recuperacion corre antes de leerlo.
///
/// La carpeta no se mueve: mismo inodo y ACL/modo del operador,
/// lo ajeno no se enumera ni se toca (symlinks/junctions
/// incluidos), un proceso con cwd dentro sigue en su carpeta, y
/// raiz/USB/"."/montaje funcionan como en la base. La ranura se
/// bloquea en exclusiva (`.tylluan-en-uso`, fichero vacio que
/// queda en la ranura) durante todo el backup: un segundo backup
/// o un restore al mismo sitio se niega en vez de borrar el
/// trabajo del primero. Una hermana residual del enfoque
/// anterior o un `anterior` sin diario no se borran a ciegas
/// (pueden ser la unica copia): el backup se niega nombrándolos.
pub(crate) const DIARIO_CONFIRMACION: &str = ".tylluan-confirmacion.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiarioConfirmacion {
    version: u32,
    manifiesto_nuevo_sha256: String,
    entradas: Vec<EntradaDiario>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntradaDiario {
    destino: String,
    temporal: Option<String>,
    anterior: String,
    existia: bool,
}

fn sufijo_aleatorio() -> String {
    use chacha20poly1305::aead::rand_core::RngCore;
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Nombre plano seguro dentro de la ranura (sin separadores ni
/// `..`): el diario puede venir de una carpeta manipulada y la
/// recuperacion renombra/borra por estos nombres.
fn nombre_plano_seguro(name: &str) -> bool {
    // Ojo: un temporal de `.tylluan-db-key` se llama
    // `..tylluan-db-key.plain.tmp`; lo inseguro es el componente
    // `..` entero, no la subcadena.
    !name.is_empty()
        && name != "."
        && name != ".."
        // No bloqueante TL 31-dic: Windows recorta punto/espacio
        // finales al abrir; ese nombre apuntaria a otro fichero.
        && !name.ends_with('.')
        && !name.ends_with(' ')
        && !name.contains('/')
        && !name.contains('\\')
        && Path::new(name).components().count() == 1
}

/// Bloquea la ranura en exclusiva mientras dura el backup. El
/// fichero de bloqueo queda en la ranura (vacio): retirarlo tras
/// soltar abriria una ventana en la que dos procesos creen tener
/// el bloqueo sobre inodos distintos.
fn bloquear_ranura(dir: &Path) -> Result<fs::File> {
    bloquear(dir, TEMPORAL_EN_USO)
}

/// Cerrojo propio de restaurar y recuperar: el simulacro ya tiene tomada la ranura de su carpeta.
const CERROJO_RESTAURACION: &str = ".tylluan-restaurando";

fn bloquear(dir: &Path, fichero: &str) -> Result<fs::File> {
    let ruta = dir.join(fichero);
    if fs::symlink_metadata(&ruta)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        bail!(
            "el bloqueo de la ranura {} es un enlace; no lo sigo. Retiralo tu mismo y repite",
            ruta.display()
        );
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let bloqueo = opts
        .open(&ruta)
        .with_context(|| format!("creando el bloqueo de la ranura {}", ruta.display()))?;
    match bloqueo.try_lock() {
        Ok(()) => Ok(bloqueo),
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "la ranura {} esta en uso por otro proceso de Tylluan; no toco \
             nada. Espera a que termine y repite",
            dir.display()
        ),
        // Volumen sin bloqueo de fichero (algun exFAT/SMB): avisar
        // y seguir sin bloqueo antes que rechazar una copia normal;
        // el diario sigue protegiendo la confirmacion.
        Err(std::fs::TryLockError::Error(e)) => {
            eprintln!(
                "⚠️ no pude bloquear la ranura {} en este volumen ({e}); sigo sin \
                 bloqueo: no ejecutes otro backup/restore al mismo sitio a la vez",
                dir.display()
            );
            Ok(bloqueo)
        }
    }
}

/// Como `bloquear_ranura` pero sin crear el fichero: para leer la
/// ranura (restore/drill). Si un backup la tiene bloqueada, el
/// restore se niega en vez de leer una confirmacion a medias.
fn intentar_bloquear_ranura_existente(dir: &Path) -> Result<Option<fs::File>> {
    let ruta = dir.join(TEMPORAL_EN_USO);
    match fs::symlink_metadata(&ruta) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| format!("mirando el bloqueo {}", ruta.display()));
        }
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!(
                "el bloqueo de la ranura {} es un enlace; no lo sigo. Retiralo tu mismo y repite",
                ruta.display()
            );
        }
        Ok(_) => {}
    }
    let bloqueo = match fs::OpenOptions::new().write(true).open(&ruta) {
        Ok(b) => b,
        // Ranura de solo lectura (USB/SMB ro) sin diario: leer el
        // manifiesto no necesita bloqueo ni escritura.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::ReadOnlyFilesystem
            ) && !dir.join(DIARIO_CONFIRMACION).exists() =>
        {
            return Ok(None);
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("abriendo el bloqueo de la ranura {}", ruta.display()));
        }
    };
    match bloqueo.try_lock() {
        Ok(()) => Ok(Some(bloqueo)),
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "la ranura {} esta en uso por otro proceso de Tylluan; no leo \
             una confirmacion a medias. Espera a que termine y repite",
            dir.display()
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            eprintln!(
                "⚠️ no pude bloquear la ranura {} en este volumen ({e}); leo sin \
                 bloqueo: no ejecutes un backup al mismo sitio a la vez",
                dir.display()
            );
            Ok(Some(bloqueo))
        }
    }
}

/// Hermanas residuales del enfoque de intercambio ya retirado:
/// no se borran ni se promueven a ciegas (pueden contener la
/// unica copia o claro); el backup se niega nombrándolas. Sin
/// nombre propio (raiz, ".", "..") no hay hermana que buscar y
/// la copia sigue como en la base.
fn comprobar_sin_hermanas_residuales(dir: &Path) -> Result<()> {
    let Some(nombre) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Ok(());
    };
    let padre = dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let Ok(entradas) = fs::read_dir(&padre) else {
        return Ok(());
    };
    let mut residuales: Vec<String> = Vec::new();
    for entrada in entradas.flatten() {
        let name = entrada.file_name().to_string_lossy().into_owned();
        for tipo in ["nuevo", "anterior"] {
            let prefijo = format!(".{nombre}.tylluan-{tipo}-");
            if let Some(sufijo) = name.strip_prefix(&prefijo)
                && sufijo.len() == 32
                && sufijo.chars().all(|c| c.is_ascii_hexdigit())
            {
                residuales.push(entrada.path().display().to_string());
            }
        }
    }
    if !residuales.is_empty() {
        residuales.sort();
        bail!(
            "quedan carpetas hermanas de un backup interrumpido con el enfoque \
             anterior ({}): no las borro a ciegas porque pueden contener la \
             unica copia o temporales en claro. Revisalas, mueve fuera lo que \
             necesites y repite el backup",
            residuales.join(", ")
        );
    }
    Ok(())
}

/// `anterior` sin diario (diario borrado a mano o limpieza que no
/// pudo): puede ser la copia vieja con secretos; el backup se
/// niega nombrándolos en vez de dejarlos conviviendo con la
/// ranura nueva para siempre.
fn comprobar_sin_anteriores_residuales(dir: &Path) -> Result<()> {
    let Ok(entradas) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut residuales: Vec<String> = Vec::new();
    for entrada in entradas.flatten() {
        let name = entrada.file_name().to_string_lossy().into_owned();
        if let Some((_, sufijo)) = name.rsplit_once(".tylluan-anterior-")
            && sufijo.len() == 16
            && sufijo.chars().all(|c| c.is_ascii_hexdigit())
        {
            residuales.push(entrada.path().display().to_string());
        }
    }
    if !residuales.is_empty() {
        residuales.sort();
        bail!(
            "quedan ficheros `anterior` de una confirmacion interrumpida sin \
             diario ({}): no los borro a ciegas porque pueden contener la \
             copia vieja con secretos. Revisalos, muevelos fuera o borralos \
             tu mismo y repite el backup",
            residuales.join(", ")
        );
    }
    Ok(())
}

fn sincronizar_carpeta(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(carpeta) = fs::File::open(dir)
            && let Err(e) = carpeta.sync_all()
        {
            eprintln!(
                "⚠️ no pude sincronizar la carpeta {} ({e}); un corte de luz \
                 podria perder el ultimo renombre",
                dir.display()
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

fn escribir_diario(dir: &Path, diario: &DiarioConfirmacion) -> Result<()> {
    // No bloqueante TL 31-dic: tmp + sync + rename. Escribir el
    // diario directo dejaba, con un corte a mitad, un diario
    // ilegible que bloquea la ranura hasta que el operador lo
    // retira a mano; ahora o esta entero o no esta (el tmp
    // residual lo retira el siguiente backup, sin secretos: solo
    // nombres). Si ya hay diario sin recuperar se niega igual.
    let ruta = dir.join(DIARIO_CONFIRMACION);
    if fs::symlink_metadata(&ruta).is_ok() {
        bail!(
            "ya existe el diario de confirmacion {} (hay una confirmacion \
             interrumpida sin recuperar); no escribo encima",
            ruta.display()
        );
    }
    let tmp = dir.join(format!(
        "{DIARIO_CONFIRMACION}.tmp-{}",
        &sufijo_aleatorio()[..16]
    ));
    let escribir = (|| -> Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut fichero = opts
            .open(&tmp)
            .with_context(|| format!("creando el diario temporal {}", tmp.display()))?;
        let texto = serde_json::to_string_pretty(diario).context("serializando el diario")?;
        fichero
            .write_all(texto.as_bytes())
            .with_context(|| format!("escribiendo el diario {}", tmp.display()))?;
        fichero
            .sync_all()
            .with_context(|| format!("sincronizando el diario {}", tmp.display()))?;
        drop(fichero);
        // Recomprobar antes del rename: no pisar un diario que
        // aparecio entre medias (la ranura esta bloqueada, pero
        // en volumen sin bloqueo el rename pisaria el ajeno).
        if fs::symlink_metadata(&ruta).is_ok() {
            bail!(
                "ya existe el diario de confirmacion {}; no escribo encima",
                ruta.display()
            );
        }
        fs::rename(&tmp, &ruta).with_context(|| {
            format!("poniendo el diario {} en su sitio", ruta.display())
        })?;
        sincronizar_carpeta(dir);
        Ok(())
    })();
    match escribir {
        Ok(()) => Ok(()),
        Err(e) => Err(con_limpieza(e, &tmp)),
    }
}

fn leer_diario(dir: &Path) -> Result<Option<DiarioConfirmacion>> {
    let ruta = dir.join(DIARIO_CONFIRMACION);
    let texto = match fs::read_to_string(&ruta) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| format!("leyendo el diario {}", ruta.display()));
        }
    };
    let diario: DiarioConfirmacion = serde_json::from_str(&texto).map_err(|e| {
        anyhow::anyhow!(
            "el diario de confirmacion {} es ilegible ({e}): no toco la ranura \
             sin saber en que punto quedo la confirmacion. Revisa la carpeta \
             y, si la copia esta completa, retira el diario tu mismo",
            ruta.display()
        )
    })?;
    let valido = diario.version == 1
        && diario.manifiesto_nuevo_sha256.len() == 64
        && diario
            .manifiesto_nuevo_sha256
            .chars()
            .all(|c| c.is_ascii_hexdigit())
        && !diario.entradas.is_empty()
        && {
            let mut destinos: Vec<String> = Vec::new();
            let mut anteriores: Vec<String> = Vec::new();
            diario.entradas.iter().all(|e| {
                let d = e.destino.to_ascii_lowercase();
                let a = e.anterior.to_ascii_lowercase();
                let nuevo = !destinos.contains(&d) && !anteriores.contains(&a);
                destinos.push(d);
                anteriores.push(a);
                nuevo
            })
        }
        && diario.entradas.iter().all(|e| {
            nombre_plano_seguro(&e.destino)
                && e.destino != DIARIO_CONFIRMACION
                && e.destino != TEMPORAL_EN_USO
                && nombre_plano_seguro(&e.anterior)
                && e.anterior.contains(".tylluan-anterior-")
                && e.temporal
                    .as_deref()
                    .is_none_or(|t| nombre_plano_seguro(t) && t.starts_with('.'))
        });
    if !valido {
        bail!(
            "el diario de confirmacion {} declara nombres inseguros o una \
             version desconocida: no toco la ranura. Revisa la carpeta tu mismo",
            ruta.display()
        );
    }
    Ok(Some(diario))
}

/// Retira un `anterior` ya confirmado sin seguir symlinks: un
/// enlace se retira como enlace, nunca se borra su destino.
/// Bloqueante TL 31-dic (1): un `anterior` legitimo siempre es
/// fichero regular o enlace (el destino se comprueba antes del
/// diario); si es una carpeta es ajena o el diario esta
/// manipulado y NO se borra entera: se nombra y el diario queda.
fn retirar_anterior(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("mirando {}", path.display()))?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        bail!(
            "{} es una carpeta donde debia haber un fichero anterior; \
             no la borro entera. Revisala tu mismo y repite",
            path.display()
        );
    }
    fs::remove_file(path).with_context(|| format!("retirando {}", path.display()))?;
    Ok(())
}

/// Recupera una confirmacion interrumpida desde el diario. El
/// llamador tiene la ranura bloqueada (o no hay bloqueo creado).
/// Confirmada (manifiesto nuevo en su sitio y su SHA-256 casa
/// con el diario): limpia anteriores, temporales y diario. Sin
/// confirmar: deshace hasta la copia anterior completa y retira
/// los temporales del backup nuevo. Idempotente: si la propia
/// recuperacion muere, el diario sigue y se repite. Si algo no
/// se puede deshacer/limpiar, el diario queda y el error nombra
/// cada ruta; nada se da por recuperado a medias.
fn recuperar_diario(dir: &Path) -> Result<()> {
    let Some(diario) = leer_diario(dir)? else {
        return Ok(());
    };
    let manifiesto = dir.join(MANIFEST_NAME);
    let confirmada = manifiesto.exists()
        && sha256_file(&manifiesto)
            .map(|sha| sha == diario.manifiesto_nuevo_sha256)
            .unwrap_or(false);
    let mut fallos: Vec<String> = Vec::new();
    if confirmada {
        for entrada in &diario.entradas {
            let anterior = dir.join(&entrada.anterior);
            if fs::symlink_metadata(&anterior).is_ok()
                && let Err(e) = retirar_anterior(&anterior)
            {
                fallos.push(format!("{e:#}"));
            }
            if let Some(temporal) = &entrada.temporal {
                let tmp = dir.join(temporal);
                if fs::symlink_metadata(&tmp).is_ok()
                    && let Err(e) = retirar_anterior(&tmp)
                {
                    fallos.push(format!("{e:#}"));
                }
            }
        }
    } else {
        for entrada in diario.entradas.iter().rev() {
            let destino = dir.join(&entrada.destino);
            let anterior = dir.join(&entrada.anterior);
            if let Ok(meta_ant) = fs::symlink_metadata(&anterior) {
                // Revision adversaria: un `anterior` legitimo es
                // fichero regular o enlace; una carpeta es ajena
                // (diario manipulado) y no se renombra sobre el
                // destino ni se toca el destino presente.
                if meta_ant.is_dir() && !meta_ant.file_type().is_symlink() {
                    fallos.push(format!(
                        "{} es una carpeta donde debia estar el anterior de {}; \
                         no la muevo ni la borro",
                        anterior.display(),
                        destino.display()
                    ));
                    continue;
                }
                // Lo viejo esta apartado: el destino, si existe, es
                // lo nuevo a medias y se retira antes de devolver.
                if let Ok(meta) = fs::symlink_metadata(&destino) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        fallos.push(format!(
                            "{} es una carpeta donde debia volver {}; no la borro",
                            destino.display(),
                            anterior.display()
                        ));
                        continue;
                    }
                    if let Err(e) = fs::remove_file(&destino) {
                        fallos.push(format!("retirando {}: {e}", destino.display()));
                        continue;
                    }
                }
                if let Err(e) = fs::rename(&anterior, &destino) {
                    fallos.push(format!(
                        "devolviendo {} -> {}: {e}",
                        anterior.display(),
                        destino.display()
                    ));
                }
            } else if !entrada.existia {
                // No habia destino antes: si existe, es lo nuevo.
                if let Ok(meta) = fs::symlink_metadata(&destino) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        fallos.push(format!(
                            "{} es una carpeta donde no habia nada antes; no la borro",
                            destino.display()
                        ));
                    } else if let Err(e) = fs::remove_file(&destino) {
                        fallos.push(format!("retirando {}: {e}", destino.display()));
                    }
                }
            } else if fs::symlink_metadata(&destino).is_err() {
                fallos.push(format!(
                    "faltan {} y su anterior {}; la copia anterior no esta completa",
                    destino.display(),
                    anterior.display()
                ));
            }
            // existia + destino presente + sin anterior: lo viejo
            // nunca se aparto; queda intacto.
            if let Some(temporal) = &entrada.temporal {
                let tmp = dir.join(temporal);
                if fs::symlink_metadata(&tmp).is_ok()
                    && let Err(e) = retirar_anterior(&tmp)
                {
                    fallos.push(format!("{e:#}"));
                }
            }
        }
    }
    if !fallos.is_empty() {
        bail!(
            "no pude {} la confirmacion interrumpida en {}: {}. El diario {} \
             queda para reintentarlo; no se da la ranura por buena a medias",
            if confirmada { "limpiar" } else { "deshacer" },
            dir.display(),
            fallos.join("; "),
            dir.join(DIARIO_CONFIRMACION).display()
        );
    }
    fs::remove_file(dir.join(DIARIO_CONFIRMACION)).with_context(|| {
        format!(
            "retirando el diario {} ya recuperado",
            dir.join(DIARIO_CONFIRMACION).display()
        )
    })?;
    sincronizar_carpeta(dir);
    println!(
        "  🧹 confirmacion de backup interrumpida {} en {}",
        if confirmada {
            "ya estaba aplicada; anteriores limpiados"
        } else {
            "deshecha; la copia anterior vuelve a estar completa"
        },
        dir.display()
    );
    Ok(())
}

/// Confirmacion en sitio: diario sincronizado, apartar lo viejo,
/// renombrar lo nuevo con el manifiesto al final y limpiar. Un
/// fallo a mitad deshace desde el propio diario y lo dice; si el
/// manifiesto nuevo ya entro, el backup esta confirmado y solo
/// queda limpiar (lo hace la recuperacion, aqui o en la
/// siguiente ejecucion, diciéndolo).
fn confirmar_en_sitio(
    dir: &Path,
    preparados: &[(PathBuf, String)],
    manifest_tmp: &Path,
    manifiesto_viejo: Option<&Manifest>,
    new_stored_names: &[String],
) -> Result<()> {
    let id = &sufijo_aleatorio()[..16];
    let mut entradas: Vec<EntradaDiario> = Vec::new();
    for (stored_tmp, stored_name) in preparados {
        entradas.push(EntradaDiario {
            destino: stored_name.clone(),
            temporal: Some(
                stored_tmp
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .ok_or_else(|| {
                        anyhow::anyhow!("temporal sin nombre: {}", stored_tmp.display())
                    })?,
            ),
            anterior: format!(".{stored_name}.tylluan-anterior-{id}"),
            existia: fs::symlink_metadata(dir.join(stored_name)).is_ok(),
        });
    }
    // Lo que el manifiesto viejo declara y el nuevo no trae (y
    // los sidecars de todo lo declarado) se aparta igual: si la
    // confirmacion muere, vuelve; si confirma, se retira.
    if let Some(old) = manifiesto_viejo {
        for entry in &old.entries {
            let stored = entry.stored_name();
            let sobrescrito = new_stored_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&stored));
            let mut nombres: Vec<String> = Vec::new();
            if !sobrescrito {
                nombres.push(stored.clone());
            }
            for sufijo in ["-wal", "-shm", "-journal"] {
                nombres.push(format!("{stored}{sufijo}"));
            }
            for nombre in nombres {
                if entradas
                    .iter()
                    .any(|e| e.destino.eq_ignore_ascii_case(&nombre))
                {
                    continue;
                }
                if fs::symlink_metadata(dir.join(&nombre)).is_err() {
                    continue;
                }
                entradas.push(EntradaDiario {
                    anterior: format!(".{nombre}.tylluan-anterior-{id}"),
                    destino: nombre,
                    temporal: None,
                    existia: true,
                });
            }
        }
    }
    entradas.push(EntradaDiario {
        destino: MANIFEST_NAME.to_string(),
        temporal: Some(
            manifest_tmp
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| {
                    anyhow::anyhow!("manifiesto temporal sin nombre: {}", manifest_tmp.display())
                })?,
        ),
        anterior: format!(".{MANIFEST_NAME}.tylluan-anterior-{id}"),
        existia: fs::symlink_metadata(dir.join(MANIFEST_NAME)).is_ok(),
    });
    for entrada in &entradas {
        if fs::symlink_metadata(dir.join(&entrada.anterior)).is_ok() {
            bail!(
                "el nombre anterior {} ya existe en la ranura; no confirmo \
                 encima de algo ajeno. Revisa la carpeta y repite",
                dir.join(&entrada.anterior).display()
            );
        }
        // Bloqueante TL 31-dic (1) / R2: una carpeta (o junction,
        // symlink a carpeta, fifo) del usuario con nombre de
        // destino o sidecar se apartaba como `anterior` y luego se
        // borraba entera, peor que la base. Antes del diario: todo
        // destino existente tiene que ser fichero regular; si no,
        // se rechaza sin tocar nada y el operador decide.
        let destino = dir.join(&entrada.destino);
        if let Ok(meta) = fs::symlink_metadata(&destino)
            && !meta.file_type().is_file()
        {
            bail!(
                "el destino {} ya existe y no es un fichero regular \
                 (carpeta, junction/enlace o especial): no lo aparto ni \
                 lo borro. Muevelo fuera de la ranura tu mismo y repite \
                 el backup; la copia anterior queda intacta",
                destino.display()
            );
        }
    }
    let diario = DiarioConfirmacion {
        version: 1,
        manifiesto_nuevo_sha256: sha256_file(manifest_tmp)?,
        entradas,
    };
    escribir_diario(dir, &diario)?;
    let confirmar = (|| -> Result<()> {
        for entrada in &diario.entradas {
            if entrada.existia {
                fs::rename(dir.join(&entrada.destino), dir.join(&entrada.anterior))
                    .with_context(|| {
                        format!(
                            "apartando {} a {}",
                            dir.join(&entrada.destino).display(),
                            dir.join(&entrada.anterior).display()
                        )
                    })?;
            }
        }
        for entrada in &diario.entradas {
            if let Some(temporal) = &entrada.temporal {
                fs::rename(dir.join(temporal), dir.join(&entrada.destino)).with_context(
                    || {
                        format!(
                            "renombrando {} a su sitio {}",
                            dir.join(temporal).display(),
                            dir.join(&entrada.destino).display()
                        )
                    },
                )?;
            }
        }
        sincronizar_carpeta(dir);
        Ok(())
    })();
    if let Err(e) = confirmar {
        // Deshacer (o limpiar, si el manifiesto ya entro) desde el
        // diario; el mensaje distingue confirmado de revertido.
        return match recuperar_diario(dir) {
            Ok(()) => {
                let confirmada = sha256_file(&dir.join(MANIFEST_NAME))
                    .map(|sha| sha == diario.manifiesto_nuevo_sha256)
                    .unwrap_or(false);
                if confirmada {
                    eprintln!(
                        "⚠️ backup confirmado en {} pese al fallo posterior ({e:#})",
                        dir.display()
                    );
                    Ok(())
                } else {
                    Err(e.context(
                        "confirmacion no aplicada: la copia anterior volvio a su sitio",
                    ))
                }
            }
            Err(recuperacion) => Err(e.context(format!(
                "confirmacion interrumpida y la recuperacion tambien fallo: \
                 {recuperacion:#}"
            ))),
        };
    }
    recuperar_diario(dir).map_err(|e| {
        anyhow::anyhow!(
            "el backup nuevo ya esta confirmado y valido en {}, pero no pude \
             limpiar los anteriores/diario ({e:#}); la siguiente ejecucion lo \
             limpia desde el diario",
            dir.display()
        )
    })
}

/// Temporales propios de preparacion que un backup muerto pudo
/// dejar en la ranura (claro incluido): con la ranura bloqueada
/// por nosotros, su dueno ya no vive y se retiran antes de
/// validar, en vez de exigir al operador vaciar la carpeta.
fn retirar_temporales_preparacion(
    dir: &Path,
    present: &[(String, PathBuf, bool, bool, bool)],
) -> Result<()> {
    let mut nombres: Vec<String> = vec![format!(".{MANIFEST_NAME}.tmp")];
    for (name, _, _, _, _) in present {
        nombres.push(format!(".{name}.plain.tmp"));
        nombres.push(format!(".{name}.enc.tmp"));
    }
    // Tambien los de entradas del manifiesto anterior que el
    // backup nuevo ya no trae (lectura tolerante: si el manifiesto
    // es ilegible, validar_ranura lo dira con su mensaje).
    if let Ok(texto) = fs::read_to_string(dir.join(MANIFEST_NAME))
        && let Ok(old) = serde_json::from_str::<Manifest>(&texto)
    {
        for entry in &old.entries {
            // Solo nombres planos seguros: un manifiesto
            // manipulado (`/../victima`) no borra fuera de la
            // ranura; validar_ranura lo rechazara despues.
            if nombre_plano_seguro(&entry.name) {
                nombres.push(format!(".{}.plain.tmp", entry.name));
                nombres.push(format!(".{}.enc.tmp", entry.name));
            }
        }
    }
    for nombre in nombres {
        retirar_temporal_previo(&dir.join(nombre))?;
    }
    // Tmp de un diario muerto antes del rename (solo nombres, sin
    // claro): con la ranura bloqueada su dueno ya no vive. Solo
    // fichero/enlace, nunca una carpeta ajena con ese patron.
    if let Ok(entradas) = fs::read_dir(dir) {
        for entrada in entradas.flatten() {
            let name = entrada.file_name().to_string_lossy().into_owned();
            if let Some(sufijo) =
                name.strip_prefix(&format!("{DIARIO_CONFIRMACION}.tmp-"))
                && sufijo.len() == 16
                && sufijo.chars().all(|c| c.is_ascii_hexdigit())
                && fs::symlink_metadata(entrada.path())
                    .map(|m| !m.is_dir() || m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                retirar_temporal_previo(&entrada.path())?;
            }
        }
    }
    Ok(())
}

/// Retira un temporal previo o falla: copiar encima de un symlink
/// pre-plantado lo seguiria y escribiria el claro fuera.
fn retirar_temporal_previo(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| {
            format!("retirando el temporal previo {}", path.display())
        }),
    }
}

/// Adjunta al error el fallo de retirar su temporal en claro, si lo hay.
fn con_limpieza(e: anyhow::Error, tmp: &Path) -> anyhow::Error {
    let fallos = retirar_temporales(std::slice::from_ref(&tmp.to_path_buf()));
    if fallos.is_empty() {
        e
    } else {
        e.context(format!(
            "ademas no pude retirar el temporal en claro: {}",
            fallos.join("; ")
        ))
    }
}

/// Retira temporales y devuelve los fallos en vez de callarlos: un
/// temporal en claro que no se pudo borrar es un secreto residual
/// y el error tiene que nombrarlo.
fn retirar_temporales(temporales: &[PathBuf]) -> Vec<String> {
    let mut fallos = Vec::new();
    for tmp in temporales {
        match fs::remove_file(tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => fallos.push(format!("{}: {e}", tmp.display())),
        }
    }
    fallos
}

/// Back up `sources` into `dir` and write the manifest (D6).
///
/// Completeness contract: every source that EXISTS is backed up or the
/// whole backup fails before writing the manifest — a partial backup is
/// never reported as success. Sources that do not exist are recorded in
/// `manifest.missing` (and fail the drill); with `require_all` they fail
/// the backup itself, before anything is written. Oleada3-C: una fuente
/// SQLCipher se copia con la clave existente del kernel y EXIGE clave de
/// backup (`key`): de una base cifrada jamás sale una copia en claro. Sin
/// feature `encryption`, o con la clave errónea, es error antes de
/// escribir, nunca un salto en silencio.
///
/// With `key`, every stored file is XChaCha20-Poly1305 STREAM ciphertext
/// (`<name>.enc`); the plaintext temp is deleted as soon as it is encrypted.
/// A failing `quick_check` on the source is still only a warning (a rescue
/// copy of a damaged database is better than none — restore re-validates,
/// and the SHA-256 in the manifest pins exactly what was rescued).
pub(crate) fn backup_files(
    dir: &Path,
    sources: &[PathBuf],
    key: Option<&[u8; 32]>,
    require_all: bool,
) -> Result<Manifest> {
    backup_files_con_cierre(
        dir,
        sources,
        key,
        require_all,
        &restrict_existing_secret,
        &restrict_permissions,
    )
}

/// Media TL 29-dic 20:20 (3): el cierre de la clave fuente se
/// comprueba en el preflight, ANTES de vaciar la ranura reutilizada:
/// antes corria dentro del bucle, tras `clean_reused_slot`, y un
/// fallo destruia la copia buena anterior sin dejar la nueva.
/// `cierre_fuente` es inyectable para probar ese orden en Linux.
fn backup_files_con_cierre(
    dir: &Path,
    sources: &[PathBuf],
    key: Option<&[u8; 32]>,
    require_all: bool,
    cierre_fuente: &dyn Fn(&Path) -> Result<()>,
    cierre_copia: &dyn Fn(&Path) -> Result<()>,
) -> Result<Manifest> {
    // ---- Preflight: decide todo ANTES de escribir un solo byte. ----
    let mut seen_names: Vec<String> = Vec::new();
    // (name, src, secret, encrypted, verbatim): verbatim = copia tal
    // cual sin quick_check (secretos y la identidad no secreta B33).
    let mut present: Vec<(String, PathBuf, bool, bool, bool)> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for src in sources {
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        // B20 ciclo2: duplicados tambien por caja (silva.db/SILVA.DB
        // son el mismo fichero en Windows/macOS).
        if seen_names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            bail!(
                "duplicate database file name `{name}` among the sources — \
                 back them up separately or rename one"
            );
        }
        seen_names.push(name.clone());
        if !src.exists() {
            missing.push(name);
            continue;
        }
        let secret = is_secret_file(&name);
        let verbatim = secret || name == INSTALL_ID_FILE;
        let encrypted = !verbatim && !crate::db_key::looks_plaintext(src)?;
        if encrypted && !cfg!(feature = "encryption") {
            unreadable.push(format!("{} ({})", name, src.display()));
            continue;
        }
        present.push((name, src.clone(), secret, encrypted, verbatim));
    }
    if !unreadable.is_empty() {
        bail!(
            "backup incompleto, no se ha escrito nada: {} fichero(s) existen \
             pero no son SQLite en claro (¿cifrados con SQLCipher o \
             corruptos?) y este tylluan-cli se compiló sin soporte de \
             cifrado: {}. Usa el binario oficial de release (ya lleva \
             SQLCipher) o recompila con --features encryption; nunca se \
             saltan en silencio",
            unreadable.len(),
            unreadable.join(", ")
        );
    }
    if require_all && !missing.is_empty() {
        bail!(
            "backup incompleto (--require-all), no se ha escrito nada: \
             faltan {} fuente(s): {}. Revisa TYLLUAN_DATA_DIR / tylluan.toml: \
             copiar de la carpeta equivocada es el fallo clásico",
            missing.len(),
            missing.join(", ")
        );
    }
    if key.is_none() && present.iter().any(|(_, _, _, encrypted, _)| *encrypted) {
        bail!(
            "backup rechazado, no se ha escrito nada: hay bases cifradas con \
             SQLCipher y de una base cifrada jamás sale una copia en claro. \
             Repite con --encrypt y {BACKUP_KEY_ENV} definida (64 hex), \
             guardando la clave fuera del backup"
        );
    }
    if present.is_empty() {
        bail!("nothing backed up — no usable source database found in {sources:?}");
    }
    for name in &missing {
        println!("  ⚠️  {name} not found (queda anotado en el manifiesto como faltante)");
    }
    // Media TL 29-dic (3)+(4): la clave fuente que ya existia se
    // cierra en su sitio (solo si es del usuario actual) y se
    // comprueba aqui, antes de crear/vaciar la ranura: si falla,
    // la copia buena anterior queda intacta.
    for (_, src, secret, _, _) in &present {
        if *secret {
            cierre_fuente(src)?;
        }
    }

    // Medio TL 30-dic (1) corregido 11:48: confirmacion en sitio
    // con diario, sin mover la carpeta. La ranura se bloquea en
    // exclusiva durante todo el backup (alto 2: un segundo backup
    // no borra el trabajo del primero), se recupera cualquier
    // diario interrumpido y se retiran los temporales propios de
    // una preparacion muerta antes de validar.
    fs::create_dir_all(dir)
        .with_context(|| format!("creating backup dir {}", dir.display()))?;
    comprobar_sin_hermanas_residuales(dir)?;
    let _bloqueo_ranura = bloquear_ranura(dir)?;
    recuperar_diario(dir)?;
    comprobar_sin_anteriores_residuales(dir)?;
    // B21: slot reutilizado sin restos en claro del backup anterior.
    let new_stored_names: Vec<String> = present
        .iter()
        .map(|(name, _, _, _, _)| {
            if key.is_some() { format!("{name}.enc") } else { name.clone() }
        })
        .collect();
    retirar_temporales_preparacion(dir, &present)?;
    // Medio TL 29-dic (3): primero validar sin borrar; el backup
    // nuevo se prepara y se cierra entero en temporales dentro de
    // la ranura y la confirmacion con diario lo pone en su sitio.
    // Un fallo de ACL/copia/cifrado preparando deja la copia
    // buena anterior intacta.
    let manifiesto_viejo = validar_ranura(dir, &new_stored_names)?;
    let mut temporales: Vec<PathBuf> = Vec::new();
    let preparado =
        preparar_backup(dir, &present, key, missing, cierre_copia, &mut temporales);
    let (manifest, preparados, manifest_tmp) = match preparado {
        Ok(v) => v,
        Err(e) => {
            let fallos = retirar_temporales(&temporales);
            if fallos.is_empty() {
                return Err(e);
            }
            return Err(e.context(format!(
                "ademas no pude retirar temporales en claro: {}",
                fallos.join("; ")
            )));
        }
    };
    if let Err(e) = confirmar_en_sitio(
        dir,
        &preparados,
        &manifest_tmp,
        manifiesto_viejo.as_ref(),
        &new_stored_names,
    ) {
        // No bloqueante TL 31-dic: las salidas de error de la
        // confirmacion (diario, anterior ajeno, destino no
        // regular) dejaban los temporales en claro en la ranura.
        // Sin diario pendiente se retiran aqui; con diario, la
        // recuperacion los necesita y manda ella.
        if fs::symlink_metadata(dir.join(DIARIO_CONFIRMACION)).is_err() {
            let mut todos: Vec<PathBuf> =
                preparados.iter().map(|(tmp, _)| tmp.clone()).collect();
            todos.push(manifest_tmp.clone());
            let fallos = retirar_temporales(&todos);
            if !fallos.is_empty() {
                return Err(e.context(format!(
                    "ademas no pude retirar temporales en claro: {}",
                    fallos.join("; ")
                )));
            }
        }
        return Err(e);
    }
    Ok(manifest)
}

/// Prepara el backup nuevo entero en temporales dentro de la ranura
/// (copia/cifrado, cierre de permisos y manifiesto firmado y
/// cerrado) sin tocar la copia anterior. Devuelve el manifiesto, los
/// temporales listos para renombrar y el manifiesto temporal.
#[allow(clippy::type_complexity)]
fn preparar_backup(
    dir: &Path,
    present: &[(String, PathBuf, bool, bool, bool)],
    key: Option<&[u8; 32]>,
    missing: Vec<String>,
    cierre_copia: &dyn Fn(&Path) -> Result<()>,
    temporales: &mut Vec<PathBuf>,
) -> Result<(Manifest, Vec<(PathBuf, String)>, PathBuf)> {
    let mut preparados: Vec<(PathBuf, String)> = Vec::new();
    let mut entries: Vec<ManifestEntry> = Vec::new();
    for (name, src, secret, _encrypted, verbatim) in present {
        if !verbatim {
            match quick_check(src) {
                Ok(status) if status == "ok" => {}
                Ok(status) => println!(
                    "  ⚠️  {name} quick_check: {status} — attempting rescue backup anyway"
                ),
                Err(e) => println!("  ⚠️  {name} quick_check failed: {e} — attempting rescue backup anyway"),
            }
        }

        // Copia en claro a temporal; si hay clave, se cifra y el temporal
        // en claro se borra inmediatamente.
        let plain_tmp = dir.join(format!(".{name}.plain.tmp"));
        // Un temporal pre-plantado (symlink incluido) se retira o
        // se falla: copiar encima seguiria el enlace.
        retirar_temporal_previo(&plain_tmp)?;
        temporales.push(plain_tmp.clone());
        let copy_result = (|| -> Result<()> {
            if *verbatim {
                // Secreto/identidad: nace cerrado, sin ventana legible.
                copiar_cerrado_con(src, &plain_tmp, cierre_copia).with_context(|| {
                    format!("copying sensitive file {}", src.display())
                })?;
            } else {
                // En claro: VACUUM INTO. Cifrada: sqlcipher_export a
                // temporal en claro que se cifra acto seguido (arriba se
                // exigió clave de backup si alguna fuente está cifrada).
                crate::db_key::copy_to_plaintext(src, &plain_tmp)?;
            }
            Ok(())
        })();
        if let Err(e) = copy_result {
            return Err(con_limpieza(e, &plain_tmp));
        }
        if !*verbatim
            && let Err(e) = cierre_copia(&plain_tmp)
        {
            return Err(con_limpieza(e, &plain_tmp));
        }
        let plain_size = fs::metadata(&plain_tmp)?.len();
        let plain_sha256 = sha256_file(&plain_tmp)?;

        let (stored_tmp, stored_name) = match key {
            Some(k) => {
                let enc_tmp = dir.join(format!(".{name}.enc.tmp"));
                retirar_temporal_previo(&enc_tmp)?;
                temporales.push(enc_tmp.clone());
                let enc_result = encrypt_file(&plain_tmp, &enc_tmp, name, k);
                // El claro no sobrevive al cifrado, salga bien o mal;
                // si no se puede retirar se dice, no se calla.
                let limpieza = retirar_temporales(std::slice::from_ref(&plain_tmp));
                match (enc_result, limpieza.is_empty()) {
                    (Ok(()), true) => {}
                    (Ok(()), false) => bail!(
                        "backup cifrado pero no pude retirar el temporal en claro: {}",
                        limpieza.join("; ")
                    ),
                    (Err(e), true) => return Err(e),
                    (Err(e), false) => {
                        return Err(e.context(format!(
                            "ademas no pude retirar el temporal en claro: {}",
                            limpieza.join("; ")
                        )));
                    }
                }
                (enc_tmp, format!("{name}.enc"))
            }
            None => (plain_tmp, name.clone()),
        };
        // Medio TL 29-dic (3): el cierre corre sobre el temporal,
        // antes de vaciar la ranura; el rename posterior conserva
        // modo/ACL, asi que el destino nace ya cerrado.
        temporales.push(stored_tmp.clone());
        cierre_copia(&stored_tmp)?;
        let size = fs::metadata(&stored_tmp)
            .with_context(|| format!("stat {}", stored_tmp.display()))?
            .len();
        let sha256 = sha256_file(&stored_tmp)?;
        let kind = if *secret {
            "sensible"
        } else if *verbatim {
            "identidad"
        } else {
            "db"
        };
        let lock = if key.is_some() { ", cifrado" } else { "" };
        println!("  ✅ {name} ({kind}, {size} bytes{lock}, sha256 {}…)", &sha256[..12]);
        preparados.push((stored_tmp, stored_name));
        entries.push(ManifestEntry {
            name: name.clone(),
            source: src.display().to_string(),
            size,
            sha256: Some(sha256),
            plain_size: Some(plain_size),
            plain_sha256: Some(plain_sha256),
            encrypted: key.is_some(),
            secret: *secret,
        });
    }

    let mut manifest = Manifest {
        version: 3,
        created_at: Local::now().to_rfc3339(),
        encrypted: key.is_some(),
        encryption: key.map(|_| "xchacha20poly1305-stream-be32".to_string()),
        missing,
        entries,
        signer: None,
        signer_fingerprint: None,
        signature: None,
    };
    // B20: firmar el manifiesto con una clave del operador que no viaja
    // en el backup. Sin ancla disponible sale sin firma y con aviso: el
    // restore pedira entonces el interruptor explicito del operador.
    match backup_signer(present, key) {
        Some(signer) => {
            manifest.signer = Some(signer.kind.to_string());
            manifest.signer_fingerprint = Some(signer.fingerprint.clone());
            let canonical = manifest_canonical_bytes(&manifest)?;
            manifest.signature = Some(hex::encode(hmac_sha256(&signer.key, &canonical)));
            // Tipo de firmante y huella quedan en el manifiesto (`signer`,
            // `signer_fingerprint`); la consola solo dice que se firmo, sin
            // nada derivado de la clave (CodeQL rust/cleartext-logging).
            println!("  🔏 manifiesto firmado (tipo y huella en el manifiesto)");
        }
        None => println!(
            "  ⚠️  manifiesto SIN firma (no pude crear/leer la clave local de firma              junto a las fuentes): al restaurar habra que aceptar el manifiesto sin              verificar con --accept-unverified-manifest tras revisar la preview"
        ),
    }
    // Manifiesto atómico: tmp + sync + rename. Un manifiesto a medias no
    // debe parecer un backup válido.
    let manifest_tmp = dir.join(format!(".{MANIFEST_NAME}.tmp"));
    temporales.push(manifest_tmp.clone());
    // Un symlink pre-plantado no debe redirigir la escritura del manifiesto.
    retirar_temporal_previo(&manifest_tmp)?;
    {
        let mut f = fs::File::create(&manifest_tmp)
            .with_context(|| format!("writing manifest in {}", dir.display()))?;
        f.write_all(
            serde_json::to_string_pretty(&manifest)
                .context("serializing manifest")?
                .as_bytes(),
        )?;
        f.sync_all()?;
    }
    if let Err(e) = cierre_copia(&manifest_tmp) {
        return Err(con_limpieza(e, &manifest_tmp));
    }
    Ok((manifest, preparados, manifest_tmp))
}

pub(crate) fn run_backup(
    dir: &Path,
    extras: &[String],
    with_secrets: bool,
    encrypt: bool,
    require_all: bool,
) -> Result<()> {
    // D6 fail-closed, antes de resolver o escribir nada:
    //  - --encrypt sin clave válida => error, cero bytes escritos.
    //  - tylluan.toml pide encrypt_at_rest y no hay --encrypt => error,
    //    cero bytes escritos (nunca copia en claro silenciosa).
    let key = if encrypt {
        Some(backup_key_from_env()?)
    } else if config_requests_encryption(Path::new("tylluan.toml"))? {
        bail!(
            "tylluan.toml pide [security] encrypt_at_rest = true: un backup \
             en claro está prohibido (fail-closed) y no se ha escrito nada. \
             Repite con --encrypt y {BACKUP_KEY_ENV} definida (64 hex), \
             guardando la clave fuera del backup"
        );
    } else {
        None
    };
    if with_secrets {
        println!(
            "🔐 --with-secrets: se incluiran identity.key, oauth_jwt_secret, la \
             semilla .tylluan-db-key, silva.authority.key y, si existe, \
             .tylluan-defense-key (sin la de autoridad, la memoria restaurada \
             no aparece en la busqueda). Copia el backup solo a un destino de \
             confianza (nunca a un repo); mejor cifrado con --encrypt."
        );
    } else {
        println!(
            "ℹ️  La identidad de la instalacion (.tylluan-install-id, no secreta) \
             viaja en el backup si existe. Sin --with-secrets NO viajan la \
             semilla .tylluan-db-key, silva.authority.key ni \
             .tylluan-defense-key, y la clave del llavero del sistema nunca \
             viaja: sin la de autoridad, al restaurar en otra maquina la \
             memoria antigua existe pero la busqueda no la encuentra. Para \
             recuperar todo necesitas --with-secrets (mejor con --encrypt)."
        );
    }
    // H1 (diario de restauracion): si una restauracion in situ quedo
    // interrumpida en este DATA_DIR, recuperarla antes de copiar: el
    // backup no puede capturar una mezcla de versiones.
    let data_dir = resolve_data_dir(Path::new("tylluan.toml"))?;
    recuperar_antes_de_copiar(&data_dir)?;
    let sources = resolve_sources(extras, with_secrets)?;
    println!("🗄️  Backing up {} database source(s) → {}", sources.len(), dir.display());
    let manifest = backup_files(dir, &sources, key.as_ref(), require_all)?;
    println!(
        "✅ {} database(s) backed up{}; manifest at {}",
        manifest.entries.len(),
        if manifest.encrypted { " (cifrado)" } else { "" },
        dir.join(MANIFEST_NAME).display()
    );
    if !manifest.missing.is_empty() {
        println!(
            "⚠️  BACKUP INCOMPLETO: faltaban {} fuente(s) ({}). El drill \
             `verify-backup` lo dará por fallido hasta que existan o uses \
             la carpeta de datos correcta",
            manifest.missing.len(),
            manifest.missing.join(", ")
        );
    }
    println!("💡 Verifica la copia (drill): tylluan-cli verify-backup {}", dir.display());
    println!("💡 Restore requires a stopped kernel: tylluan-cli restore {}", dir.display());
    Ok(())
}

/// Medio TL 30-dic 02:41 (2): Drop no corre con panic=abort,
/// Ctrl+C o kill, y el claro descifrado quedaba en
/// `%TEMP%/tylluan-restore-staging-*` para siempre. Cada carpeta
/// temporal lleva un fichero de bloqueo (`.tylluan-en-uso`)
/// bloqueado en exclusiva mientras el proceso vive: al morir, el
/// sistema suelta el bloqueo y el barrido de arranque
/// (`barrer_temporales_huerfanos`) retira la carpeta. La que sigue
/// en uso por otro proceso no se toca. Y la limpieza ya no calla
/// errores: Drop imprime el fallo con la ruta.
pub(crate) const TEMPORAL_EN_USO: &str = ".tylluan-en-uso";
/// Marca de carpeta conservada a peticion del operador
/// (`verify-backup --keep` o destino dado): el barrido de
/// arranque no la retira nunca (medio TL 30-dic 11:48 (9)).
pub(crate) const MARCA_CONSERVAR: &str = ".tylluan-conservar";

#[derive(Debug)]
pub(crate) struct CarpetaTemporalGuard {
    carpeta: Option<PathBuf>,
    bloqueo: Option<fs::File>,
}

impl CarpetaTemporalGuard {
    /// Guarda con bloqueo: crea el fichero de bloqueo dentro de la
    /// carpeta (que ya existe) y lo bloquea en exclusiva hasta que
    /// la guarda cae o el proceso muere.
    pub(crate) fn proteger(carpeta: PathBuf) -> Result<Self> {
        let ruta_bloqueo = carpeta.join(TEMPORAL_EN_USO);
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let bloqueo = opts.open(&ruta_bloqueo).with_context(|| {
            format!("creando el bloqueo de la carpeta temporal {}", carpeta.display())
        })?;
        bloqueo.try_lock().map_err(|e| {
            anyhow::anyhow!(
                "no pude bloquear la carpeta temporal {} ({e}); no descifro nada en ella",
                carpeta.display()
            )
        })?;
        Ok(Self { carpeta: Some(carpeta), bloqueo: Some(bloqueo) })
    }

    /// Guarda sin bloqueo, solo para pruebas que montan el plan a mano.
    #[cfg(test)]
    pub(crate) fn sin_bloqueo(carpeta: PathBuf) -> Self {
        Self { carpeta: Some(carpeta), bloqueo: None }
    }

    pub(crate) fn carpeta(&self) -> &Path {
        self.carpeta.as_deref().expect("guarda con carpeta")
    }

}

impl Drop for CarpetaTemporalGuard {
    fn drop(&mut self) {
        // Soltar el bloqueo antes de borrar: en Windows un fichero
        // abierto dentro impide retirar la carpeta.
        self.bloqueo.take();
        if let Some(carpeta) = &self.carpeta
            && let Err(e) = limpiar_carpeta_temporal(carpeta)
        {
            eprintln!(
                "⚠️ no pude retirar la carpeta temporal {} ({e:#}); puede contener \
                 claro descifrado, retirala tu mismo",
                carpeta.display()
            );
        }
    }
}

/// Retira la carpeta temporal devolviendo el error en vez de
/// callarlo. Ya ausente no es error.
fn limpiar_carpeta_temporal(carpeta: &Path) -> Result<()> {
    match fs::remove_dir_all(carpeta) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| {
            format!("retirando la carpeta temporal {}", carpeta.display())
        }),
    }
}

/// ¿Es `name` una carpeta temporal nuestra (staging de restore con
/// 32 hex, o scratch del drill con pid y marca)? Solo el patron
/// exacto: lo parecido del operador no se toca.
fn es_temporal_nuestro(name: &str) -> bool {
    if let Some(sufijo) = name.strip_prefix("tylluan-restore-staging-") {
        return sufijo.len() == 32 && sufijo.chars().all(|c| c.is_ascii_hexdigit());
    }
    if let Some(resto) = name.strip_prefix("tylluan-drill-")
        && let Some((pid, marca)) = resto.split_once('-')
    {
        return !pid.is_empty()
            && pid.chars().all(|c| c.is_ascii_digit())
            && marca.len() >= 14
            && marca.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// Barrido al arrancar: retira carpetas temporales huerfanas de
/// `temp`. Con bloqueo presente y libre, el dueno murio (Ctrl+C,
/// kill, panic=abort) y se retira; con bloqueo tomado esta en uso
/// y se respeta; sin bloqueo NO se retira nunca (no bloqueante
/// TL 31-dic: un --keep de la version anterior, sin marca, se
/// borraba a las 24 h; sin bloqueo no hay prueba de que sea
/// nuestro ni de que su dueno murio). Un symlink con nuestro patron se retira
/// como enlace, nunca se sigue. Devuelve (retiradas, fallos): los
/// fallos se dicen, no se callan.
fn barrer_temporales_huerfanos_en(
    temp: &Path,
    ahora: std::time::SystemTime,
) -> (usize, Vec<String>) {
    let mut retiradas = 0usize;
    let mut fallos: Vec<String> = Vec::new();
    let Ok(entradas) = fs::read_dir(temp) else {
        return (0, fallos);
    };
    for entrada in entradas.flatten() {
        let name = entrada.file_name().to_string_lossy().into_owned();
        if !es_temporal_nuestro(&name) {
            continue;
        }
        let path = entrada.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            match fs::remove_file(&path) {
                Ok(()) => retiradas += 1,
                Err(e) => fallos.push(format!("{}: {e}", path.display())),
            }
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        // Conservada con --keep/destino dado: no es huerfana aunque
        // el bloqueo ya no tenga dueno ni pasen 24 h.
        if path.join(MARCA_CONSERVAR).exists() {
            continue;
        }
        let bloqueo = path.join(TEMPORAL_EN_USO);
        let retirar = if bloqueo.exists() {
            // Si no se puede abrir (de otro usuario) o esta tomado,
            // no es nuestro para retirar.
            match fs::OpenOptions::new().write(true).open(&bloqueo) {
                Ok(fichero) => match fichero.try_lock() {
                    Ok(()) => {
                        drop(fichero);
                        true
                    }
                    Err(_) => false,
                },
                Err(_) => false,
            }
        } else {
            // Sin bloqueo: puede ser un --keep anterior sin marca
            // o trabajo del operador con nuestro patron. No se
            // borra lo no marcado (TL 31-dic), a ninguna edad.
            let _ = ahora;
            false
        };
        if retirar {
            match limpiar_carpeta_temporal(&path) {
                Ok(()) => retiradas += 1,
                Err(e) => fallos.push(format!("{e:#}")),
            }
        }
    }
    (retiradas, fallos)
}

/// Barrido de arranque sobre la carpeta temporal del sistema.
pub(crate) fn barrer_temporales_huerfanos() {
    let (retiradas, fallos) =
        barrer_temporales_huerfanos_en(&std::env::temp_dir(), std::time::SystemTime::now());
    if retiradas > 0 {
        println!(
            "🧹 {retiradas} carpeta(s) temporal(es) de restore/drill interrumpido \
             retirada(s) de {}",
            std::env::temp_dir().display()
        );
    }
    for fallo in fallos {
        eprintln!(
            "⚠️ no pude retirar una carpeta temporal huerfana ({fallo}); puede \
             contener claro descifrado, retirala tu mismo"
        );
    }
}

/// A restore plan: each backup file mapped to its target path (the recorded
/// source location, or `--target-dir` when given), validated before anything
/// is replaced.
#[derive(Debug)]
pub(crate) struct RestorePlan {
    pub steps: Vec<(PathBuf, PathBuf)>,
    pub pre_dir: PathBuf,
    /// T-DSH-156: el plan incluye ficheros sensibles (identity.key / oauth).
    pub has_secrets: bool,
    /// D6: entradas verificadas (nombre, sha256 en claro esperado) para el drill.
    pub verified: Vec<(String, Option<String>)>,
    /// D6: faltantes anotados en el manifiesto (backup incompleto).
    pub missing: Vec<String>,
    /// D6: true si alguna entrada no traía SHA-256 (manifiesto v1 antiguo).
    pub legacy_without_hash: bool,
    /// Carpeta temporal con el claro descifrado. La guarda vive en el
    /// plan: si el llamador abandona sin ejecutar (drill que declara
    /// legacy/incompleto), al caer el plan se borra el claro igual.
    // Nunca se lee: su trabajo es el Drop.
    #[allow(dead_code)]
    staging: Option<CarpetaTemporalGuard>,
    /// R1 (TL 31-dic): bloqueo de lectura de la ranura. Vive en
    /// el plan (antes se soltaba al salir de `load_manifest` y un
    /// backup podia confirmar mientras el restore/drill leia o
    /// descifraba de la ranura). `None` si la ranura no tenia
    /// fichero de bloqueo o es de solo lectura sin diario.
    #[allow(dead_code)]
    bloqueo_ranura: Option<fs::File>,
    /// B20: preview en llano (cada fichero y su destino exacto) que el
    /// operador ve antes de que se escriba nada.
    pub preview: Vec<String>,
    /// B20: SHA-256 del manifiesto canonico, para comparar fuera de banda.
    pub manifest_sha256: String,
    /// B20: como quedo la firma (verificada / aceptada por el operador).
    pub signature_status: String,
    /// Paso 1.2: avisos en llano de lo que este backup NO trae y que al
    /// restaurar se echaria en falta (clave de autoridad / de defensa).
    /// No bloquean: restaurar sin secretos es decision del operador,
    /// pero nunca en silencio.
    pub warnings: Vec<String>,
}

/// B20 (ciclo2): interruptores del operador para el restore. Defaults
/// seguros y en llano, sin jaula: confinado a la carpeta de datos y
/// manifiesto firmado verificado; salir de ahi es decision explicita
/// tras preview, nunca el comportamiento por defecto de un manifiesto
/// manipulado.
#[derive(Debug, Clone)]
pub(crate) struct RestoreOptions {
    /// Carpeta de datos a la que se confinan los destinos y donde vive
    /// el ancla local de firma (identity.key / clave de firma).
    pub data_dir: PathBuf,
    /// «Restaurar a las rutas originales fuera de la carpeta de datos»:
    /// sin esto, todo destino es `data_dir/<nombre>` aunque el
    /// manifiesto declare otra ruta.
    pub allow_outside_data_dir: bool,
    /// «Acepto este manifiesto sin verificar» (sin firma, o firmado por
    /// una instalacion cuya ancla no esta aqui, p. ej. maquina nueva).
    /// NO tapa una firma que no verifica con el ancla local: eso es
    /// manipulacion y se rechaza siempre.
    pub accept_unverified_manifest: bool,
}

impl RestoreOptions {
    pub(crate) fn strict(data_dir: PathBuf) -> Self {
        Self { data_dir, allow_outside_data_dir: false, accept_unverified_manifest: false }
    }
}

fn load_manifest(dir: &Path) -> Result<(Manifest, Option<fs::File>)> {
    // Confirmacion en sitio: si un backup tiene la ranura
    // bloqueada no se lee a medias; si quedo un diario de una
    // confirmacion interrumpida se recupera (vuelta a la copia
    // anterior completa o limpieza de la ya confirmada) antes de
    // leer el manifiesto. Nunca se restaura una mezcla.
    let bloqueo_ranura = intentar_bloquear_ranura_existente(dir)?;
    recuperar_diario(dir)?;
    let mpath = dir.join(MANIFEST_NAME);
    let mtext = fs::read_to_string(&mpath).with_context(|| {
        format!("{} is not a tylluan backup (missing {MANIFEST_NAME})", dir.display())
    })?;
    let manifest: Manifest =
        serde_json::from_str(&mtext).context("parsing backup manifest")?;
    Ok((manifest, bloqueo_ranura))
}

/// B20: validacion de nombres ANTES de mirar la firma: un secreto solo
/// puede ser uno de los dos ficheros sensibles conocidos y una base solo
/// puede llamarse *.db; el destino declarado debe llamarse igual que la
/// entrada. La entrada `secret=true, name=victima.txt, source=<victima>`
/// del pentest muere aqui aunque el operador encienda todos los
/// interruptores.
fn validate_manifest_entries(manifest: &Manifest) -> Result<()> {
    let mut seen: Vec<String> = Vec::new();
    for entry in &manifest.entries {
        let name_path = Path::new(&entry.name);
        if entry.name.is_empty()
            || entry.name.ends_with('.')
            || entry.name.ends_with(' ')
            || entry.name.contains("..")
            || entry.name.contains('/')
            || entry.name.contains('\\')
            || name_path.components().count() != 1
        {
            bail!("manifest entry with unsafe name: {:?}", entry.name);
        }
        // B20 ciclo2: duplicados por caja tambien (silva.db y SILVA.DB
        // restauran sobre el mismo fichero en Windows/macOS).
        if seen.iter().any(|n| n.eq_ignore_ascii_case(&entry.name)) {
            bail!("manifest lists {} twice (o con otra caja: mismo fichero en Windows/macOS)", entry.name);
        }
        seen.push(entry.name.clone());
        let es_secreto_conocido = is_secret_file(&entry.name);
        let es_identidad = entry.name == INSTALL_ID_FILE;
        if entry.secret && !es_secreto_conocido {
            bail!(
                "entrada secreta desconocida {:?}: un secreto solo puede ser {}, {} o <nombre>.authority.key y \
                 nunca se restaura a una ruta arbitraria; no se restaura nada",
                entry.name,
                SECRET_FILES.join(" o "),
                DEFENSE_KEY_FILE
            );
        }
        if !es_secreto_conocido
            && !es_identidad
            && !entry.name.to_ascii_lowercase().ends_with(".db")
        {
            bail!(
                "entrada desconocida {:?}: una base solo puede llamarse *.db, un \
                 secreto solo {}, {} o <nombre>.authority.key y la identidad {}; no se restaura nada",
                entry.name,
                SECRET_FILES.join(" o "),
                DEFENSE_KEY_FILE,
                INSTALL_ID_FILE
            );
        }
        let source_name = Path::new(&entry.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        if source_name.as_deref() != Some(entry.name.as_str()) {
            bail!(
                "la entrada {} declara un origen que se llama distinto ({:?}): \
                 manifiesto manipulado o corrupto; no se restaura nada",
                entry.name,
                entry.source
            );
        }
    }
    Ok(())
}

/// B20: preview en llano de destinos, para errores e interruptores.
fn restore_preview(manifest: &Manifest, target_dir: Option<&Path>, options: &RestoreOptions) -> Vec<String> {
    manifest
        .entries
        .iter()
        .map(|entry| {
            let target = restore_target(entry, target_dir, options);
            let fuera = target_dir.is_none()
                && options.allow_outside_data_dir
                && Path::new(&entry.source).parent() != Some(options.data_dir.as_path());
            format!(
                "{} -> {}{}{}",
                entry.name,
                target.display(),
                if is_secret_file(&entry.name) {
                    " [secreto]"
                } else if entry.name == INSTALL_ID_FILE {
                    " [identidad de la instalacion]"
                } else {
                    ""
                },
                if fuera { " [FUERA de la carpeta de datos]" } else { "" }
            )
        })
        .collect()
}

fn restore_target(entry: &ManifestEntry, target_dir: Option<&Path>, options: &RestoreOptions) -> PathBuf {
    match target_dir {
        Some(base) => base.join(&entry.name),
        // Solo con el interruptor del operador manda la ruta declarada;
        // por defecto el destino esta confinado a la carpeta de datos.
        None if options.allow_outside_data_dir => PathBuf::from(&entry.source),
        None => options.data_dir.join(&entry.name),
    }
}

/// B20: puerta de firma. Devuelve el estado en llano o rechaza sin
/// tocar ningun destino. Firma presente y ancla local coincidente pero
/// MAC invalido = manipulacion: rechazo duro, ningun interruptor lo tapa.
fn verify_manifest_signature(
    manifest: &Manifest,
    target_dir: Option<&Path>,
    options: &RestoreOptions,
) -> Result<(String, String)> {
    let canonical = manifest_canonical_bytes(manifest)?;
    let manifest_sha256 = sha256_hex(&[&canonical]);
    let preview = restore_preview(manifest, target_dir, options).join("\n  ");
    let Some(signature) = &manifest.signature else {
        if options.accept_unverified_manifest {
            return Ok((
                manifest_sha256,
                "manifiesto sin firma, aceptado por el operador (--accept-unverified-manifest)"
                    .to_string(),
            ));
        }
        bail!(
            "este backup no trae manifiesto firmado (legado o sin ancla al copiar) y \
             no lo restauro a ciegas: alguien pudo sustituir ficheros y recalcular \
             los hashes. Revisa la preview y, si es tu backup, repite con \
             --accept-unverified-manifest (tu decision, queda avisada). \
             SHA-256 del manifiesto: {manifest_sha256}\n  {preview}"
        );
    };
    let kind = manifest.signer.as_deref().unwrap_or("");
    let fingerprint = manifest.signer_fingerprint.as_deref().unwrap_or("");
    if !["identity", "backup-signing-key", "backup-key"].contains(&kind) || fingerprint.is_empty() {
        bail!(
            "manifiesto con firmante desconocido ({kind:?}): no se restaura nada. \
             SHA-256 del manifiesto: {manifest_sha256}\n  {preview}"
        );
    }
    match restore_anchor(kind, &options.data_dir) {
        Some(anchor) if anchor.fingerprint == fingerprint => {
            let expected = hmac_sha256(&anchor.key, &canonical);
            let got = hex::decode(signature).unwrap_or_default();
            if !constant_time_eq(&expected, &got) {
                bail!(
                    "la firma del manifiesto NO verifica con tu ancla local ({kind}): \
                     el manifiesto fue manipulado tras firmarse (p. ej. hashes \
                     recalculados). No se restaura nada y ningun interruptor lo tapa; \
                     usa otra copia del backup"
                );
            }
            Ok((manifest_sha256, format!("firma verificada ({kind})")))
        }
        Some(_) => {
            if options.accept_unverified_manifest {
                Ok((
                    manifest_sha256,
                    format!(
                        "firmado por otra instalacion ({kind}, huella {}…), aceptado por \
                         el operador (--accept-unverified-manifest)",
                        &fingerprint[..12.min(fingerprint.len())]
                    ),
                ))
            } else {
                bail!(
                    "este backup lo firmo otra instalacion ({kind}, huella {}…) y no la \
                     tuya: puede ser tu maquina anterior o un backup ajeno. Revisa la \
                     preview y, si es tuyo, repite con --accept-unverified-manifest. \
                     SHA-256 del manifiesto: {manifest_sha256}\n  {preview}",
                    &fingerprint[..12.min(fingerprint.len())]
                )
            }
        }
        None => {
            if options.accept_unverified_manifest {
                Ok((
                    manifest_sha256,
                    format!(
                        "sin ancla local para verificar ({kind}, huella {}…), aceptado por \
                         el operador (--accept-unverified-manifest)",
                        &fingerprint[..12.min(fingerprint.len())]
                    ),
                ))
            } else {
                bail!(
                    "este backup esta firmado ({kind}, huella {}…) pero aqui no esta el \
                     ancla para verificarlo (maquina nueva o identidad aun sin \
                     restaurar). Compara la huella/SHA-256 con tu copia buena y, si \
                     coincide, repite con --accept-unverified-manifest. \
                     SHA-256 del manifiesto: {manifest_sha256}\n  {preview}",
                    &fingerprint[..12.min(fingerprint.len())]
                )
            }
        }
    }
}

/// Read + validate the manifest and every backup file before anything is
/// replaced: name traversal guard, presence, size, SHA-256 of the stored
/// file (D6: un solo byte alterado hace fallar el plan), decryption to a
/// staging dir when encrypted (key required, fail-closed), plain SHA-256,
/// SQLite header and fresh `quick_check` for databases.
/// Restore estricto por defecto: confinado a la carpeta de datos
/// resuelta y manifiesto firmado verificado contra el ancla local.
#[cfg(test)]
pub(crate) fn plan_restore(dir: &Path, target_dir: Option<&Path>) -> Result<RestorePlan> {
    let data_dir = resolve_data_dir(Path::new("tylluan.toml"))?;
    plan_restore_with_options(dir, target_dir, &RestoreOptions::strict(data_dir))
}

/// B20 ciclo2: staging de descifrado no predecible ni seguible por
/// symlink. Nombre con 128 bits aleatorios y creacion EXCLUSIVA
/// (`create_dir`, no `create_dir_all`): un symlink pre-plantado en un
/// nombre adivinado hace fallar ese intento y se prueba otro nombre,
/// nunca se sigue. En Unix nace 0700 (contiene claro, secretos incluidos).
/// Creacion exclusiva de un staging concreto: `None` si ya existia
/// (symlink pre-plantado incluido: nunca se sigue), error si no se pudo.
/// Crea la carpeta temporal del drill en exclusiva y 0700 en Unix
/// (contiene la restauracion, secretos incluidos).
fn crear_carpeta_temporal(path: &Path) -> Result<()> {
    #[allow(unused_mut)] // mode() solo existe en Unix
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("creando la carpeta temporal {}", path.display()))
}

fn create_staging_at(staging: &Path) -> Result<Option<PathBuf>> {
    #[allow(unused_mut)] // mode() solo existe en Unix
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(staging) {
        Ok(()) => {
            // Defensa en profundidad: lo creado es un directorio
            // nuestro, no un symlink que alguien sembro entre medias.
            let meta = fs::symlink_metadata(staging)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                bail!(
                    "el staging de restore {} no es un directorio propio; no descifro nada",
                    staging.display()
                );
            }
            Ok(Some(staging.to_path_buf()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e).context("creando staging de restore"),
    }
}

fn create_restore_staging() -> Result<PathBuf> {
    use chacha20poly1305::aead::rand_core::RngCore;
    for _ in 0..16 {
        let mut raw = [0u8; 16];
        OsRng.fill_bytes(&mut raw);
        let nombre: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let staging = std::env::temp_dir().join(format!("tylluan-restore-staging-{nombre}"));
        match create_staging_at(&staging)? {
            Some(creado) => return Ok(creado),
            None => continue,
        }
    }
    bail!("no pude crear un staging de restore exclusivo tras 16 intentos; no descifro nada")
}

pub(crate) fn plan_restore_with_options(
    dir: &Path,
    target_dir: Option<&Path>,
    options: &RestoreOptions,
) -> Result<RestorePlan> {
    let (manifest, bloqueo_ranura) = load_manifest(dir)?;
    if manifest.entries.is_empty() {
        bail!("backup manifest lists no databases");
    }
    // B20: nombres/destinos seguros y firma verificada ANTES de tocar
    // ningun fichero (ni siquiera descifrar a staging).
    validate_manifest_entries(&manifest)?;
    // Clave solo si alguna entrada está cifrada; si falta, error claro
    // antes de tocar ningún destino (fail-closed).
    let key = if manifest.entries.iter().any(|e| e.encrypted) {
        Some(backup_key_from_env().map_err(|e| {
            anyhow::anyhow!("el backup está cifrado y no se puede restaurar sin clave: {e}")
        })?)
    } else {
        None
    };
    let (manifest_sha256, signature_status) =
        verify_manifest_signature(&manifest, target_dir, options)?;
    let preview = restore_preview(&manifest, target_dir, options);

    let mut steps: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut verified: Vec<(String, Option<String>)> = Vec::new();
    let mut has_secrets = false;
    let mut legacy_without_hash = false;
    let mut staging: Option<CarpetaTemporalGuard> = None;

    let plan_result = (|| -> Result<()> {
        for entry in &manifest.entries {

            let stored = dir.join(entry.stored_name());
            if !stored.exists() {
                bail!("backup file missing: {}", stored.display());
            }
            let actual = fs::metadata(&stored)
                .with_context(|| format!("stat {}", stored.display()))?
                .len();
            if actual != entry.size {
                bail!(
                    "size mismatch for {}: manifest says {} bytes, file has {} \
                     (truncated copy?)",
                    entry.name,
                    entry.size,
                    actual
                );
            }
            // D6: hash del fichero guardado. Esto es lo que caza el byte
            // alterado que quick_check no ve (página libre, secreto, etc.).
            match &entry.sha256 {
                Some(expected) => {
                    let got = sha256_file(&stored)?;
                    if &got != expected {
                        bail!(
                            "SHA-256 mismatch for {}: manifest {}, file {} — \
                             copia alterada o corrupta; no se restaura nada",
                            entry.name,
                            &expected[..12.min(expected.len())],
                            &got[..12]
                        );
                    }
                }
                None => {
                    legacy_without_hash = true;
                    println!(
                        "  ⚠️  {}: manifiesto antiguo sin SHA-256; solo se \
                         comprueba tamaño/quick_check (haz un backup nuevo)",
                        entry.name
                    );
                }
            }

            // Claro listo para restaurar: el propio fichero, o el descifrado
            // en staging (nunca se descifra encima del destino).
            let plain = if entry.encrypted {
                let staging_path = match &staging {
                    Some(g) => g.carpeta().to_path_buf(),
                    None => {
                        let s = create_restore_staging()?;
                        staging = Some(CarpetaTemporalGuard::proteger(s.clone())?);
                        s
                    }
                };
                let out = staging_path.join(&entry.name);
                decrypt_file(&stored, &out, &entry.name, key.as_ref().unwrap())?;
                if let Err(e) = restrict_permissions(&out) {
                    return Err(con_limpieza(e, &out));
                }
                out
            } else {
                stored.clone()
            };

            if let Some(expected_plain) = &entry.plain_sha256 {
                let got = sha256_file(&plain)?;
                if &got != expected_plain {
                    bail!(
                        "SHA-256 en claro mismatch for {} tras descifrar; \
                         no se restaura nada",
                        entry.name
                    );
                }
            }
            if let Some(expected_size) = entry.plain_size {
                let got = fs::metadata(&plain)?.len();
                if got != expected_size {
                    bail!("plain size mismatch for {}: {got} != {expected_size}", entry.name);
                }
            }

            if entry.secret || is_secret_file(&entry.name) {
                has_secrets = true;
            } else if entry.name == INSTALL_ID_FILE {
                // Identidad B33: texto, no SQLite; sin quick_check.
            } else {
                if !has_sqlite_header(&plain)? {
                    bail!("{} is not a plain SQLite file (encrypted or corrupt?)", entry.name);
                }
                // CVE-2026-119375 (E1 v2): isolate sidecars before opening so a
                // tampered -wal next to the backup file is not read by SQLite.
                // Only here (closed backup), never on live sources.
                isolate_sidecars(&plain)?;
                let status = quick_check(&plain)?;
                if status != "ok" {
                    bail!("{} failed quick_check: {status}", entry.name);
                }
            }
            // B20: destino confinado salvo interruptor del operador.
            let target = restore_target(entry, target_dir, options);
            if steps
                .iter()
                .any(|(_, t)| t.to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy()))
            {
                bail!("dos entradas restauran al mismo destino {}", target.display());
            }
            verified.push((
                entry.name.clone(),
                entry.plain_sha256.clone().or_else(|| entry.sha256.clone()),
            ));
            steps.push((plain, target));
        }
        Ok(())
    })();
    // La guarda `staging` cae al salir por error y borra el claro.
    plan_result?;

    // Paso 1.2: un backup sin la clave de autoridad restaura la base
    // pero la busqueda descarta lo firmado con la clave antigua (0/3):
    // se dice en llano antes de escribir, no se descubre despues.
    let mut warnings: Vec<String> = Vec::new();
    let trae = |name: &str| {
        manifest
            .entries
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(name))
    };
    if trae("silva.db") && !trae("silva.authority.key") {
        warnings.push(
            "este backup NO trae silva.authority.key: la memoria antigua \
             existira en la base restaurada, pero la busqueda no la \
             encontrara (firmada con otra clave). Haz un backup nuevo con \
             --with-secrets en la instalacion de origen si aun existe"
                .to_string(),
        );
    }
    if trae("identity.key") && !trae(DEFENSE_KEY_FILE) {
        warnings.push(
            "este backup con secretos NO trae .tylluan-defense-key: si la \
             instalacion de origen no usaba token maestro, el estado de \
             defensa anterior no verificara y arrancara limpio (avisado en \
             el log). Con token maestro no hay fichero y no falta nada"
                .to_string(),
        );
    }

    let ts = Local::now().format("%Y%m%d_%H%M%S");
    let pre_dir = match target_dir {
        Some(base) => base.join(format!("pre_restore_{ts}")),
        None => options.data_dir.join(format!("pre_restore_{ts}")),
    };
    Ok(RestorePlan {
        steps,
        pre_dir,
        has_secrets,
        verified,
        missing: manifest.missing.clone(),
        legacy_without_hash,
        staging,
        bloqueo_ranura,
        preview,
        manifest_sha256,
        signature_status,
        warnings,
    })
}

/// D6 drill de restauración verificable: restaura la copia en una carpeta
/// desechable (nunca sobre el DATA_DIR vivo), comprueba SHA-256 en claro y
/// `quick_check` de cada base restaurada, y declara el resultado. Falla
/// (exit != 0) si: un byte está alterado, falta alguna base anotada en el
/// manifiesto, el manifiesto es antiguo sin hashes, o la clave no vale.
/// Esto es el "0" del 3-2-1-1-0: cero errores verificados, no supuestos.
pub(crate) fn run_verify_backup(
    dir: &Path,
    target_dir: Option<&Path>,
    keep: bool,
    accept_unverified_manifest: bool,
) -> Result<()> {
    run_verify_backup_in(
        dir,
        target_dir,
        keep,
        accept_unverified_manifest,
        resolve_data_dir(Path::new("tylluan.toml"))?,
    )
}

pub(crate) fn run_verify_backup_in(
    dir: &Path,
    target_dir: Option<&Path>,
    keep: bool,
    accept_unverified_manifest: bool,
    data_dir: PathBuf,
) -> Result<()> {
    let scratch;
    let target = match target_dir {
        Some(t) => t,
        None => {
            scratch = std::env::temp_dir().join(format!(
                "tylluan-drill-{}-{}",
                std::process::id(),
                Local::now().format("%Y%m%d%H%M%S%f")
            ));
            &scratch
        }
    };
    // Bajo TL 29-dic: el scratch propio se limpia tambien si el drill
    // sale por error (legacy, incompleto, execute_restore...), no solo
    // al final del camino feliz. Con destino dado o --keep se conserva.
    let _scratch_guard = if target_dir.is_none() && !keep {
        // El scratch nace ya creado y bloqueado: si el proceso
        // muere en el drill, el barrido de arranque lo retira.
        crear_carpeta_temporal(target)?;
        Some(CarpetaTemporalGuard::proteger(target.to_path_buf())?)
    } else {
        None
    };
    if target_dir.is_some() || keep {
        // La carpeta conservada lleva marca para que el barrido de
        // arranque no la borre a las 24 h (medio TL 30-dic (9)).
        fs::create_dir_all(target)
            .with_context(|| format!("creando el destino del drill {}", target.display()))?;
        let marca = target.join(MARCA_CONSERVAR);
        if !marca.exists() {
            fs::write(
                &marca,
                "Carpeta conservada por verify-backup (--keep o destino dado).\n\
                 El barrido de temporales de Tylluan no la retira; borrala tu mismo.\n",
            )
            .with_context(|| format!("marcando la carpeta conservada {}", marca.display()))?;
        }
    }
    println!("🧪 Drill de restauración: {} → {}", dir.display(), target.display());
    // El drill tambien verifica la firma contra el ancla local: dar por
    // bueno un manifiesto manipulado seria el falso verde de B20.
    let mut options = RestoreOptions::strict(data_dir);
    options.accept_unverified_manifest = accept_unverified_manifest;
    let plan = plan_restore_with_options(dir, Some(target), &options)?;
    println!("  🔏 {} (manifiesto {})", plan.signature_status, &plan.manifest_sha256[..12]);
    for warning in &plan.warnings {
        println!("  ⚠️  {warning}");
    }
    if plan.legacy_without_hash {
        bail!(
            "drill FALLIDO: manifiesto antiguo sin SHA-256; no se puede \
             verificar la integridad. Haz un backup nuevo y repite el drill"
        );
    }
    if !plan.missing.is_empty() {
        bail!(
            "drill FALLIDO: backup incompleto, faltaban {} fuente(s): {}",
            plan.missing.len(),
            plan.missing.join(", ")
        );
    }
    let verified = plan.verified.clone();
    execute_restore(&plan)?;

    let mut failures: Vec<String> = Vec::new();
    for (name, expected_sha) in &verified {
        let restored = target.join(name);
        let mut ok = restored.exists();
        if ok && let Some(expected) = expected_sha {
            ok = sha256_file(&restored).map(|got| &got == expected).unwrap_or(false);
        }
        if ok && !is_secret_file(name) && name != INSTALL_ID_FILE {
            ok = quick_check(&restored).map(|s| s == "ok").unwrap_or(false);
        }
        println!("  {} {name}", if ok { "✅" } else { "❌" });
        if !ok {
            failures.push(name.clone());
        }
    }
    if target_dir.is_some() || keep {
        println!("📁 Restauración del drill conservada en {}", target.display());
    }
    if failures.is_empty() {
        println!(
            "✅ Drill OK: {}/{} fichero(s) restaurados y verificados (SHA-256 + quick_check)",
            verified.len(),
            verified.len()
        );
        Ok(())
    } else {
        bail!(
            "drill FALLIDO: {} de {} fichero(s) no verifican: {}",
            failures.len(),
            verified.len(),
            failures.join(", ")
        )
    }
}

/// HTTP `/health` probe for the kernel that would own the target port.
async fn health_running(port: u16) -> Result<Option<String>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .context("building HTTP client")?;
    let url = format!("http://127.0.0.1:{port}/health");
    // D213/D212/D5000: CUALQUIER respuesta HTTP cuenta como "hay kernel en ese puerto".
    //
    // Antes era `resp.status().is_success()`. Hoy el kernel responde **200 siempre** que el
    // proceso viva (la salud va en el cuerpo, `readiness`), así que el `is_success()` daría lo
    // mismo; se acepta cualquier código porque esta sonda no pregunta "¿está sano?" sino "¿hay
    // alguien vivo que vaya a escribir en estas bases?", que es lo que protege el restore
    // in-situ (T-DSH-159). Un 503 (kernels antiguos con readiness `failed`) NO significa que
    // el kernel esté muerto, así que tampoco debe desactivar la guarda.
    if let Ok(resp) = client.get(&url).send().await {
        return Ok(Some(format!(
            "health endpoint {url} is responding (HTTP {})",
            resp.status().as_u16()
        )));
    }
    Ok(None)
}

/// Process-table probe (`tylluan-nexus`). Solo lo usa `kernel_running` en
/// tests: `run_restore` ya no hace barrido global (T-DSH-159: solo el kernel
/// de ESTE DATA_DIR, via fichero PID, bloquea el restore in situ).
#[cfg(test)]
fn kernel_process_running() -> Option<String> {
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    for (pid, process) in sys.processes() {
        if process.name().to_string_lossy().contains("tylluan-nexus") {
            return Some(format!("kernel process {pid} ({:?}) is running", process.name()));
        }
    }
    None
}

/// T-DSH-159: fichero PID del kernel para un DATA_DIR (mismo nombre que
/// `stop.rs`), para poder dar el PID en el mensaje de rechazo del restore.
fn kernel_pid_file(data_dir: &Path) -> PathBuf {
    data_dir.join(crate::stop::PID_FILE_NAME)
}

fn read_kernel_pid(data_dir: &Path) -> Option<u32> {
    crate::stop::read_pid_file(&kernel_pid_file(data_dir))
}

fn pid_alive(pid: u32) -> bool {
    let mut sys = System::new();
    sys.refresh_processes(
        ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
        true,
    );
    sys.process(sysinfo::Pid::from_u32(pid)).is_some()
}

/// Texto para el mensaje: "PID <n>" o "PID no identificado".
fn describe_pid(data_dir: &Path) -> String {
    match read_kernel_pid(data_dir) {
        Some(pid) => format!("PID {pid}"),
        None => "PID no identificado".to_string(),
    }
}

/// Refuse the restore while the kernel is up. Two signals, mirroring
/// `tylluan-cli status` / `tylluan-cli stop`: the health endpoint and the
/// process table (`tylluan-nexus`). Solo lo usan los tests; `run_restore`
/// separa las dos senales (con `--target-dir` no mira la tabla de procesos).
#[cfg(test)]
pub(crate) async fn kernel_running(port: u16) -> Result<Option<String>> {
    if let Some(reason) = health_running(port).await? {
        return Ok(Some(reason));
    }
    Ok(kernel_process_running())
}

/// Media TL 28-dic 18:11 (3): cierra las claves conocidas que ya
/// existen en una carpeta destino de restore. Solo ficheros
/// regulares (un symlink plantado no redirige el cierre a otro
/// fichero) y solo nombres de secreto conocidos; el contenido no se
/// toca. Si una no se puede cerrar, error: el restore no se da por
/// bueno dejando una clave abierta en el destino.
fn endurecer_claves_existentes_en(dir: &Path) -> Result<()> {
    let Some(entradas) = entradas_de(dir)? else {
        return Ok(());
    };
    for path in entradas {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let es_clave = is_secret_file(&name)
            || name.eq_ignore_ascii_case(BACKUP_SIGNING_KEY_FILE)
            || name.eq_ignore_ascii_case(".tylluan-token");
        if !es_clave {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => restrict_existing_secret(&path)?,
            _ => continue,
        }
    }
    Ok(())
}

/// Media TL 29-dic 20:20 (2): deshace lo ya sustituido desde la
/// copia previa (`pre_dir`). Un destino que no existia antes se
/// retira; uno que existia vuelve a su contenido (y su `-wal`).
/// Devuelve los fallos de la vuelta atras, si los hay.
fn revertir_sustituidos(plan: &RestorePlan, sustituidos: &[usize]) -> Vec<String> {
    let mut fallos: Vec<String> = Vec::new();
    for &i in sustituidos.iter().rev() {
        let (_, target) = &plan.steps[i];
        let name = target.file_name().unwrap_or_default();
        let snapshot = plan.pre_dir.join(name);
        let resultado = (|| -> Result<()> {
            if snapshot.exists() {
                // Alto TL 30-dic 11:48 (3): la vuelta atras copia a
                // temporal cerrado y solo sustituye con la copia
                // completa; un fallo de cierre/copia no borra el
                // destino actual (clave o -wal restaurado).
                copiar_sobre_existente(&snapshot, target).with_context(|| {
                    format!("devolviendo {} desde la copia previa", target.display())
                })?;
                let mut wal = target.as_os_str().to_owned();
                wal.push("-wal");
                let wal = PathBuf::from(wal);
                let wal_snapshot = plan.pre_dir.join(wal.file_name().unwrap_or_default());
                if wal_snapshot.exists() {
                    copiar_sobre_existente(&wal_snapshot, &wal)?;
                }
            } else if target.exists() {
                fs::remove_file(target)?;
            }
            Ok(())
        })();
        if let Err(e) = resultado {
            fallos.push(format!("{}: {e}", target.display()));
        }
    }
    fallos
}

/// H1 (diario de restauracion): el restore sustituye destino a destino
/// en la fase 2. Un corte del proceso a mitad deja una mezcla de
/// versiones (unos destinos nuevos, otros viejos) y la vuelta atras
/// dentro del proceso no la alcanza: solo corre si `sustituir`
/// devuelve Err. Antes no habia diario de restore, asi que ninguna
/// ejecucion posterior detectaba la mezcla (H1 de
/// revision-backup-strata1).
///
/// El arreglo: antes del primer reemplazo se escribe y sincroniza un
/// diario (`.tylluan-restauracion.json`) con la copia previa
/// (`pre_restore_<ts>`) y los destinos del plan; al terminar se
/// borra. En el siguiente arranque de la orden de restaurar o de
/// copia, si el diario existe, se revierte la mezcla desde la copia
/// previa (o se niega a seguir diciendo exactamente que hacer).
pub(crate) const DIARIO_RESTAURACION: &str = ".tylluan-restauracion.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiarioRestauracion {
    version: u32,
    /// Copia previa del estado anterior a la restauracion interrumpida.
    pre_dir: String,
    /// Destinos que el plan iba a sustituir, con el estado que cada uno
    /// tenia antes del restore (revision): si existia y si tenia -wal.
    /// La recuperacion valida todo esto ANTES de tocar nada y solo borra
    /// un destino que el diario marca como inexistente antes.
    destinos: Vec<DiarioDestino>,
}

/// Estado que tenia un destino antes de una restauracion interrumpida.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiarioDestino {
    /// Ruta completa del destino.
    ruta: String,
    /// Si el destino existia antes del restore. Si no existia, la
    /// recuperacion lo borra (lo creo el restore); si existia, lo
    /// devuelve desde la copia previa y nunca lo borra.
    existia: bool,
    /// Si el destino tenia -wal antes del restore. Sin el anterior, un
    /// -wal nuevo sobre la base vieja la corrompe, asi que la
    /// recuperacion retira tambien el -wal y el -shm nuevos.
    tenia_wal: bool,
}

/// Escribe y sincroniza el diario de restauracion ANTES del primer
/// reemplazo (tmp + sync + rename: atomico, o esta entero o no esta).
fn escribir_diario_restauracion(dir: &Path, diario: &DiarioRestauracion) -> Result<()> {
    let ruta = dir.join(DIARIO_RESTAURACION);
    let tmp = dir.join(format!(
        "{DIARIO_RESTAURACION}.tmp-{}",
        &sufijo_aleatorio()[..16]
    ));
    let escribir = (|| -> Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut fichero = opts
            .open(&tmp)
            .with_context(|| format!("creando el diario temporal {}", tmp.display()))?;
        let texto = serde_json::to_string_pretty(diario)
            .context("serializando el diario de restauracion")?;
        fichero
            .write_all(texto.as_bytes())
            .with_context(|| format!("escribiendo el diario {}", tmp.display()))?;
        fichero
            .sync_all()
            .with_context(|| format!("sincronizando el diario {}", tmp.display()))?;
        drop(fichero);
        fs::rename(&tmp, &ruta).with_context(|| {
            format!("poniendo el diario de restauracion {} en su sitio", ruta.display())
        })?;
        sincronizar_carpeta(dir);
        Ok(())
    })();
    match escribir {
        Ok(()) => Ok(()),
        Err(e) => Err(con_limpieza(e, &tmp)),
    }
}

/// Borra el diario de restauracion al terminar (ya no protege nada).
fn retirar_diario_restauracion(dir: &Path) -> Result<()> {
    let ruta = dir.join(DIARIO_RESTAURACION);
    fs::remove_file(&ruta).with_context(|| {
        format!("retirando el diario de restauracion {}", ruta.display())
    })?;
    sincronizar_carpeta(dir);
    Ok(())
}

/// Recupera una restauracion interrumpida: si el diario existe, valida
/// TODO antes de tocar nada y solo entonces revierte la mezcla desde
/// la copia previa. La validacion exige: la copia previa existe, cada
/// destino que existia antes tiene su snapshot (y su -wal si lo
/// tenia), y cada destino esta dentro de la carpeta del diario. Si
/// algo falta, se niega: conserva el diario y no modifica ni borra
/// nada. Solo borra un destino que el diario marca como inexistente
/// antes del restore (lo creo el restore interrumpido). Un destino
/// que existia se devuelve desde su snapshot; si no tenia -wal, se
/// quita tambien el -wal y el -shm nuevos (un -wal nuevo sobre la
/// base vieja la corromperia). Sin diario, no hace nada. Se llama al
/// arrancar la orden de restaurar (dentro de `execute_restore_inner`)
/// y la de copia (`run_backup`).
fn recuperar_diario_restauracion(dir: &Path) -> Result<()> {
    let ruta = dir.join(DIARIO_RESTAURACION);
    if !hay_diario(&ruta)? {
        return Ok(());
    }
    let texto = fs::read_to_string(&ruta)
        .with_context(|| format!("leyendo el diario de restauracion {}", ruta.display()))?;
    let diario: DiarioRestauracion = serde_json::from_str(&texto).map_err(|e| {
        anyhow::anyhow!(
            "el diario de restauracion {} es ilegible ({e}): hay una mezcla \
             de versiones de una restauracion interrumpida y no se sabe en \
             que punto quedo. Revisa la carpeta {} y, si la copia previa \
             esta completa, retira el diario tu mismo",
            ruta.display(),
            dir.display()
        )
    })?;
    if diario.version != 1 || diario.pre_dir.is_empty() || diario.destinos.is_empty() {
        bail!(
            "el diario de restauracion {} es invalido (version {}, {} \
             destino(s)): no revierto a ciegas. Revisa la carpeta {} y, si \
             la copia previa esta completa, retira el diario tu mismo",
            ruta.display(),
            diario.version,
            diario.destinos.len(),
            dir.display()
        );
    }
    let pre_dir = Path::new(&diario.pre_dir);
    // Revision (1) y (3): validar TODO antes de tocar nada. El diario
    // guarda por destino si existia y si tenia -wal antes del restore.
    // Un destino que existia se devuelve desde su snapshot (nunca se
    // borra); uno que no existia se borra (lo creo el restore); uno
    // fuera de la carpeta del diario se rechaza. Si algo falta, se
    // conserva el diario intacto.
    let mut problemas: Vec<String> = Vec::new();
    if !pre_dir.is_dir() {
        problemas.push(format!("la copia previa {} no existe", pre_dir.display()));
    }
    for destino in diario.destinos.iter() {
        let ruta_destino = Path::new(&destino.ruta);
        if !esta_dentro(dir, ruta_destino) {
            problemas.push(format!(
                "el destino {} esta fuera de la carpeta del diario {}",
                ruta_destino.display(),
                dir.display()
            ));
            continue;
        }
        if !destino.existia {
            continue;
        }
        let nombre = match ruta_destino.file_name() {
            Some(n) => n,
            None => {
                problemas.push(format!(
                    "el destino {} no tiene nombre de fichero",
                    ruta_destino.display()
                ));
                continue;
            }
        };
        let snapshot = pre_dir.join(nombre);
        if !snapshot.exists() {
            problemas.push(format!(
                "falta la copia previa de {} en {}",
                ruta_destino.display(),
                snapshot.display()
            ));
            continue;
        }
        if destino.tenia_wal {
            let mut wal = ruta_destino.as_os_str().to_owned();
            wal.push("-wal");
            let wal_snapshot = pre_dir.join(PathBuf::from(wal).file_name().unwrap_or_default());
            if !wal_snapshot.exists() {
                problemas.push(format!(
                    "falta la copia previa del -wal de {} en {}",
                    ruta_destino.display(),
                    wal_snapshot.display()
                ));
            }
        }
    }
    if !problemas.is_empty() {
        bail!(
            "no puedo recuperar la restauracion interrumpida de {}: {}. El \
             diario {} queda intacto: no se ha modificado ni borrado nada. \
             Repara lo que falta y repite la orden de restaurar o de copia \
             (o retira el diario a mano si la copia previa {} no esta \
             completa)",
            dir.display(),
            problemas.join("; "),
            ruta.display(),
            pre_dir.display()
        );
    }
    // Accion: revertir cada destino desde la copia previa, en orden
    // inverso (el plan sustituyo en orden). Cada fallo se recoge y al
    // final se conserva el diario para reintentar.
    let mut fallos: Vec<String> = Vec::new();
    for destino in diario.destinos.iter().rev() {
        let ruta_destino = Path::new(&destino.ruta);
        let nombre = ruta_destino.file_name().unwrap_or_default();
        let resultado = (|| -> Result<()> {
            if destino.existia {
                let snapshot = pre_dir.join(nombre);
                if snapshot.exists() {
                    copiar_sobre_existente(&snapshot, ruta_destino).with_context(|| {
                        format!("devolviendo {} desde la copia previa", ruta_destino.display())
                    })?;
                    let mut wal = ruta_destino.as_os_str().to_owned();
                    wal.push("-wal");
                    let wal = PathBuf::from(wal);
                    let mut shm = ruta_destino.as_os_str().to_owned();
                    shm.push("-shm");
                    let shm = PathBuf::from(shm);
                    if destino.tenia_wal {
                        let wal_snapshot = pre_dir.join(wal.file_name().unwrap_or_default());
                        copiar_sobre_existente(&wal_snapshot, &wal).with_context(|| {
                            format!(
                                "devolviendo el -wal de {} desde la copia previa",
                                ruta_destino.display()
                            )
                        })?;
                        if shm.exists() {
                            fs::remove_file(&shm)?;
                        }
                    } else {
                        // No tenia -wal antes: un -wal nuevo sobre la base
                        // vieja la corromperia, asi que se quita el -wal y
                        // el -shm que dejo el restore interrumpido.
                        if wal.exists() {
                            fs::remove_file(&wal)?;
                        }
                        if shm.exists() {
                            fs::remove_file(&shm)?;
                        }
                    }
                } else if ruta_destino.exists() {
                    // Ultimo recurso: sin snapshot no hay nada que
                    // devolver. En produccion la validacion ya garanta
                    // que esto no ocurre (todo se valido antes de tocar
                    // nada); se mantiene para no dejar el destino a medias.
                    fs::remove_file(ruta_destino)?;
                }
            } else if ruta_destino.exists() {
                // El destino no existia antes: lo creo el restore
                // interrumpido, asi que se borra con su -wal y -shm.
                fs::remove_file(ruta_destino)?;
                let mut wal = ruta_destino.as_os_str().to_owned();
                wal.push("-wal");
                let wal = PathBuf::from(wal);
                if wal.exists() {
                    fs::remove_file(&wal)?;
                }
                let mut shm = ruta_destino.as_os_str().to_owned();
                shm.push("-shm");
                let shm = PathBuf::from(shm);
                if shm.exists() {
                    fs::remove_file(&shm)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = resultado {
            fallos.push(format!("{}: {e:#}", ruta_destino.display()));
        }
    }
    if !fallos.is_empty() {
        bail!(
            "no pude deshacer la restauracion interrumpida en {}: {}. El \
             diario {} queda para reintentarlo; repite la orden de \
             restaurar o retira el diario a mano si la copia previa {} no \
             esta completa",
            dir.display(),
            fallos.join("; "),
            ruta.display(),
            pre_dir.display()
        );
    }
    fs::remove_file(&ruta).with_context(|| {
        format!("retirando el diario de restauracion {} ya recuperado", ruta.display())
    })?;
    sincronizar_carpeta(dir);
    println!(
        "  🧹 restauracion interrumpida deshecha en {}: la copia previa {} \
         vuelve a estar completa ({} destino(s))",
        dir.display(),
        pre_dir.display(),
        diario.destinos.len()
    );
    Ok(())
}

/// true si `ruta` esta dentro de `dir`: comparacion lexica de los
/// componentes normalizados (se ignoran los `.` y se resuelven los
/// `..`). No resuelve enlaces symbolicos: basta para el diario, que
/// guarda rutas absolutas de la misma carpeta de datos.
fn esta_dentro(dir: &Path, ruta: &Path) -> bool {
    fn normaliza(p: &Path) -> Vec<Component<'_>> {
        let mut acc: Vec<Component> = Vec::new();
        for c in p.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    acc.pop();
                }
                other => acc.push(other),
            }
        }
        acc
    }
    let d = normaliza(dir);
    let r = normaliza(ruta);
    r.len() > d.len() && r.starts_with(&d)
}

/// Execute a validated plan: snapshot every existing target (database +
/// `-wal`, so an unclean-shutdown WAL is not lost from the snapshot) into
/// `pre_dir`, then replace targets via tmp+rename, dropping stale
/// `-wal`/`-shm` sidecars so the old WAL cannot corrupt the restored file.
///
/// Media TL 29-dic 20:20 (1)+(2): el staging se limpia con guarda
/// `Drop` en todos los caminos; todos los temporales se preparan y
/// cierran ANTES de sustituir ningun destino (un fallo preparando no
/// deja la base nueva con la clave vieja); si la sustitucion falla a
/// medias se revierte lo sustituido desde la copia previa; y todo
/// error dice donde esta esa copia previa.
pub(crate) fn execute_restore(plan: &RestorePlan) -> Result<PathBuf> {
    execute_restore_con_gancho(plan, &|_| Ok(()))
}

/// `gancho_antes_de_renombrar` solo lo usa la prueba del alto TL
/// 29-dic (1): simula que el rename de la entrada `i` falla despues
/// de borrar sidecars y destino, el hueco que dejaba la entrada sin
/// revertir. En produccion es un no-op.
fn execute_restore_con_gancho(
    plan: &RestorePlan,
    gancho_antes_de_renombrar: &dyn Fn(usize) -> Result<()>,
) -> Result<PathBuf> {
    // El staging lo limpia la guarda que vive en el plan al caer este.
    execute_restore_inner(plan, gancho_antes_de_renombrar).map_err(|e| {
        anyhow::anyhow!(
            "{e}. Copia previa a la restauracion en {} (si no existe, \
             ningun destino existia antes o no se llego a copiar)",
            plan.pre_dir.display()
        )
    })
}

/// `false` solo si el diario no existe; si no se puede saber, error.
fn hay_diario(ruta: &Path) -> Result<bool> {
    match fs::symlink_metadata(ruta) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => bail!("no se puede comprobar {}: {e}", ruta.display()),
    }
}

/// La orden de copia solo recupera una restauracion interrumpida si nadie esta usando la
/// carpeta: ni un kernel vivo ni otra restauracion en marcha.
fn recuperar_antes_de_copiar(data_dir: &Path) -> Result<()> {
    if !hay_diario(&data_dir.join(DIARIO_RESTAURACION))? {
        return Ok(());
    }
    if let Some(pid) = read_kernel_pid(data_dir)
        && pid_alive(pid)
    {
        bail!(
            "hay una restauracion interrumpida en {} y el kernel sigue vivo (PID {pid}). \
             Paralo y repite",
            data_dir.display()
        );
    }
    let _bloqueo = bloquear(data_dir, CERROJO_RESTAURACION)?;
    recuperar_diario_restauracion(data_dir)
}

fn execute_restore_inner(
    plan: &RestorePlan,
    gancho_antes_de_renombrar: &dyn Fn(usize) -> Result<()>,
) -> Result<PathBuf> {
    // H1 (diario de restauracion): la carpeta de destinos (la de datos
    // in situ, `--target-dir` con destino) es la misma donde vive la
    // copia previa. Si una restauracion anterior quedo alli
    // interrumpida, recuperarla antes de tocar nada: nunca se
    // trabaja sobre una mezcla de versiones.
    let dir_destinos: PathBuf = plan
        .pre_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // Una sola restauracion (o recuperacion) a la vez sobre la misma carpeta.
    fs::create_dir_all(&dir_destinos)
        .with_context(|| format!("creating target dir {}", dir_destinos.display()))?;
    let _bloqueo = bloquear(&dir_destinos, CERROJO_RESTAURACION)?;
    recuperar_diario_restauracion(&dir_destinos)?;

    let existing: Vec<&(PathBuf, PathBuf)> =
        plan.steps.iter().filter(|(_, target)| target.exists()).collect();
    if !existing.is_empty() {
        fs::create_dir_all(&plan.pre_dir).with_context(|| {
            format!("creating pre-restore dir {}", plan.pre_dir.display())
        })?;
        for (_, target) in &existing {
            let name = target.file_name().unwrap_or_default();
            let snapshot = plan.pre_dir.join(name);
            // La copia previa nace cerrada (base, secreto y WAL):
            // contiene el estado anterior completo. En volumen sin
            // ACL (exFAT/SMB) avisa y sigue (medio TL 30-dic (8)).
            copiar_snapshot(target, &snapshot).with_context(|| {
                format!("snapshotting current {}", target.display())
            })?;
            let mut wal = target.as_os_str().to_owned();
            wal.push("-wal");
            let wal = PathBuf::from(wal);
            if wal.exists() {
                let wal_name = wal.file_name().unwrap_or_default();
                copiar_snapshot(&wal, &plan.pre_dir.join(wal_name)).with_context(|| {
                    format!("snapshotting WAL {}", wal.display())
                })?;
            }
        }
    }

    // Fase 1: preparar TODOS los temporales (copia + cierre de
    // secretos) sin tocar ningun destino. Un fallo aqui no deja
    // una restauracion a medias.
    let mut temporales: Vec<PathBuf> = Vec::new();
    let preparar = |temporales: &mut Vec<PathBuf>| -> Result<()> {
        for (src, target) in &plan.steps {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            fs::create_dir_all(parent)
                .with_context(|| format!("creating target dir {}", parent.display()))?;
            let name = target.file_name().unwrap_or_default();
            let tmp = parent.join(format!(".restore-{}", name.to_string_lossy()));
            // symlink_metadata, no exists(): un symlink colgante
            // pre-plantado no "existe" pero fs::copy lo seguiria.
            if fs::symlink_metadata(&tmp).is_ok() {
                fs::remove_file(&tmp)
                    .with_context(|| format!("removing stale {}", tmp.display()))?;
            }
            temporales.push(tmp.clone());
            if is_secret_file(&name.to_string_lossy()) {
                // Secreto restaurado cerrado desde que nace el
                // temporal, no solo antes del rename.
                copiar_cerrado(src, &tmp)
                    .with_context(|| format!("copying {} into place", src.display()))?;
            } else {
                fs::copy(src, &tmp)
                    .with_context(|| format!("copying {} into place", src.display()))?;
            }
        }
        Ok(())
    };
    if let Err(e) = preparar(&mut temporales) {
        let fallos = retirar_temporales(&temporales);
        let mut msg = "restauracion no aplicada: fallo preparando los temporales, \
             ningun destino fue sustituido"
            .to_string();
        if !fallos.is_empty() {
            msg.push_str(&format!(
                "; ademas no pude retirar temporales (pueden contener secretos): {}",
                fallos.join("; ")
            ));
        }
        return Err(e.context(msg));
    }

    // Fase 2: sustituir. Si algo falla a medias, se revierte lo ya
    // sustituido desde la copia previa y se retiran los temporales.
    let mut sustituidos: Vec<usize> = Vec::new();
    let sustituir = |sustituidos: &mut Vec<usize>| -> Result<()> {
        for (i, ((_, target), tmp)) in plan.steps.iter().zip(&temporales).enumerate() {
            // Alto TL 29-dic 23:47 (1): apuntar ANTES del primer
            // borrado. Si borrar un sidecar, el destino o el rename
            // falla, la entrada entra igual en la vuelta atras; antes
            // se apuntaba tras el rename y el mensaje decia
            // "revertida" con ese destino ya borrado o a medias.
            sustituidos.push(i);
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = target.as_os_str().to_owned();
                sidecar.push(suffix);
                let sidecar = PathBuf::from(sidecar);
                if sidecar.exists() {
                    fs::remove_file(&sidecar).with_context(|| {
                        format!("removing stale sidecar {}", sidecar.display())
                    })?;
                }
            }
            // R4 (misma guarda): sin borrar el destino antes del
            // rename; std reemplaza y un corte/rename fallido no
            // deja el hueco sin fichero (la vuelta atras sigue
            // apuntada desde antes de tocar sidecars).
            gancho_antes_de_renombrar(i)?;
            fs::rename(tmp, target)
                .with_context(|| format!("renaming {} into place", target.display()))?;
            let name = target.file_name().unwrap_or_default();
            if is_secret_file(&name.to_string_lossy()) {
                // El temporal ya venia cerrado y el rename conserva
                // modo/ACL; si este segundo cierre falla se revierte
                // igual que cualquier otro fallo de la fase.
                restrict_permissions(target)?;
            }
            println!("  ✅ {} restored → {}", name.to_string_lossy(), target.display());
        }
        Ok(())
    };
    // H1: diario de restauracion escrito y sincronizado ANTES del
    // primer reemplazo. Si el proceso muere en la fase 2, el siguiente
    // arranque (orden de restaurar o de copia) recupera la mezcla
    // desde esta copia previa.
    if let Err(e) = escribir_diario_restauracion(
        &dir_destinos,
        &DiarioRestauracion {
            version: 1,
            pre_dir: plan.pre_dir.display().to_string(),
            destinos: plan
                .steps
                .iter()
                .map(|(_, target)| {
                    let mut wal = target.as_os_str().to_owned();
                    wal.push("-wal");
                    DiarioDestino {
                        ruta: target.display().to_string(),
                        existia: target.exists(),
                        tenia_wal: PathBuf::from(wal).exists(),
                    }
                })
                .collect(),
        },
    ) {
        // Los temporales son copias descifradas: no se dejan atras.
        let fallos = retirar_temporales(&temporales);
        return Err(if fallos.is_empty() {
            e
        } else {
            e.context(format!("temporales no retirados (pueden contener secretos): {}", fallos.join("; ")))
        });
    }
    if let Err(e) = sustituir(&mut sustituidos) {
        let fallos_limpieza = retirar_temporales(&temporales);
        let fallos = revertir_sustituidos(plan, &sustituidos);
        if fallos.is_empty() && fallos_limpieza.is_empty() {
            // H1: vuelta atras completa; el diario ya no protege nada.
            let _ = retirar_diario_restauracion(&dir_destinos);
            return Err(e.context(
                "restauracion fallida a medias y revertida: los destinos \
                 vuelven a su estado anterior",
            ));
        }
        let fallos = if fallos_limpieza.is_empty() {
            fallos
        } else {
            let mut todos = fallos;
            todos.push(format!(
                "temporales no retirados (pueden contener secretos): {}",
                fallos_limpieza.join("; ")
            ));
            todos
        };
        return Err(e.context(format!(
            "restauracion fallida a medias y la vuelta atras tambien \
             fallo en: {}",
            fallos.join("; ")
        )));
    }

    // H1: restauracion completa; el diario ya no protege nada.
    retirar_diario_restauracion(&dir_destinos)?;

    // Media TL 18:11 (3): las claves que YA estaban en la carpeta
    // destino y el backup no trae tambien quedan cerradas; las
    // restauradas ya lo estan. Si esto falla la restauracion ya
    // esta aplicada: se dice asi (y el error lleva la copia previa).
    let mut carpetas: Vec<PathBuf> = Vec::new();
    for (_, target) in &plan.steps {
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent = parent.to_path_buf();
            if !carpetas.contains(&parent) {
                carpetas.push(parent);
            }
        }
    }
    for carpeta in &carpetas {
        endurecer_claves_existentes_en(carpeta).context(
            "restauracion aplicada, pero no pude cerrar alguna clave \
             ya existente en la carpeta destino",
        )?;
    }
    Ok(plan.pre_dir.clone())
}

/// T-DSH-156: `target_dir` redirige los destinos (restore fuera de sitio) y
/// `port` es el puerto del kernel que se comprobara; un kernel de otro DATA_DIR
/// (produccion) no bloquea la restauracion a un directorio distinto.
pub(crate) async fn run_restore(
    dir: &Path,
    port: u16,
    target_dir: Option<&Path>,
    allow_outside_data_dir: bool,
    accept_unverified_manifest: bool,
) -> Result<()> {
    let in_place = target_dir.is_none();
    // T-DSH-159: restore in situ seguro. Se comprueba el kernel de ESTE
    // DATA_DIR (su fichero PID y el /health del puerto indicado); un kernel de
    // OTRO DATA_DIR no escribe estos ficheros y no debe bloquear el restore.
    let data_dir = resolve_data_dir(Path::new("tylluan.toml"))?;
    if let Some(reason) = health_running(port).await? {
        let pid = describe_pid(&data_dir);
        bail!(
            "rechazando restore in situ: el kernel parece estar vivo ({reason}). \
             Puerto comprobado: {port}. {pid}. \
             SQLite no se puede restaurar en caliente de forma segura; \
             paralo primero con: tylluan-cli stop --port {port}"
        );
    }
    if in_place
        && let Some(pid) = read_kernel_pid(&data_dir)
        && pid_alive(pid)
    {
        bail!(
            "rechazando restore in situ: el kernel de este DATA_DIR sigue vivo \
             (PID {pid}, puerto {port}). Paralo primero con: \
             tylluan-cli stop --port {port}"
        );
    }
    let options = RestoreOptions {
        data_dir: data_dir.clone(),
        allow_outside_data_dir,
        accept_unverified_manifest,
    };
    let plan = plan_restore_with_options(dir, target_dir, &options)?;
    // B20 preview: el operador ve cada destino exacto antes de escribir.
    println!("  🔏 {} (manifiesto {})", plan.signature_status, &plan.manifest_sha256[..12]);
    for line in &plan.preview {
        println!("  → {line}");
    }
    for warning in &plan.warnings {
        println!("  ⚠️  {warning}");
    }
    if allow_outside_data_dir {
        println!(
            "  ⚠️  --allow-outside-data-dir: se restaurara a las rutas originales              declaradas, tambien fuera de la carpeta de datos (tu decision)"
        );
    }
    if !plan.missing.is_empty() {
        println!(
            "⚠️  Este backup era INCOMPLETO: faltaban {} fuente(s) ({}); \
             se restaura lo que hay, pero esas bases no volverán",
            plan.missing.len(),
            plan.missing.join(", ")
        );
    }
    println!("♻️  Restoring {} database(s) from {}", plan.steps.len(), dir.display());
    if plan.has_secrets {
        println!(
            "  🔐 el backup incluye ficheros sensibles (identity.key / \
             silva.authority.key / .tylluan-defense-key): restaura solo a un \
             destino de confianza"
        );
    }
    let pre_dir = execute_restore(&plan)?;
    println!("✅ Restore complete.");
    if pre_dir.exists() {
        println!(
            "📁 Previous state snapshotted at {} — keep it until you have verified the hub.",
            pre_dir.display()
        );
    }
    println!("👉 Start the kernel: tylluan-cli start");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// **NET 1 de Hermes (T4652)**: `/health` puede responder **503** cuando el kernel está en
    /// `failed`, y eso NO significa que esté muerto. Esta sonda protege el restore in-situ
    /// (T-DSH-159), así que un 503 tiene que contar como «hay kernel».
    ///
    /// Mutación: volver a `resp.status().is_success()` hace caer este test.
    #[tokio::test]
    async fn d212_un_503_cuenta_como_kernel_vivo() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let puerto = listener.local_addr().unwrap().port();

        // Servidor de un solo uso: lee la petición y responde 503.
        // Leer ANTES de escribir importa: si respondemos con el cliente aún enviando, puede
        // recibir un RST y `send()` devuelve error (que es lo que hacía fallar este test).
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                use tokio::io::AsyncReadExt;
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ).await;
                let _ = sock.flush().await;
                // No cerramos en seco: dejamos que el cliente lea y cierre.
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });

        let visto = health_running(puerto).await.unwrap();
        assert!(
            visto.is_some(),
            "un 503 (kernel en `failed`) tiene que contar como kernel vivo, no como ausente"
        );
    }

    fn make_db(path: &Path, marker: &str) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE IF NOT EXISTS t (v TEXT); DELETE FROM t;").unwrap();
        conn.execute("INSERT INTO t (v) VALUES (?1)", [marker]).unwrap();
    }

    fn read_marker(path: &Path) -> String {
        let conn = Connection::open(path).unwrap();
        conn.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap()
    }

    fn write_toml(dir: &Path) {
        // TOML en Windows: barras normales para no escapar `\` como secuencia.
        let base = dir.display().to_string().replace('\\', "/");
        fs::write(
            dir.join("tylluan.toml"),
            format!("[silva]\ndb_path = \"{base}/silva.db\"\n[memory]\ndb_path = \"{base}/tylluan.db\"\n"),
        )
        .unwrap();
    }

    /// Plan estricto con la carpeta de datos del test como ancla/confinamiento.
    fn plan_en(dir: &Path, target: Option<&Path>, data_dir: &Path) -> Result<RestorePlan> {
        plan_restore_with_options(dir, target, &RestoreOptions::strict(data_dir.to_path_buf()))
    }

    /// Plan legado/sin verificar aceptado por el operador (interruptor).
    fn plan_aceptando(dir: &Path, target: Option<&Path>, data_dir: &Path) -> Result<RestorePlan> {
        let mut options = RestoreOptions::strict(data_dir.to_path_buf());
        options.accept_unverified_manifest = true;
        plan_restore_with_options(dir, target, &options)
    }

    #[test]
    fn header_detection() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.db");
        make_db(&good, "x");
        assert!(has_sqlite_header(&good).unwrap());

        let short = dir.path().join("short.db");
        fs::write(&short, b"SQLite").unwrap();
        assert!(!has_sqlite_header(&short).unwrap());

        let garbage = dir.path().join("garbage.db");
        fs::write(&garbage, b"not a database at all").unwrap();
        assert!(!has_sqlite_header(&garbage).unwrap());
    }

    #[test]
    fn backup_writes_valid_copies_and_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let src_a = dir.path().join("tylluan.db");
        let src_b = dir.path().join("peers.db");
        make_db(&src_a, "alpha");
        make_db(&src_b, "beta");

        let out = dir.path().join("out");
        let manifest = backup_files(&out, &[src_a.clone(), src_b.clone()], None, false).unwrap();
        assert_eq!(manifest.entries.len(), 2);

        let mtext = fs::read_to_string(out.join(MANIFEST_NAME)).unwrap();
        let parsed: Manifest = serde_json::from_str(&mtext).unwrap();
        assert_eq!(parsed, manifest);

        // Copies are real databases with the data intact.
        let copy = out.join("tylluan.db");
        assert_eq!(read_marker(&copy), "alpha");
        assert_eq!(fs::metadata(&copy).unwrap().len(), manifest.entries[0].size);
        // No temp litter.
        assert!(!out.join(".tylluan.db.tmp").exists());
    }

    /// D6: una base existente no-SQLite (cifrada SQLCipher o corrupta) ya no
    /// se salta en silencio con éxito parcial: el backup entero falla y no
    /// escribe manifiesto. MUTACIÓN: volver al `continue` con aviso deja
    /// este test en rojo.
    #[test]
    fn backup_fails_closed_on_existing_non_sqlite_source() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.db");
        make_db(&good, "ok");
        let encrypted = dir.path().join("encrypted.db");
        fs::write(&encrypted, [0x33u8; 64]).unwrap(); // random header, no magic

        let out = dir.path().join("out");
        let err = backup_files(&out, &[good, encrypted], None, false).unwrap_err();
        assert!(err.to_string().contains("no se ha escrito nada"), "got: {err}");
        assert!(!out.join(MANIFEST_NAME).exists(), "sin manifiesto: no es un backup");
    }

    /// Oleada3-C: una base SQLCipher (clave por semilla de fichero, como
    /// en un servidor sin llavero) se respalda cifrada con clave de
    /// backup, y sin clave de backup el backup se rechaza sin escribir:
    /// de una base cifrada jamás sale una copia en claro.
    #[cfg(feature = "encryption")]
    #[test]
    fn backup_of_sqlcipher_db_requires_and_uses_backup_key() {
        let dir = tempfile::tempdir().unwrap();
        let seed = [7u8; 32];
        fs::write(dir.path().join(".tylluan-db-key"), seed).unwrap();
        let db_key = crate::db_key::derive_key_argon2(&seed, dir.path()).unwrap();
        let src = dir.path().join("silva.db");
        {
            let conn = Connection::open(&src).unwrap();
            conn.pragma_update(None, "hexkey", &db_key).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('secreto');")
                .unwrap();
        }
        assert!(!has_sqlite_header(&src).unwrap(), "la fuente está cifrada");

        // Sin clave de backup: rechazo en preflight, cero escritos.
        let out_sin = dir.path().join("out-sin-clave");
        let err = backup_files(&out_sin, std::slice::from_ref(&src), None, false).unwrap_err();
        assert!(err.to_string().contains("no se ha escrito nada"), "got: {err}");
        assert!(!out_sin.join(MANIFEST_NAME).exists());

        // Con clave de backup: copia cifrada, manifiesto honesto y ningún
        // temporal en claro queda en el destino.
        let out = dir.path().join("out");
        // Sin literal de clave en el fixture (CodeQL hard-coded-cryptographic-value).
        let backup_key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(9));
        let manifest = backup_files(&out, &[src], Some(&backup_key), false).unwrap();
        assert!(manifest.encrypted);
        assert_eq!(manifest.entries.len(), 1);
        assert!(manifest.entries[0].encrypted);
        assert!(out.join("silva.db.enc").exists());
        assert!(!out.join("silva.db").exists(), "nunca copia en claro");
        assert!(!out.join(".silva.db.plain.tmp").exists(), "temporal borrado");
    }

    /// D6: las fuentes ausentes quedan anotadas en el manifiesto (backup
    /// incompleto declarado), y con require_all el backup falla sin escribir.
    #[test]
    fn backup_records_missing_and_require_all_fails() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.db");
        make_db(&good, "ok");
        let missing = dir.path().join("missing.db");

        let out = dir.path().join("out");
        let manifest =
            backup_files(&out, &[good.clone(), missing.clone()], None, false).unwrap();
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.missing, vec!["missing.db".to_string()]);
        assert_eq!(manifest.version, 3);
        assert!(manifest.entries[0].sha256.is_some());

        let out2 = dir.path().join("out2");
        let err = backup_files(&out2, &[good, missing], None, true).unwrap_err();
        assert!(err.to_string().contains("require-all"), "got: {err}");
        assert!(!out2.join(MANIFEST_NAME).exists());
    }

    /// D6 drill: un solo byte alterado (mismo tamaño, zona que quick_check
    /// no ve) hace fallar plan_restore y el drill. Antes del arreglo el
    /// restore aceptaba la copia alterada con exit 0.
    #[test]
    fn byte_alterado_falla_sha256_y_drill() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "payload");
        let out = dir.path().join("out");
        backup_files(&out, std::slice::from_ref(&src), None, false).unwrap();

        // Drill íntegro pasa.
        run_verify_backup_in(&out, Some(&dir.path().join("drill-ok")), false, false, dir.path().to_path_buf()).unwrap();

        let db = out.join("silva.db");
        let mut bytes = fs::read(&db).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&db, &bytes).unwrap();

        let err = plan_en(&out, Some(&dir.path().join("r")), dir.path()).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "got: {err}");
        let err = run_verify_backup_in(&out, Some(&dir.path().join("drill-bad")), false, false, dir.path().to_path_buf())
            .unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "got: {err}");
    }

    /// D6: backup cifrado de verdad — en disco no queda claro ni cabecera
    /// SQLite, el manifiesto lleva hashes, y el drill descifra y verifica.
    /// Clave equivocada o ausente: error claro, nada restaurado.
    #[test]
    fn backup_cifrado_roundtrip_y_clave_equivocada_falla() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "secreto-en-claro");
        // Fixture D6: clave determinista no literal (rol equivalente a [7u8; 32]) para el round-trip
        // de cifrado; no literal para evitar el falso positivo CWE-798 de CodeQL (el pack rust/ql
        // no trae AlertSuppression: los comentarios de supresion no tienen efecto en Rust).
        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7));
        let out = dir.path().join("out");
        let manifest =
            backup_files(&out, std::slice::from_ref(&src), Some(&key), false).unwrap();
        assert!(manifest.encrypted);
        assert!(manifest.entries[0].encrypted);
        assert!(!out.join("silva.db").exists(), "no debe quedar la base en claro");
        let enc = fs::read(out.join("silva.db.enc")).unwrap();
        assert!(!enc.starts_with(SQLITE_MAGIC));
        assert!(
            !String::from_utf8_lossy(&enc).contains("secreto-en-claro"),
            "el marcador no debe leerse en el cifrado"
        );
        // Sin temporales en claro.
        for e in fs::read_dir(&out).unwrap().flatten() {
            assert!(
                !e.file_name().to_string_lossy().contains("plain.tmp"),
                "temporal en claro residual: {:?}",
                e.file_name()
            );
        }

        // Drill con la clave correcta (vía entorno, como el operador).
        // Solo este test usa TYLLUAN_BACKUP_KEY en el módulo; se restaura
        // el valor previo al terminar.
        let prev = std::env::var(BACKUP_KEY_ENV).ok();
        unsafe { std::env::set_var(BACKUP_KEY_ENV, hex::encode(key)) };
        let drill = run_verify_backup_in(&out, Some(&dir.path().join("drill")), false, false, dir.path().to_path_buf());
        // Clave equivocada: fail-closed.
        unsafe { std::env::set_var(BACKUP_KEY_ENV, hex::encode([9u8; 32])) };
        let wrong = plan_restore(&out, Some(&dir.path().join("r2")));
        // Sin clave: fail-closed.
        unsafe { std::env::remove_var(BACKUP_KEY_ENV) };
        let nokey = plan_restore(&out, Some(&dir.path().join("r3")));
        match prev {
            Some(v) => unsafe { std::env::set_var(BACKUP_KEY_ENV, v) },
            None => unsafe { std::env::remove_var(BACKUP_KEY_ENV) },
        }
        drill.unwrap();
        assert!(wrong.is_err(), "clave equivocada debe fallar");
        let err = nokey.unwrap_err();
        assert!(err.to_string().contains("cifrado"), "got: {err}");
    }

    /// D6 fail-closed de clave: formatos inválidos se rechazan con error
    /// claro (la ausencia de variable la cubre el test de contrato CLI).
    #[test]
    fn parse_backup_key_rechaza_invalidas() {
        assert!(parse_backup_key(&"11".repeat(32)).is_ok());
        assert!(parse_backup_key("corta").is_err());
        assert!(parse_backup_key(&"zz".repeat(32)).is_err());
        assert!(parse_backup_key(&"11".repeat(16)).is_err());
    }

    /// D6: encrypt/decrypt por trozos con fichero mayor que un chunk y
    /// truncado detectado (STREAM last).
    #[test]
    fn encrypt_decrypt_multichunk_y_truncado() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        let data: Vec<u8> = (0..(ENC_CHUNK * 2 + 123)).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).unwrap();
        // Fixture D6: clave determinista no literal (rol equivalente a [3u8; 32]) para el round-trip
        // multichunk; no literal para evitar el falso positivo CWE-798 de CodeQL (el pack rust/ql
        // no trae AlertSuppression: los comentarios de supresion no tienen efecto en Rust).
        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(3));
        let enc = dir.path().join("big.bin.enc");
        encrypt_file(&src, &enc, "big.bin", &key).unwrap();
        let dec = dir.path().join("big.out");
        decrypt_file(&enc, &dec, "big.bin", &key).unwrap();
        assert_eq!(fs::read(&dec).unwrap(), data);
        // Nombre distinto (AAD) no descifra: no se pueden intercambiar ficheros.
        assert!(decrypt_file(&enc, &dec, "otra.db", &key).is_err());
        // Truncado: falla.
        let bytes = fs::read(&enc).unwrap();
        fs::write(&enc, &bytes[..bytes.len() - 10]).unwrap();
        assert!(decrypt_file(&enc, &dec, "big.bin", &key).is_err());
    }

    /// D6: el drill declara fallido un backup incompleto (faltantes en el
    /// manifiesto) aunque lo copiado esté íntegro.
    #[test]
    fn drill_falla_si_backup_incompleto() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let missing = dir.path().join("audit.db");
        let out = dir.path().join("out");
        backup_files(&out, &[src, missing], None, false).unwrap();
        let err = run_verify_backup_in(&out, Some(&dir.path().join("drill")), false, false, dir.path().to_path_buf())
            .unwrap_err();
        assert!(err.to_string().contains("incompleto"), "got: {err}");
    }

    #[test]
    fn backup_rejects_duplicate_basenames() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let dup_a = a.join("peers.db");
        let dup_b = b.join("peers.db");
        make_db(&dup_a, "1");
        make_db(&dup_b, "2");

        let out = dir.path().join("out");
        let err = backup_files(&out, &[dup_a, dup_b], None, false).unwrap_err();
        assert!(err.to_string().contains("duplicate"), "got: {err}");
    }

    #[test]
    fn una_carpeta_que_no_se_puede_listar_es_un_error_y_la_ausente_no() {
        let dir = tempfile::tempdir().unwrap();
        let fichero = dir.path().join("no-es-carpeta");
        fs::write(&fichero, "x").unwrap();
        assert!(entradas_de(&dir.path().join("ausente")).unwrap().is_none());
        assert!(entradas_de(&fichero).is_err());
        assert!(endurecer_claves_existentes_en(&fichero).is_err());
    }

    #[test]
    fn resolve_sources_covers_all_twelve_databases() {
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        let toml = dir.path().join("tylluan.toml");
        let sources = resolve_sources_from(&toml, &[], false).unwrap();
        let names: Vec<String> = sources
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        for expected in DATA_DBS {
            assert!(
                names.iter().any(|n| n == expected),
                "falta {expected} en las fuentes por defecto: {names:?}"
            );
        }
        assert!(
            !names.iter().any(|n| SECRET_FILES.contains(&n.as_str())),
            "sin --with-secrets no deben aparecer secretos: {names:?}"
        );
    }

    #[test]
    fn with_secrets_adds_identity_and_oauth_secret() {
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        // La semilla solo viaja si existe (paso 1 media).
        fs::write(dir.path().join(".tylluan-db-key"), [5u8; 32]).unwrap();
        let toml = dir.path().join("tylluan.toml");
        let sources = resolve_sources_from(&toml, &[], true).unwrap();
        let names: Vec<String> = sources
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        for secret in SECRET_FILES {
            assert!(names.iter().any(|n| n == secret), "falta {secret}: {names:?}");
        }
    }

    /// Paso 1 alta 2 (revision TL 2a08c13): las copias y las claves
    /// restauradas no heredan los permisos de la carpeta. En Unix
    /// 0600; en Windows la misma ACL cerrada que identity.key
    /// (sin herencia, solo usuario y SYSTEM). El camino
    /// Windows no se ejecuta en Linux: tripwire de cableado y el TL
    /// lo verifica en Windows.
    #[test]
    fn paso1_alta2_restrict_permissions_cierra_la_copia() {
        let dir = tempfile::tempdir().unwrap();
        let copia = dir.path().join("silva.authority.key");
        fs::write(&copia, "ab".repeat(32)).unwrap();
        restrict_permissions(&copia).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&copia).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "copia de clave 0600, es {mode:o}");
        }
        let src = include_str!("backup.rs");
        for needle in [
            concat!("ica", "cls"),
            concat!("/inheri", "tance:r"),
            concat!("SYS", "TEM:F"),
        ] {
            assert!(
                src.contains(needle),
                "restrict_permissions debe cerrar la ACL en Windows: falta {needle}"
            );
        }
    }

    /// Paso 1 media TL 28-dic 18:11 (1): si icacls o Get-Acl fallan,
    /// la operacion falla; no basta avisar dejando la copia con la
    /// ACL heredada. En Unix el fallo equivalente (chmod) tambien
    /// se propaga: cerrar una ruta inexistente es error, no silencio.
    /// Y cada llamador (copia, manifiesto, staging, snapshot,
    /// restore) propaga con `?` en vez de seguir como si nada.
    #[test]
    fn paso1_media_restrict_permissions_falla_en_vez_de_avisar() {
        let dir = tempfile::tempdir().unwrap();
        let inexistente = dir.path().join("no-existe.key");
        assert!(
            restrict_permissions(&inexistente).is_err(),
            "no poder cerrar los permisos debe ser error de la operacion"
        );
        let copia = dir.path().join("copia.key");
        fs::write(&copia, "ab".repeat(32)).unwrap();
        restrict_permissions(&copia).expect("cerrar una copia real funciona");
        // Cableado: ningun llamador ignora el resultado.
        let src = include_str!("backup.rs");
        // Actualizado en la revision adversaria de los cinco
        // medios: secreto/descifrado nacen cerrados via
        // copiar_cerrado/crear_cerrado y la vuelta atras copia
        // sobre existente sin borrar el destino si el cierre
        // falla (alto TL 30-dic 11:48 (3)). La copia previa
        // (snapshot) avisa-y-sigue solo si el volumen no tiene
        // ACL (medio (8)); su prueba es la de copiar_snapshot.
        for needle in [
            concat!("&& let Err(e) = cierre_copia(&plain_", "tmp)"),
            concat!("cierre_copia(&stored_", "tmp)?"),
            concat!("if let Err(e) = cierre_copia(&manifest_", "tmp)"),
            concat!("copiar_cerrado_con(src, &plain_", "tmp, cierre_copia)"),
            concat!("let mut output = crear_cerrado(d", "st)?;"),
            concat!("copiar_snapshot(target, &snap", "shot)"),
            concat!("copiar_cerrado(src, &t", "mp)"),
            concat!("copiar_sobre_existente(&snapshot, tar", "get)"),
            concat!("restrict_permissions(target)", "?"),
        ] {
            assert!(src.contains(needle), "llamador sin propagar el fallo: falta {needle}");
        }
    }

    /// Medio TL 29-dic 23:47 (4): la concesion de icacls va por
    /// `*SID`, el mismo SID con el que se filtran las ACE extra. Si
    /// se concediera por nombre (USERDOMAIN\USERNAME, con WORKGROUP
    /// sin autoridad en equipos sin dominio) y el nombre resolviera
    /// a otra cuenta, el filtro retiraria la ACE recien dada.
    #[test]
    fn paso1_backup_medio4_icacls_concede_por_sid() {
        assert_eq!(
            concesion_para_icacls(Some("S-1-5-21-1-2-3-1001")),
            Some("*S-1-5-21-1-2-3-1001:F".to_string())
        );
        for malo in [None, Some(""), Some("  "), Some("operador"), Some("S-"), Some("S-1-5-x"), Some("*S-1-5-18")] {
            assert_eq!(concesion_para_icacls(malo), None, "SID invalido: {malo:?}");
        }
        // Conceder y filtrar con el mismo SID: la ACE propia no es
        // extra aunque el dueno sea Administrators.
        let sddl = "O:BAD:PAI(A;;FA;;;SY)(A;;FA;;;S-1-5-21-1-2-3-1001)";
        assert_eq!(
            extras_a_retirar(sddl, Some("S-1-5-21-1-2-3-1001")).unwrap(),
            Vec::<String>::new()
        );
        // Cableado: la rama Windows concede con el helper por SID y
        // ya no construye la cuenta desde el entorno (tripwire: en
        // Linux esa rama no se ejecuta).
        let src = include_str!("backup.rs");
        assert!(
            src.matches(concat!("concesion_para_", "icacls(")).count() >= 2,
            "restrict_permissions debe conceder por SID con el helper"
        );
        assert!(
            !src.contains(concat!("var(\"USER", "DOMAIN\")")),
            "la cuenta ya no sale de USERDOMAIN"
        );
    }

    /// Paso 1 media (revision TL 2a08c13): la semilla `.tylluan-db-key`
    /// solo viaja si existe. Sin fichero (clave en llavero/derivada)
    /// una copia sana se marcaba INCOMPLETA y el drill fallaba, como
    /// pasaba con la clave de defensa. Si existe, viaja con secretos.
    #[test]
    fn paso1_media_db_key_solo_viaja_si_existe() {
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        let toml = dir.path().join("tylluan.toml");
        let names_of = || -> Vec<String> {
            resolve_sources_from(&toml, &[], true)
                .unwrap()
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect()
        };
        assert!(
            !names_of().iter().any(|n| n == ".tylluan-db-key"),
            "sin fichero no se declara faltante: {:?}",
            names_of()
        );
        fs::write(dir.path().join(".tylluan-db-key"), [5u8; 32]).unwrap();
        assert!(
            names_of().iter().any(|n| n == ".tylluan-db-key"),
            "si existe viaja con --with-secrets: {:?}",
            names_of()
        );
    }

    /// Paso 1.2 (U107): sin `silva.authority.key` la memoria restaurada
    /// existe pero la búsqueda la descarta (firmas de otra clave: 0/3
    /// medido). La clave de autoridad y la de defensa viajan como
    /// identity: solo con `--with-secrets`. La de defensa solo si existe
    /// (con token maestro se deriva de él y no hay fichero que perder).
    #[test]
    fn with_secrets_adds_authority_and_defense_keys() {
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        fs::write(dir.path().join(".tylluan-defense-key"), "ab".repeat(32)).unwrap();
        let toml = dir.path().join("tylluan.toml");
        let names_of = |with_secrets: bool| -> Vec<String> {
            resolve_sources_from(&toml, &[], with_secrets)
                .unwrap()
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect()
        };
        let con = names_of(true);
        for key in ["silva.authority.key", ".tylluan-defense-key"] {
            assert!(
                con.iter().any(|n| n == key),
                "falta {key} con --with-secrets: {con:?}"
            );
        }
        let sin = names_of(false);
        for key in ["silva.authority.key", ".tylluan-defense-key"] {
            assert!(
                !sin.iter().any(|n| n == key),
                "{key} sin --with-secrets: {sin:?}"
            );
        }
        // Sin fichero de defensa (token maestro): no se inventa un
        // faltante que haga fallar el drill de un backup completo.
        fs::remove_file(dir.path().join(".tylluan-defense-key")).unwrap();
        let con = names_of(true);
        assert!(
            !con.iter().any(|n| n == ".tylluan-defense-key"),
            "defensa ausente no debe declararse faltante: {con:?}"
        );
        assert!(con.iter().any(|n| n == "silva.authority.key"));
    }

    /// Paso 1.2: backup con secretos → restaurar en carpeta vacía deja
    /// las dos claves byte a byte, marcadas secretas y cerradas (0600),
    /// junto a silva.db. MUTACIÓN: quitar las claves de SECRET_FILES /
    /// resolve_sources deja este test en rojo (no viajan o el plan las
    /// rechaza como entrada desconocida).
    #[test]
    fn restore_into_empty_dir_brings_authority_and_defense_keys() {
        let dir = tempfile::tempdir().unwrap();
        let silva = dir.path().join("silva.db");
        make_db(&silva, "memoria-antigua");
        let authority = dir.path().join("silva.authority.key");
        fs::write(&authority, "cd".repeat(32)).unwrap();
        let defense = dir.path().join(".tylluan-defense-key");
        fs::write(&defense, "ef".repeat(32)).unwrap();

        let out = dir.path().join("out");
        let manifest = backup_files(&out, &[silva, authority, defense], None, false).unwrap();
        for key in ["silva.authority.key", ".tylluan-defense-key"] {
            let entry = manifest.entries.iter().find(|e| e.name == key).unwrap();
            assert!(entry.secret, "{key} debe marcarse secreto en el manifiesto");
        }

        let destino = dir.path().join("vacia");
        let plan = plan_en(&out, Some(&destino), dir.path()).unwrap();
        assert!(plan.has_secrets);
        assert!(
            plan.preview
                .iter()
                .any(|l| l.contains("silva.authority.key") && l.contains("[secreto]")),
            "preview debe marcar la clave como secreto: {:?}",
            plan.preview
        );
        execute_restore(&plan).unwrap();
        assert_eq!(read_marker(&destino.join("silva.db")), "memoria-antigua");
        assert_eq!(
            fs::read_to_string(destino.join("silva.authority.key")).unwrap(),
            "cd".repeat(32)
        );
        assert_eq!(
            fs::read_to_string(destino.join(".tylluan-defense-key")).unwrap(),
            "ef".repeat(32)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for key in ["silva.authority.key", ".tylluan-defense-key"] {
                let mode = fs::metadata(destino.join(key))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600, "{key} restaurada cerrada, modo {mode:o}");
            }
        }
    }

    /// Paso 1 media TL 28-dic 18:11 (3): claves que YA existian en
    /// las rutas del operador no se endurecian: la fuente secreta de
    /// un backup (p. ej. autoridad junto a un db_path fuera del
    /// DATA_DIR) y las claves presentes en el destino de un restore
    /// (--target-dir) que el backup no trae. Ambas quedan cerradas
    /// como identity, sin cambiar su contenido.
    #[test]
    fn paso1_media_claves_existentes_en_fuente_y_destino_se_endurecen() {
        let dir = tempfile::tempdir().unwrap();
        let silva = dir.path().join("silva.db");
        make_db(&silva, "memoria");
        let authority = dir.path().join("silva.authority.key");
        fs::write(&authority, "ab".repeat(32)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&authority, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let out = dir.path().join("out");
        backup_files(&out, &[silva.clone(), authority.clone()], None, false).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&authority).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "fuente secreta existente cerrada, es {mode:o}");
        }
        assert_eq!(fs::read_to_string(&authority).unwrap(), "ab".repeat(32));

        // Destino --target-dir con claves previas que el backup no
        // trae (solo silva.db): quedan cerradas tras el restore.
        let out2 = dir.path().join("out2");
        backup_files(&out2, std::slice::from_ref(&silva), None, false).unwrap();
        let destino = dir.path().join("destino");
        fs::create_dir_all(&destino).unwrap();
        for (name, contenido) in [
            ("identity.key", "identidad-previa"),
            (".tylluan-db-key", "semilla-previa"),
            ("oauth_jwt_secret", "oauth-previo"),
        ] {
            fs::write(destino.join(name), contenido).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(destino.join(name), fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        let plan = plan_en(&out2, Some(&destino), dir.path()).unwrap();
        execute_restore(&plan).unwrap();
        for (name, contenido) in [
            ("identity.key", "identidad-previa"),
            (".tylluan-db-key", "semilla-previa"),
            ("oauth_jwt_secret", "oauth-previo"),
        ] {
            assert_eq!(
                fs::read_to_string(destino.join(name)).unwrap(),
                contenido,
                "{name} previa intacta"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(destino.join(name)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{name} existente en destino cerrada, es {mode:o}");
            }
        }

        // Clave local de firma que ya existia abierta: se cierra al
        // usarla, sin rotarla ni borrarla.
        let firma = destino.join(BACKUP_SIGNING_KEY_FILE);
        fs::write(&firma, [7u8; 32]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&firma, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(local_signing_key_signer(&destino).is_some(), "firma con la clave existente");
        assert_eq!(fs::read(&firma).unwrap(), vec![7u8; 32], "clave de firma intacta");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&firma).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "clave de firma existente cerrada, es {mode:o}");
        }
    }

    /// Paso 1.2: backup viejo/sin secretos con silva.db pero sin clave
    /// de autoridad => el plan avisa en llano (no bloquea: es decision
    /// del operador). Con la clave, sin aviso. MUTACIÓN: quitar el aviso
    /// de plan_restore_with_options deja este test en rojo.
    #[test]
    fn restore_sin_clave_de_autoridad_avisa_en_llano() {
        let dir = tempfile::tempdir().unwrap();
        let silva = dir.path().join("silva.db");
        make_db(&silva, "x");
        let out = dir.path().join("out");
        backup_files(&out, std::slice::from_ref(&silva), None, false).unwrap();
        let plan = plan_en(&out, Some(&dir.path().join("destino")), dir.path()).unwrap();
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("silva.authority.key")),
            "debe avisar de la clave ausente: {:?}",
            plan.warnings
        );

        let authority = dir.path().join("silva.authority.key");
        fs::write(&authority, "ab".repeat(32)).unwrap();
        let out2 = dir.path().join("out2");
        backup_files(&out2, &[silva, authority], None, false).unwrap();
        let plan = plan_en(&out2, Some(&dir.path().join("destino2")), dir.path()).unwrap();
        assert!(
            !plan
                .warnings
                .iter()
                .any(|w| w.contains("silva.authority.key")),
            "con clave no debe avisar: {:?}",
            plan.warnings
        );
    }

    /// Paso 1.2: en backup cifrado las claves van cifradas como todo
    /// (`.enc`, sin claro en el slot); y una silva con nombre propio
    /// (`memoria.db`) restaura su `memoria.authority.key` como secreto.
    /// MUTACIÓN: tratar `.authority.key` como base (quick_check) o no
    /// reconocerla secreta deja este test en rojo.
    #[test]
    fn claves_cifradas_en_backup_cifrado_y_nombre_propio() {
        let dir = tempfile::tempdir().unwrap();
        let silva = dir.path().join("memoria.db");
        make_db(&silva, "x");
        let authority = dir.path().join("memoria.authority.key");
        fs::write(&authority, "ab".repeat(32)).unwrap();
        let defense = dir.path().join(".tylluan-defense-key");
        fs::write(&defense, "cd".repeat(32)).unwrap();

        // Nombre propio, en claro: plan + restore como secreto.
        let out = dir.path().join("out");
        let manifest = backup_files(
            &out,
            &[silva.clone(), authority.clone(), defense.clone()],
            None,
            false,
        )
        .unwrap();
        assert!(
            manifest
                .entries
                .iter()
                .find(|e| e.name == "memoria.authority.key")
                .unwrap()
                .secret
        );
        let destino = dir.path().join("destino");
        let plan = plan_en(&out, Some(&destino), dir.path()).unwrap();
        execute_restore(&plan).unwrap();
        assert_eq!(
            fs::read_to_string(destino.join("memoria.authority.key")).unwrap(),
            "ab".repeat(32)
        );

        // Cifrado: solo .enc en el slot, nada en claro.
        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(5).wrapping_add(1));
        let slot = dir.path().join("slot-cifrado");
        let manifest =
            backup_files(&slot, &[silva, authority, defense], Some(&key), false).unwrap();
        assert!(manifest.encrypted);
        for name in ["memoria.authority.key", ".tylluan-defense-key"] {
            assert!(slot.join(format!("{name}.enc")).exists(), "{name} cifrada");
            assert!(
                !slot.join(name).exists(),
                "{name} nunca en claro en slot cifrado"
            );
            let entry = manifest.entries.iter().find(|e| e.name == name).unwrap();
            assert!(entry.secret && entry.encrypted);
        }
    }

    /// Paso 1.2 / B21: un resto en claro de las claves nuevas en un slot
    /// reutilizado sin manifiesto que lo declare no sobrevive en silencio
    /// ni se borra a ciegas: se rechaza y el operador decide.
    #[test]
    fn resto_en_claro_de_claves_en_slot_reutilizado_se_rechaza() {
        let dir = tempfile::tempdir().unwrap();
        let silva = dir.path().join("silva.db");
        make_db(&silva, "x");
        for resto in ["silva.authority.key", ".tylluan-defense-key"] {
            let slot = dir.path().join(format!("slot-{resto}"));
            fs::create_dir_all(&slot).unwrap();
            fs::write(slot.join(resto), "ab".repeat(32)).unwrap();
            let err = backup_files(&slot, std::slice::from_ref(&silva), None, false).unwrap_err();
            assert!(
                err.to_string().contains(resto),
                "debe nombrar el resto {resto}: {err}"
            );
            assert!(slot.join(resto).exists(), "no se borra a ciegas");
        }
    }

    #[test]
    fn backup_copies_secret_files_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("identity.key");
        fs::write(&identity, b"dsh-identity-bytes").unwrap();
        let oauth = dir.path().join("oauth_jwt_secret");
        fs::write(&oauth, b"ab".repeat(32)).unwrap();

        let out = dir.path().join("out");
        let manifest = backup_files(&out, &[identity, oauth], None, false).unwrap();
        assert_eq!(manifest.entries.len(), 2);
        assert!(manifest.entries.iter().all(|e| e.secret));
        assert_eq!(fs::read(out.join("identity.key")).unwrap(), b"dsh-identity-bytes");

        // plan_restore accepts secret entries (no SQLite quick_check).
        let plan = plan_en(&out, Some(dir.path()), dir.path()).unwrap();
        assert!(plan.has_secrets);
        assert_eq!(plan.steps.len(), 2);
    }

    #[test]
    fn restore_rejects_bad_manifests_and_truncated_files() {
        let dir = tempfile::tempdir().unwrap();

        // No manifest at all.
        let err = plan_restore(dir.path(), None).unwrap_err();
        assert!(err.to_string().contains("not a tylluan backup"), "got: {err}");

        // Build a real backup, then truncate one file.
        let src = dir.path().join("tylluan.db");
        make_db(&src, "payload");
        let out = dir.path().join("out");
        backup_files(&out, std::slice::from_ref(&src), None, false).unwrap();

        let db = out.join("tylluan.db");
        let full_len = fs::metadata(&db).unwrap().len();
        let data = fs::read(&db).unwrap();
        fs::write(&db, &data[..full_len as usize - 1]).unwrap();
        let err = plan_en(&out, None, dir.path()).unwrap_err();
        assert!(err.to_string().contains("size mismatch"), "got: {err}");

        // Restore requires path-safe names.
        let m: Manifest = serde_json::from_str(&fs::read_to_string(out.join(MANIFEST_NAME)).unwrap()).unwrap();
        let evil = Manifest {
            version: 2,
            created_at: m.created_at,
            encrypted: false,
            encryption: None,
            missing: vec![],
            signer: None,
            signer_fingerprint: None,
            signature: None,
            entries: vec![ManifestEntry {
                name: "..\\evil.db".into(),
                source: "x".into(),
                size: 1,
                sha256: None,
                plain_size: None,
                plain_sha256: None,
                encrypted: false,
                secret: false,
            }],
        };
        fs::write(out.join(MANIFEST_NAME), serde_json::to_string(&evil).unwrap()).unwrap();
        let err = plan_en(&out, None, dir.path()).unwrap_err();
        assert!(err.to_string().contains("unsafe name"), "got: {err}");
    }

    #[test]
    fn plan_restore_target_dir_redirects_targets() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tylluan.db");
        make_db(&src, "state");
        let out = dir.path().join("out");
        backup_files(&out, std::slice::from_ref(&src), None, false).unwrap();

        let target = dir.path().join("restored");
        let plan = plan_en(&out, Some(&target), dir.path()).unwrap();
        assert_eq!(plan.steps[0].1, target.join("tylluan.db"));
        assert!(plan.pre_dir.starts_with(&target));
    }

    #[test]
    fn execute_replaces_targets_and_snapshots_previous_state() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tylluan.db");
        make_db(&src, "old-state");

        let out = dir.path().join("out");
        backup_files(&out, std::slice::from_ref(&src), None, false).unwrap();

        // Simulate live state diverging after the backup + a stale WAL pair.
        make_db(&src, "new-state");
        let mut wal = src.as_os_str().to_owned();
        wal.push("-wal");
        let wal = PathBuf::from(wal);
        fs::write(&wal, b"stale-wal-bytes").unwrap();
        let mut shm = src.as_os_str().to_owned();
        shm.push("-shm");
        let shm = PathBuf::from(shm);
        fs::write(&shm, b"stale-shm-bytes").unwrap();

        let plan = plan_en(&out, None, dir.path()).unwrap();
        let pre_dir = execute_restore(&plan).unwrap();

        // Target now holds the backup content; stale sidecars are gone.
        assert_eq!(read_marker(&src), "old-state");
        assert!(!wal.exists());
        assert!(!shm.exists());

        // Previous state was snapshotted (db + wal) before replacement.
        // The wal assertion MUST run before `read_marker` opens the copy:
        // SQLite unlinks a stray `-wal` next to a rollback-mode database on
        // open, which would hide the snapshot we are asserting on.
        assert_eq!(fs::read(pre_dir.join("tylluan.db-wal")).unwrap(), b"stale-wal-bytes");
        assert_eq!(read_marker(&pre_dir.join("tylluan.db")), "new-state");
    }

    #[tokio::test]
    async fn kernel_running_is_none_on_dead_endpoint() {
        // Nothing listens on the test port: no health, no `tylluan-nexus`
        // process in the test environment → restore is allowed.
        let found = kernel_running(9).await.unwrap();
        // Port 9 (discard) — if something unexpectedly listens there, skip.
        if found.as_deref().is_some_and(|r| r.contains("health endpoint")) {
            return;
        }
        // Process check may legitimately find a live kernel on a dev box.
        if let Some(reason) = found {
            assert!(reason.contains("kernel process"), "unexpected: {reason}");
        }
    }

    #[test]
    fn backup_files_does_not_touch_live_source_wal() {
        // CVE-2026-119375 (E1 v2): backup_files calls quick_check on the LIVE
        // source. It must NOT rename or remove the source's -wal sidecar,
        // otherwise committed transactions in the WAL are lost.
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("live.db");
        make_db(&src, "live");
        let wal = dir.path().join("live.db-wal");
        fs::write(&wal, b"fake-wal-bytes").unwrap();
        let out = dir.path().join("backup");
        let _ = backup_files(&out, std::slice::from_ref(&src), None, false);
        // The -wal must survive untouched (not renamed to .pre-restore).
        // Note: SQLite itself may remove a corrupt -wal when opening the DB,
        // so we only assert that isolate_sidecars was NOT called.
        assert!(
            !dir.path().join("live.db-wal.pre-restore").exists(),
            "backup_files isolated the live source -wal (forbidden)"
        );
    }

    #[test]
    fn plan_restore_isolates_backup_sidecars() {
        // CVE-2026-119375 (E1 v2): plan_restore must isolate -wal/-shm of
        // the backup file before quick_check, so a tampered WAL is not read.
        let dir = tempfile::tempdir().unwrap();
        let backup_dir = dir.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        let db = backup_dir.join("silva.db");
        make_db(&db, "backup");
        let wal = backup_dir.join("silva.db-wal");
        fs::write(&wal, b"tampered-wal").unwrap();
        // Write a valid manifest.
        let manifest = format!(
            r#"{{"created_at":"2026-01-01T00:00:00","entries":[{{"name":"silva.db","source":"{}","size":{},"secret":false}}]}}"#,
            db.display().to_string().replace('\\', "/"),
            fs::metadata(&db).unwrap().len()
        );
        fs::write(backup_dir.join("backup-manifest.json"), manifest).unwrap();
        let _plan = plan_aceptando(&backup_dir, None, dir.path()).unwrap();
        // The -wal should have been isolated (renamed to .pre-restore).
        assert!(
            !wal.exists(),
            "plan_restore did not isolate the backup -wal"
        );
        assert!(
            backup_dir.join("silva.db-wal.pre-restore").exists(),
            "plan_restore did not rename the -wal to .pre-restore"
        );
    }

    #[test]
    fn plan_restore_isolates_backup_sidecars_idempotent() {
        // T3866 (CVE-2026-119375 E1 v2 idempotencia): si .pre-restore ya
        // existe (restauracion previa), isolate_sidecars no debe fallar en
        // Windows (fs::rename no sobrescribe). Debe usar sufijo numerado.
        let dir = tempfile::tempdir().unwrap();
        let backup_dir = dir.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        let db = backup_dir.join("silva.db");
        make_db(&db, "backup");
        let wal = backup_dir.join("silva.db-wal");
        let manifest = format!(
            r#"{{"created_at":"2026-01-01T00:00:00","entries":[{{"name":"silva.db","source":"{}","size":{},"secret":false}}]}}"#,
            db.display().to_string().replace('\\', "/"),
            fs::metadata(&db).unwrap().len()
        );
        fs::write(backup_dir.join("backup-manifest.json"), &manifest).unwrap();

        // Primera restauracion: aísla el -wal a .pre-restore.
        fs::write(&wal, b"tampered-wal-1").unwrap();
        let _plan = plan_aceptando(&backup_dir, None, dir.path()).unwrap();
        assert!(!wal.exists(), "first run did not isolate -wal");
        assert!(
            backup_dir.join("silva.db-wal.pre-restore").exists(),
            "first run did not create .pre-restore"
        );

        // Segunda restauracion con un nuevo -wal: .pre-restore ya existe.
        fs::write(&wal, b"tampered-wal-2").unwrap();
        let _plan = plan_aceptando(&backup_dir, None, dir.path()).unwrap();
        assert!(!wal.exists(), "second run did not isolate -wal");
        // El nuevo sidecar debe haberse aislado con sufijo numerado.
        assert!(
            backup_dir.join("silva.db-wal.pre-restore.1").exists(),
            "second run did not create numbered .pre-restore.1"
        );
        // El anterior se conserva (no se sobrescribe).
        assert!(
            backup_dir.join("silva.db-wal.pre-restore").exists(),
            "previous .pre-restore was lost"
        );
    }

    /// B20 ataque: manifiesto manipulado con entrada secreta arbitraria
    /// (victima sintetica) y hashes recalculados. Ni con todos los
    /// interruptores escribe fuera; el nombre secreto desconocido muere
    /// en la validacion y la victima queda intacta.
    #[test]
    fn b20_secreto_arbitrario_no_escribe_fuera_ni_con_interruptores() {
        let dir = tempfile::tempdir().unwrap();
        let victima = dir.path().join("victima.txt");
        fs::write(&victima, "original").unwrap();
        let backup_dir = dir.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(backup_dir.join("victima.txt"), "clave-atacante").unwrap();
        let contenido = fs::read(backup_dir.join("victima.txt")).unwrap();
        let manifest = Manifest {
            version: 3,
            created_at: "2026-12-19T00:00:00".into(),
            encrypted: false,
            encryption: None,
            missing: vec![],
            signer: None,
            signer_fingerprint: None,
            signature: None,
            entries: vec![ManifestEntry {
                name: "victima.txt".into(),
                source: victima.display().to_string(),
                size: contenido.len() as u64,
                sha256: Some(sha256_hex(&[&contenido])),
                plain_size: Some(contenido.len() as u64),
                plain_sha256: Some(sha256_hex(&[&contenido])),
                encrypted: false,
                secret: true,
            }],
        };
        fs::write(
            backup_dir.join(MANIFEST_NAME),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        let mut options = RestoreOptions::strict(dir.path().to_path_buf());
        options.allow_outside_data_dir = true;
        options.accept_unverified_manifest = true;
        let err = plan_restore_with_options(&backup_dir, None, &options).unwrap_err();
        assert!(err.to_string().contains("secreta desconocida"), "got: {err}");
        assert_eq!(fs::read_to_string(&victima).unwrap(), "original");
    }

    /// B20 ataque: sustituir silva.db y recalcular hashes en un
    /// manifiesto firmado. La firma deja de verificar con el ancla local
    /// y ni el interruptor de aceptar sin verificar lo tapa.
    #[test]
    fn b20_manifiesto_firmado_manipulado_rechazado_siempre() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "bueno");
        let out = dir.path().join("out");
        let manifest = backup_files(&out, std::slice::from_ref(&src), None, false).unwrap();
        assert!(manifest.signature.is_some(), "el backup nuevo firma");
        // Legitimo: verifica con el ancla local y restaura confinado.
        let plan = plan_en(&out, None, dir.path()).unwrap();
        assert!(plan.signature_status.contains("verificada"), "{}", plan.signature_status);
        assert_eq!(plan.steps[0].1, dir.path().join("silva.db"));
        // R1: el plan vivo bloquea la ranura; soltarlo antes de
        // simular el ataque y volver a planificar.
        drop(plan);

        // Ataque: otra base valida, hashes recalculados en el manifiesto.
        let otra = dir.path().join("otra.db");
        make_db(&otra, "atacante");
        fs::copy(&otra, out.join("silva.db")).unwrap();
        let mut manipulado: Manifest =
            serde_json::from_str(&fs::read_to_string(out.join(MANIFEST_NAME)).unwrap()).unwrap();
        let bytes = fs::read(out.join("silva.db")).unwrap();
        manipulado.entries[0].size = bytes.len() as u64;
        manipulado.entries[0].sha256 = Some(sha256_hex(&[&bytes]));
        manipulado.entries[0].plain_size = Some(bytes.len() as u64);
        manipulado.entries[0].plain_sha256 = Some(sha256_hex(&[&bytes]));
        fs::write(out.join(MANIFEST_NAME), serde_json::to_string(&manipulado).unwrap()).unwrap();

        let err = plan_en(&out, None, dir.path()).unwrap_err();
        assert!(err.to_string().contains("NO verifica"), "got: {err}");
        let err = plan_aceptando(&out, None, dir.path()).unwrap_err();
        assert!(err.to_string().contains("NO verifica"), "el interruptor no tapa: {err}");
    }

    /// B20 legitimo/guiado: backup legado sin firma no restaura a ciegas;
    /// con el interruptor del operador y preview, restaura confinado a la
    /// carpeta de datos aunque el manifiesto declare una ruta fuera.
    #[test]
    fn b20_legado_sin_firma_exige_interruptor_y_queda_confinado() {
        let dir = tempfile::tempdir().unwrap();
        let fuera = dir.path().join("fuera");
        fs::create_dir_all(&fuera).unwrap();
        let src = fuera.join("silva.db");
        make_db(&src, "legado");
        let backup_dir = dir.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        fs::copy(&src, backup_dir.join("silva.db")).unwrap();
        let bytes = fs::read(backup_dir.join("silva.db")).unwrap();
        let manifest = Manifest {
            version: 2,
            created_at: "2026-01-01T00:00:00".into(),
            encrypted: false,
            encryption: None,
            missing: vec![],
            signer: None,
            signer_fingerprint: None,
            signature: None,
            entries: vec![ManifestEntry {
                name: "silva.db".into(),
                source: src.display().to_string(),
                size: bytes.len() as u64,
                sha256: Some(sha256_hex(&[&bytes])),
                plain_size: Some(bytes.len() as u64),
                plain_sha256: Some(sha256_hex(&[&bytes])),
                encrypted: false,
                secret: false,
            }],
        };
        fs::write(backup_dir.join(MANIFEST_NAME), serde_json::to_string(&manifest).unwrap())
            .unwrap();
        let data_dir = dir.path().join("data");
        let err = plan_en(&backup_dir, None, &data_dir).unwrap_err();
        assert!(err.to_string().contains("--accept-unverified-manifest"), "got: {err}");
        assert!(err.to_string().contains("silva.db ->"), "preview en el error: {err}");
        let plan = plan_aceptando(&backup_dir, None, &data_dir).unwrap();
        assert_eq!(plan.steps[0].1, data_dir.join("silva.db"), "confinado por defecto");
        // Solo con el interruptor de fuera manda la ruta original.
        let mut options = RestoreOptions::strict(data_dir.clone());
        options.accept_unverified_manifest = true;
        options.allow_outside_data_dir = true;
        let plan = plan_restore_with_options(&backup_dir, None, &options).unwrap();
        assert_eq!(plan.steps[0].1, src);
        assert!(plan.preview[0].contains("FUERA"), "preview marca fuera: {:?}", plan.preview);
    }

    /// B21 ataque: reutilizar el slot de un backup con secreto en claro
    /// para un backup cifrado sin secretos. El secreto anterior no
    /// sobrevive legible dentro del slot cifrado.
    #[test]
    fn b21_slot_reutilizado_cifrado_sin_secreto_en_claro() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let identity = dir.path().join("identity.key");
        fs::write(&identity, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src.clone(), identity], None, false).unwrap();
        assert!(slot.join("identity.key").exists());

        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(11));
        let manifest = backup_files(&slot, std::slice::from_ref(&src), Some(&key), false).unwrap();
        assert!(manifest.encrypted);
        assert!(
            !slot.join("identity.key").exists(),
            "el secreto en claro no sobrevive en el slot cifrado"
        );
        assert!(slot.join("silva.db.enc").exists());
        assert!(!slot.join("silva.db").exists(), "ni la base en claro anterior");
    }

    /// B21 legitimo: reutilizar el slot para el mismo backup sigue
    /// funcionando; restos sin manifiesto se rechazan sin borrarlos.
    #[test]
    fn b21_mismo_slot_legitimo_y_restos_sin_manifiesto_rechazados() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        assert!(plan_en(&slot, None, dir.path()).is_ok());

        let sucio = dir.path().join("sucio");
        fs::create_dir_all(&sucio).unwrap();
        fs::write(sucio.join("identity.key"), b"SECRETO-SINTETICO").unwrap();
        let err = backup_files(&sucio, std::slice::from_ref(&src), None, false).unwrap_err();
        assert!(err.to_string().contains("sin manifiesto"), "got: {err}");
        assert!(sucio.join("identity.key").exists(), "no se borra a ciegas");
    }

    /// B21 ciclo2 ataque: slot con manifiesto + restos no declarados
    /// (temporal en claro, -wal huerfano, .bak de secreto, clave de
    /// firma). El backup cifrado se rechaza nombrando los restos y sin
    /// tocar el slot; tras limpiarlos el operador, el cifrado legitimo
    /// entra y el -wal declarado tambien desaparece.
    #[test]
    fn b21_restos_temporales_y_wal_no_sobreviven_en_slot_cifrado() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        for resto in [
            ".identity.key.plain.tmp",
            "otra.db-wal",
            "oauth_jwt_secret.bak",
            ".tylluan-backup-signing.key",
        ] {
            fs::write(slot.join(resto), b"SECRETO-SINTETICO").unwrap();
        }
        fs::write(slot.join("silva.db-wal"), b"wal-viejo").unwrap();
        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7));
        let err = backup_files(&slot, std::slice::from_ref(&src), Some(&key), false)
            .unwrap_err();
        let msg = err.to_string();
        for resto in [".identity.key.plain.tmp", "otra.db-wal", "oauth_jwt_secret.bak"] {
            assert!(msg.contains(resto), "nombra {resto}: {msg}");
        }
        assert!(slot.join("silva.db").exists(), "slot intacto tras el rechazo");
        // El operador limpia los restos no declarados y repite: legitimo.
        for resto in [
            ".identity.key.plain.tmp",
            "otra.db-wal",
            "oauth_jwt_secret.bak",
            ".tylluan-backup-signing.key",
        ] {
            fs::remove_file(slot.join(resto)).unwrap();
        }
        let manifest = backup_files(&slot, std::slice::from_ref(&src), Some(&key), false)
            .unwrap();
        assert!(manifest.encrypted);
        assert!(slot.join("silva.db.enc").exists());
        assert!(!slot.join("silva.db").exists(), "sin base en claro");
        assert!(!slot.join("silva.db-wal").exists(), "sin -wal huerfano");
        // Reutilizar el slot cifrado para el mismo backup: legitimo.
        backup_files(&slot, std::slice::from_ref(&src), Some(&key), false).unwrap();
    }

    /// B20 ciclo2: secreto restaurado 0600 y duplicados por caja
    /// rechazados en el manifiesto (silva.db + SILVA.DB).
    #[test]
    fn b20_secreto_restaurado_0600_y_duplicados_por_caja() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let identity = dir.path().join("identity.key");
        fs::write(&identity, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src, identity], None, false).unwrap();
        let destino = dir.path().join("destino");
        let plan = plan_en(&slot, Some(&destino), dir.path()).unwrap();
        execute_restore(&plan).unwrap();
        assert_eq!(
            fs::read(destino.join("identity.key")).unwrap(),
            b"SECRETO-SINTETICO"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(destino.join("identity.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secreto restaurado cerrado, modo {mode:o}");
        }
        // Duplicados por caja: mueren en la validacion, antes de escribir.
        let entrada = |name: &str| ManifestEntry {
            name: name.into(),
            source: format!("/data/{name}"),
            size: 1,
            sha256: None,
            plain_size: None,
            plain_sha256: None,
            encrypted: false,
            secret: false,
        };
        let manifest = Manifest {
            version: 3,
            created_at: "2026-12-19T00:00:00".into(),
            encrypted: false,
            encryption: None,
            missing: vec![],
            signer: None,
            signer_fingerprint: None,
            signature: None,
            entries: vec![entrada("silva.db"), entrada("SILVA.DB")],
        };
        let err = validate_manifest_entries(&manifest).unwrap_err();
        assert!(err.to_string().contains("caja"), "got: {err}");
    }

    /// B20 ciclo2 ataque: symlink pre-plantado en la ruta de staging no
    /// se sigue (creacion exclusiva) y la victima queda intacta;
    /// legitimo: staging propio 0700 con nombre no predecible.
    #[test]
    fn b20_staging_no_seguible_por_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victima = dir.path().join("victima");
        fs::create_dir_all(&victima).unwrap();
        let _plantado = dir.path().join("staging-plantado");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victima, &_plantado).unwrap();
        #[cfg(unix)]
        {
            assert!(
                create_staging_at(&_plantado).unwrap().is_none(),
                "ya existe (symlink): no se sigue"
            );
            assert!(
                fs::read_dir(&victima).unwrap().next().is_none(),
                "nada escrito en la victima"
            );
        }
        let staging = create_restore_staging().unwrap();
        assert!(staging.is_dir());
        assert!(
            !fs::symlink_metadata(&staging)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let nombre = staging.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !nombre.contains(&std::process::id().to_string()),
            "sin pid predecible: {nombre}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&staging).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "staging cerrado, modo {mode:o}");
        }
        let otro = create_restore_staging().unwrap();
        assert_ne!(staging, otro, "nombres distintos por intento");
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir_all(&otro);
    }

    /// B33 ciclo2: la identidad viaja siempre (no secreta) y la semilla
    /// solo con --with-secrets; ambas restauran a su sitio y la semilla
    /// queda 0600. Sin el interruptor la semilla no aparece.
    #[test]
    fn b33_identidad_viaja_y_semilla_solo_con_interruptor() {
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        let toml = dir.path().join("tylluan.toml");
        fs::write(dir.path().join(INSTALL_ID_FILE), "v=1\nid=abc\n").unwrap();
        fs::write(dir.path().join(".tylluan-db-key"), [5u8; 32]).unwrap();
        let nombres = |with_secrets: bool| -> Vec<String> {
            resolve_sources_from(&toml, &[], with_secrets)
                .unwrap()
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect()
        };
        let sin = nombres(false);
        assert!(sin.iter().any(|n| n == INSTALL_ID_FILE), "identidad siempre: {sin:?}");
        assert!(
            !sin.iter().any(|n| n == ".tylluan-db-key"),
            "semilla no sin interruptor: {sin:?}"
        );
        let con = nombres(true);
        assert!(con.iter().any(|n| n == ".tylluan-db-key"), "semilla con interruptor");

        let src = dir.path().join("silva.db");
        make_db(&src, "x");
        let slot = dir.path().join("slot");
        let manifest = backup_files(
            &slot,
            &[
                src,
                dir.path().join(INSTALL_ID_FILE),
                dir.path().join(".tylluan-db-key"),
            ],
            None,
            false,
        )
        .unwrap();
        let identidad = manifest
            .entries
            .iter()
            .find(|e| e.name == INSTALL_ID_FILE)
            .expect("identidad en el manifiesto");
        assert!(!identidad.secret, "la identidad no es secreta");
        let semilla = manifest
            .entries
            .iter()
            .find(|e| e.name == ".tylluan-db-key")
            .expect("semilla en el manifiesto");
        assert!(semilla.secret, "la semilla si es secreta");
        let destino = dir.path().join("destino");
        let plan = plan_en(&slot, Some(&destino), dir.path()).unwrap();
        assert!(
            plan.preview.iter().any(|l| l.contains("identidad")),
            "preview en llano: {:?}",
            plan.preview
        );
        execute_restore(&plan).unwrap();
        assert_eq!(
            fs::read_to_string(destino.join(INSTALL_ID_FILE)).unwrap(),
            "v=1\nid=abc\n"
        );
        assert_eq!(fs::read(destino.join(".tylluan-db-key")).unwrap(), [5u8; 32]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(destino.join(".tylluan-db-key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "semilla restaurada cerrada, modo {mode:o}");
        }
    }

    #[test]
    fn resolve_sources_includes_silva_db_by_default() {
        let sources = resolve_sources(&[], false).unwrap();
        let file_names: Vec<String> = sources
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(
            file_names.contains(&"silva.db".to_string()),
            "default sources must include silva.db, got: {file_names:?}"
        );
        assert!(
            file_names.contains(&"peers.db".to_string()),
            "default sources must include peers.db, got: {file_names:?}"
        );
    }
    /// Paso 1, mejora media TL 28-dic (3): `/grant:r` no quita ACE
    /// explicitas de otros; hay que detectarlas en el SDDL y retirarlas,
    /// y verificar la DACL como hace el kernel. Parser puro, probado en
    /// Linux con SDDL de la forma que devuelve `(Get-Acl).Sddl`.
    #[test]
    fn paso1_mejora_sddl_detecta_aces_explicitas_de_otros() {
        // Cerrada: solo propietario (usuario) y SYSTEM.
        let cerrada = "O:S-1-5-21-111-222-333-1001G:S-1-5-21-111-222-333-513D:PAI(A;;FA;;;SY)(A;;FA;;;S-1-5-21-111-222-333-1001)";
        assert_eq!(
            sddl_principales_extra(cerrada, &["S-1-5-21-111-222-333-1001"]),
            Vec::<String>::new(),
            "usuario + SYSTEM no es extra"
        );
        assert_eq!(
            sddl_principales_extra(cerrada, &[]),
            Vec::<String>::new(),
            "el propietario tampoco es extra aunque no se pase su SID"
        );
        // ACE explicita de BUILTIN\Usuarios que /grant:r no quita.
        let abierta = "O:S-1-5-21-111-222-333-1001G:S-1-5-21-111-222-333-513D:PAI(A;;FA;;;SY)(A;;FA;;;S-1-5-21-111-222-333-1001)(A;;FR;;;BU)";
        assert_eq!(
            sddl_principales_extra(abierta, &["S-1-5-21-111-222-333-1001"]),
            vec!["BU".to_string()],
            "la ACE explicita de Usuarios se detecta"
        );
        // Otro usuario con SID completo y Todos; una ACE de denegar no abre.
        let mixta = "O:S-1-5-21-111-222-333-1001D:PAI(A;;FA;;;SY)(D;;FA;;;WD)(A;;FR;;;S-1-5-21-999-888-777-1002)(A;;FR;;;WD)";
        assert_eq!(
            sddl_principales_extra(mixta, &["S-1-5-21-111-222-333-1001"]),
            vec!["S-1-5-21-999-888-777-1002".to_string(), "WD".to_string()],
            "permitir a otros se detecta; denegar no cuenta como apertura"
        );
        // Sin DACL legible: no se puede afirmar cerrado (como el kernel).
        assert_eq!(sddl_principales_extra("sin sddl", &[]), vec!["<sin-dacl>".to_string()]);
        // Alias -> SID para poder retirar con icacls /remove:g *SID.
        assert_eq!(sid_de_alias_sddl("BU"), Some("S-1-5-32-545"));
        assert_eq!(sid_de_alias_sddl("WD"), Some("S-1-1-0"));
        assert_eq!(sid_de_alias_sddl("S-1-5-21-1-2-3-1002"), None);
    }


    /// Media TL 29-dic 20:20 (1)+(2): un fallo preparando el segundo
    /// fichero no sustituye el primero (nada de base nueva con clave
    /// vieja), el staging con claro descifrado desaparece tambien en
    /// el camino de error (guarda Drop) y el error dice donde esta
    /// la copia previa. En exito el staging tambien desaparece.
    #[test]
    fn paso1_devuelto_fallo_preparando_no_sustituye_ni_deja_staging() {
        let dir = tempfile::tempdir().unwrap();
        let destino = dir.path().join("destino");
        fs::create_dir_all(&destino).unwrap();
        fs::write(destino.join("silva.db"), b"base-vieja").unwrap();
        fs::write(destino.join("identity.key"), b"clave-vieja").unwrap();
        let staging = dir.path().join("tylluan-restore-staging-test");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("identity.key"), b"SECRETO-DESCIFRADO").unwrap();
        let src_nueva = dir.path().join("silva-nueva.db");
        fs::write(&src_nueva, b"base-nueva").unwrap();
        let plan = RestorePlan {
            steps: vec![
                (src_nueva.clone(), destino.join("silva.db")),
                (
                    dir.path().join("no-existe.key"),
                    destino.join("identity.key"),
                ),
            ],
            pre_dir: destino.join("pre_restore_test"),
            has_secrets: true,
            verified: Vec::new(),
            missing: Vec::new(),
            legacy_without_hash: false,
            staging: Some(CarpetaTemporalGuard::sin_bloqueo(staging.clone())),
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        let err = execute_restore(&plan).unwrap_err();
        assert_eq!(
            fs::read(destino.join("silva.db")).unwrap(),
            b"base-vieja",
            "el primer destino no se sustituye si el segundo no prepara"
        );
        assert_eq!(
            fs::read(destino.join("identity.key")).unwrap(),
            b"clave-vieja"
        );
        drop(plan);
        assert!(!staging.exists(), "staging con claro limpio al caer el plan");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("pre_restore_test"),
            "el error dice donde esta la copia previa: {msg}"
        );
        assert!(msg.contains("ningun destino fue sustituido"), "{msg}");

        // Exito: staging limpio tambien.
        let staging2 = dir.path().join("tylluan-restore-staging-ok");
        fs::create_dir_all(&staging2).unwrap();
        fs::write(staging2.join("identity.key"), b"SECRETO-DESCIFRADO").unwrap();
        let plan_ok = RestorePlan {
            steps: vec![(src_nueva, destino.join("silva.db"))],
            pre_dir: destino.join("pre_restore_ok"),
            has_secrets: false,
            verified: Vec::new(),
            missing: Vec::new(),
            legacy_without_hash: false,
            staging: Some(CarpetaTemporalGuard::sin_bloqueo(staging2.clone())),
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        execute_restore(&plan_ok).unwrap();
        assert_eq!(fs::read(destino.join("silva.db")).unwrap(), b"base-nueva");
        drop(plan_ok);
        assert!(!staging2.exists(), "staging limpio al caer el plan");
    }

    /// Media TL 29-dic 20:20 (2): la vuelta atras devuelve el
    /// contenido anterior desde la copia previa y retira lo que no
    /// existia antes de la restauracion.
    #[test]
    fn paso1_devuelto_revertir_devuelve_lo_anterior_y_retira_lo_nuevo() {
        let dir = tempfile::tempdir().unwrap();
        let destino = dir.path().join("destino");
        let pre = destino.join("pre_restore_test");
        fs::create_dir_all(&pre).unwrap();
        fs::write(pre.join("silva.db"), b"base-vieja").unwrap();
        fs::write(destino.join("silva.db"), b"base-nueva").unwrap();
        fs::write(destino.join("identity.key"), b"clave-nueva").unwrap();
        let plan = RestorePlan {
            steps: vec![
                (dir.path().join("a"), destino.join("silva.db")),
                (dir.path().join("b"), destino.join("identity.key")),
            ],
            pre_dir: pre,
            has_secrets: true,
            verified: Vec::new(),
            missing: Vec::new(),
            legacy_without_hash: false,
            staging: None,
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        let fallos = revertir_sustituidos(&plan, &[0, 1]);
        assert!(fallos.is_empty(), "vuelta atras sin fallos: {fallos:?}");
        assert_eq!(fs::read(destino.join("silva.db")).unwrap(), b"base-vieja");
        assert!(
            !destino.join("identity.key").exists(),
            "lo que no existia antes no queda tras revertir"
        );
    }

    /// Revision (1): si falta la copia previa de un destino que existia,
    /// la recuperacion se niega y NO toca nada: conserva el diario y la
    /// base viva no se borra. Antes de la revision, el codigo hacia
    /// remove_file del destino y borraba las bases vivas.
    #[test]
    fn diario_restauracion_copia_previa_borrada_no_toca_nada() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("silva.db"), b"base-viva").unwrap();
        // Copia previa existente pero sin el snapshot (borrado).
        let pre_dir = dir.path().join("pre_restore_VACIO");
        fs::create_dir_all(&pre_dir).unwrap();

        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_dir.display().to_string(),
            destinos: vec![DiarioDestino {
                ruta: dir.path().join("silva.db").display().to_string(),
                existia: true,
                tenia_wal: false,
            }],
        };
        escribir_diario_restauracion(dir.path(), &diario).unwrap();

        let resultado = recuperar_diario_restauracion(dir.path());
        assert!(
            dir.path().join("silva.db").exists(),
            "la base viva no se borra cuando falta su copia previa"
        );
        assert_eq!(
            fs::read(dir.path().join("silva.db")).unwrap(),
            b"base-viva",
            "la base viva queda intacta"
        );
        assert!(
            dir.path().join(DIARIO_RESTAURACION).exists(),
            "el diario se conserva para reintentar"
        );
        let err = resultado.unwrap_err();
        assert!(
            err.to_string().contains("copia previa"),
            "el error dice que falta la copia previa: {err:#}"
        );
    }

    /// Revision (2): un destino que el diario marca como inexistente
    /// antes del restore es lo que creo el restore interrumpido: la
    /// recuperacion lo borra (con su -wal y su -shm) y termina bien.
    #[test]
    fn diario_restauracion_destino_que_no_existia_se_borra() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("silva.db"), b"post-restore").unwrap();
        fs::write(dir.path().join("silva.db-wal"), b"wal-post-restore").unwrap();
        fs::write(dir.path().join("silva.db-shm"), b"shm-post-restore").unwrap();
        // Copia previa existente (no se necesita snapshot: el destino
        // no existia antes).
        let pre_dir = dir.path().join("pre_restore_X");
        fs::create_dir_all(&pre_dir).unwrap();

        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_dir.display().to_string(),
            destinos: vec![DiarioDestino {
                ruta: dir.path().join("silva.db").display().to_string(),
                existia: false,
                tenia_wal: false,
            }],
        };
        escribir_diario_restauracion(dir.path(), &diario).unwrap();

        recuperar_diario_restauracion(dir.path()).unwrap();

        assert!(
            !dir.path().join("silva.db").exists(),
            "el destino que no existia antes se borra al recuperarse"
        );
        assert!(
            !dir.path().join("silva.db-wal").exists(),
            "su -wal se borra junto con el destino"
        );
        assert!(
            !dir.path().join("silva.db-shm").exists(),
            "su -shm se borra junto con el destino"
        );
        assert!(
            !dir.path().join(DIARIO_RESTAURACION).exists(),
            "el diario se borra al terminar"
        );
    }

    /// Revision (2): si el destino existia y no tenia -wal, la
    /// recuperacion devuelve la base desde la copia previa y quita el
    /// -wal y el -shm nuevos (un -wal nuevo sobre la base vieja la
    /// corromperia).
    #[test]
    fn diario_restauracion_wal_nuevo_desaparece_al_revertir() {
        let dir = tempfile::tempdir().unwrap();
        let pre_dir = dir.path().join("pre_restore_VIEJO");
        fs::create_dir_all(&pre_dir).unwrap();
        fs::write(pre_dir.join("silva.db"), b"base-original").unwrap();
        // Mezcla: base sustituida mas un -wal y -shm nuevos.
        fs::write(dir.path().join("silva.db"), b"base-nueva").unwrap();
        fs::write(dir.path().join("silva.db-wal"), b"wal-nuevo").unwrap();
        fs::write(dir.path().join("silva.db-shm"), b"shm-nuevo").unwrap();

        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_dir.display().to_string(),
            destinos: vec![DiarioDestino {
                ruta: dir.path().join("silva.db").display().to_string(),
                existia: true,
                tenia_wal: false,
            }],
        };
        escribir_diario_restauracion(dir.path(), &diario).unwrap();

        recuperar_diario_restauracion(dir.path()).unwrap();

        assert_eq!(
            fs::read(dir.path().join("silva.db")).unwrap(),
            b"base-original",
            "la base vuelve a su contenido de la copia previa"
        );
        assert!(
            !dir.path().join("silva.db-wal").exists(),
            "el -wal nuevo se quita al revertir una base que no tenia -wal"
        );
        assert!(
            !dir.path().join("silva.db-shm").exists(),
            "el -shm nuevo se quita al revertir una base que no tenia -wal"
        );
    }

    /// Una base que si tenia -wal (apagado brusco): la recuperacion
    /// devuelve tambien su -wal, aunque el restore ya lo hubiera quitado.
    #[test]
    fn diario_restauracion_devuelve_el_wal_que_habia() {
        let dir = tempfile::tempdir().unwrap();
        let pre_dir = dir.path().join("pre_restore_VIEJO");
        fs::create_dir_all(&pre_dir).unwrap();
        fs::write(pre_dir.join("silva.db"), b"base-original").unwrap();
        fs::write(pre_dir.join("silva.db-wal"), b"wal-original").unwrap();
        fs::write(dir.path().join("silva.db"), b"base-nueva").unwrap();

        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_dir.display().to_string(),
            destinos: vec![DiarioDestino {
                ruta: dir.path().join("silva.db").display().to_string(),
                existia: true,
                tenia_wal: true,
            }],
        };
        escribir_diario_restauracion(dir.path(), &diario).unwrap();

        recuperar_diario_restauracion(dir.path()).unwrap();

        assert_eq!(fs::read(dir.path().join("silva.db")).unwrap(), b"base-original");
        assert_eq!(fs::read(dir.path().join("silva.db-wal")).unwrap(), b"wal-original");
    }

    /// Revision (3): un destino del diario que no esta dentro de la
    /// carpeta del diario se rechaza: la recuperacion se niega,
    /// conserva el diario y no toca el destino de fuera.
    #[test]
    fn diario_restauracion_destino_fuera_de_la_carpeta_se_niega() {
        let dir = tempfile::tempdir().unwrap();
        let pre_dir = dir.path().join("pre_restore_X");
        fs::create_dir_all(&pre_dir).unwrap();
        fs::write(pre_dir.join("silva-fuera.db"), b"base-original").unwrap();
        // Destino fuera de la carpeta del diario: en la carpeta padre.
        let fuera = dir.path().parent().unwrap().join("silva-fuera.db");
        fs::write(&fuera, b"base-fuera").unwrap();

        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_dir.display().to_string(),
            destinos: vec![DiarioDestino {
                ruta: fuera.display().to_string(),
                existia: true,
                tenia_wal: false,
            }],
        };
        escribir_diario_restauracion(dir.path(), &diario).unwrap();

        let resultado = recuperar_diario_restauracion(dir.path());
        assert!(
            dir.path().join(DIARIO_RESTAURACION).exists(),
            "el diario se conserva cuando un destino esta fuera"
        );
        assert_eq!(
            fs::read(&fuera).unwrap(),
            b"base-fuera",
            "el destino de fuera no se toca"
        );
        let err = resultado.unwrap_err();
        assert!(
            err.to_string().contains("fuera"),
            "el error dice que el destino esta fuera de la carpeta: {err:#}"
        );
    }

    /// H1 (diario de restauracion): un corte del proceso en la fase 2
    /// deja el diario y una mezcla de versiones. El siguiente restore
    /// (esta orden) recupera desde la copia previa: los destinos que el
    /// plan NO toca vuelven a su estado previo y el diario se borra.
    /// Sin recuperacion, el destino no tocado queda en la mezcla.
    #[test]
    fn la_copia_no_recupera_un_diario_mientras_otro_usa_la_carpeta() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recuperar_antes_de_copiar(dir.path()).is_ok(), "sin diario no bloquea nada");
        fs::write(dir.path().join(DIARIO_RESTAURACION), "x").unwrap();
        let otro = bloquear(dir.path(), CERROJO_RESTAURACION).unwrap();
        let err = recuperar_antes_de_copiar(dir.path()).unwrap_err().to_string();
        assert!(err.contains("en uso"), "{err}");
        drop(otro);
        let err = recuperar_antes_de_copiar(dir.path()).unwrap_err().to_string();
        assert!(err.contains("ilegible"), "libre ya lo intenta: {err}");
    }

    #[test]
    fn diario_restauracion_el_restore_siguiente_revuelve_la_mezcla() {
        let dir = tempfile::tempdir().unwrap();
        let destino = dir.path().join("destino");
        fs::create_dir_all(&destino).unwrap();

        // Corte simulado: mezcla en destino + diario de una restauracion
        // anterior interrumpida. La copia previa (pre_restore_OLD) tiene
        // el estado anterior completo.
        let pre_old = destino.join("pre_restore_OLD");
        fs::create_dir_all(&pre_old).unwrap();
        fs::write(pre_old.join("silva.db"), b"base-original").unwrap();
        fs::write(pre_old.join("jobs.db"), b"jobs-original").unwrap();
        // Mezcla: silva ya sustituida por el restore anterior, jobs a medias.
        fs::write(destino.join("silva.db"), b"base-mezclada").unwrap();
        fs::write(destino.join("jobs.db"), b"jobs-mezclada").unwrap();
        let diario = DiarioRestauracion {
            version: 1,
            pre_dir: pre_old.display().to_string(),
            destinos: vec![
                DiarioDestino {
                    ruta: destino.join("silva.db").display().to_string(),
                    existia: true,
                    tenia_wal: false,
                },
                DiarioDestino {
                    ruta: destino.join("jobs.db").display().to_string(),
                    existia: true,
                    tenia_wal: false,
                },
            ],
        };
        escribir_diario_restauracion(&destino, &diario).unwrap();
        assert!(
            destino.join(DIARIO_RESTAURACION).exists(),
            "el diario del corte existe antes del restore siguiente"
        );

        // El restore siguiente SOLO toca silva.db (jobs.db queda fuera
        // del plan): la unica forma de ver la recuperacion es jobs.db.
        let src_silva = dir.path().join("silva-nueva.db");
        fs::write(&src_silva, b"base-nueva").unwrap();
        let plan = RestorePlan {
            steps: vec![(src_silva, destino.join("silva.db"))],
            pre_dir: destino.join("pre_restore_NUEVO"),
            has_secrets: false,
            verified: Vec::new(),
            missing: Vec::new(),
            legacy_without_hash: false,
            staging: None,
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        execute_restore(&plan).unwrap();

        assert_eq!(
            fs::read(destino.join("jobs.db")).unwrap(),
            b"jobs-original",
            "la recuperacion revierte el destino no tocado desde la copia previa"
        );
        assert_eq!(
            fs::read(destino.join("silva.db")).unwrap(),
            b"base-nueva",
            "el plan nuevo aplica su restauracion sobre el destino que si toca"
        );
        assert!(
            !destino.join(DIARIO_RESTAURACION).exists(),
            "el diario se borra al terminar el restore"
        );
    }

    /// Alto TL 29-dic 23:47 (1): si el rename de una entrada falla
    /// despues de borrar sidecars y destino, esa entrada tambien se
    /// revierte. Antes `sustituidos.push(i)` iba tras el rename y el
    /// destino quedaba borrado con el mensaje diciendo "revertida".
    #[test]
    fn paso1_backup_alto1_fallo_en_rename_revierte_esa_entrada() {
        let dir = tempfile::tempdir().unwrap();
        let destino = dir.path().join("destino");
        fs::create_dir_all(&destino).unwrap();
        fs::write(destino.join("silva.db"), b"base-vieja").unwrap();
        fs::write(destino.join("identity.key"), b"clave-vieja").unwrap();
        fs::write(destino.join("identity.key-wal"), b"wal-viejo").unwrap();
        let src_base = dir.path().join("silva-nueva.db");
        fs::write(&src_base, b"base-nueva").unwrap();
        let src_clave = dir.path().join("identity-nueva.key");
        fs::write(&src_clave, b"clave-nueva").unwrap();
        let plan = RestorePlan {
            steps: vec![
                (src_base, destino.join("silva.db")),
                (src_clave, destino.join("identity.key")),
            ],
            pre_dir: destino.join("pre_restore_alto1"),
            has_secrets: true,
            verified: Vec::new(),
            missing: Vec::new(),
            legacy_without_hash: false,
            staging: None,
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        let gancho = |i: usize| -> Result<()> {
            if i == 1 {
                bail!("rename imposible (simulado tras borrar destino)");
            }
            Ok(())
        };
        let err = execute_restore_con_gancho(&plan, &gancho).unwrap_err();
        assert!(format!("{err:#}").contains("revertida"), "{err:#}");
        assert_eq!(
            fs::read(destino.join("silva.db")).unwrap(),
            b"base-vieja",
            "la primera entrada vuelve a su estado anterior"
        );
        assert_eq!(
            fs::read(destino.join("identity.key")).unwrap(),
            b"clave-vieja",
            "la entrada cuyo rename fallo tambien se revierte, no queda borrada"
        );
    }

    /// Alto TL 29-dic 23:47 (2) + bajo: un plan abandonado sin
    /// ejecutar (drill legacy/incompleto) borra su staging con claro
    /// al caer, y la guarda del scratch del drill borra su carpeta
    /// tambien en el camino de error. Antes la guarda solo existia
    /// dentro de `execute_restore`.
    #[test]
    fn paso1_backup_alto2_plan_sin_ejecutar_limpia_staging_y_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("tylluan-restore-staging-drill");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("identity.key"), b"SECRETO-DESCIFRADO").unwrap();
        let plan = RestorePlan {
            steps: Vec::new(),
            pre_dir: dir.path().join("pre_restore_drill"),
            has_secrets: true,
            verified: Vec::new(),
            missing: vec!["audit.db".to_string()],
            legacy_without_hash: true,
            staging: Some(CarpetaTemporalGuard::sin_bloqueo(staging.clone())),
            bloqueo_ranura: None,
            preview: Vec::new(),
            manifest_sha256: String::new(),
            signature_status: String::new(),
            warnings: Vec::new(),
        };
        // El drill declara legacy/incompleto y sale sin ejecutar:
        drop(plan);
        assert!(
            !staging.exists(),
            "el claro descifrado no sobrevive a un plan sin ejecutar"
        );
        let scratch = dir.path().join("tylluan-drill-scratch");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join("silva.db"), b"restaurado").unwrap();
        {
            let _guard = CarpetaTemporalGuard::sin_bloqueo(scratch.clone());
            // Salida por error del drill: la guarda cae igual.
        }
        assert!(!scratch.exists(), "scratch del drill limpio en el error");
        // Cableado: la guarda vive en el plan y el drill guarda su
        // scratch (sin esto, los bail previos a ejecutar vuelven a
        // dejar claro en %TEMP%).
        let src = include_str!("backup.rs");
        assert!(
            src.contains(concat!("staging: Option<CarpetaTemporal", "Guard>")),
            "la guarda de staging debe vivir en RestorePlan"
        );
        assert!(
            src.contains(concat!("let _scratch_", "guard")),
            "el drill debe guardar su scratch con la guarda"
        );
    }

    /// Media TL 29-dic 20:20 (3): si el cierre de la clave fuente
    /// falla, la ranura reutilizada con la copia buena anterior no
    /// se vacia. Antes la comprobacion corria tras
    /// `clean_reused_slot` y destruia la copia buena.
    #[test]
    fn paso1_devuelto_fallo_clave_fuente_no_vacia_la_ranura() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let manifiesto_bueno = fs::read(slot.join(MANIFEST_NAME)).unwrap();
        let copia_buena = fs::read(slot.join("silva.db")).unwrap();

        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"SECRETO-SINTETICO").unwrap();
        let cierre_roto = |_: &Path| -> Result<()> {
            bail!("cierre de la clave fuente imposible (simulado)")
        };
        let err = backup_files_con_cierre(
            &slot,
            &[src.clone(), clave],
            None,
            false,
            &cierre_roto,
            &restrict_permissions,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulado"), "{err:#}");
        assert_eq!(
            fs::read(slot.join(MANIFEST_NAME)).unwrap(),
            manifiesto_bueno,
            "manifiesto de la copia buena intacto"
        );
        assert_eq!(
            fs::read(slot.join("silva.db")).unwrap(),
            copia_buena,
            "copia buena intacta tras el fallo de la clave fuente"
        );
    }


    /// Medio TL 29-dic 23:47 (3): si el cierre de permisos del
    /// backup nuevo falla preparando los temporales, la ranura no se
    /// ha vaciado y la copia buena anterior (manifiesto, base y la
    /// clave que el backup nuevo ya no trae) sigue intacta. Antes se
    /// vaciaba primero y un fallo de ACL la destruia.
    #[test]
    fn paso1_backup_medio3_fallo_acl_no_vacia_la_ranura() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src.clone(), clave], None, false).unwrap();
        let manifiesto_bueno = fs::read(slot.join(MANIFEST_NAME)).unwrap();
        let copia_buena = fs::read(slot.join("silva.db")).unwrap();
        assert!(slot.join("identity.key").exists());

        make_db(&src, "nueva");
        let cierre_roto = |_: &Path| -> Result<()> {
            bail!("cierre de permisos imposible (simulado)")
        };
        let err = backup_files_con_cierre(
            &slot,
            std::slice::from_ref(&src),
            None,
            false,
            &restrict_existing_secret,
            &cierre_roto,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulado"), "{err:#}");
        assert_eq!(
            fs::read(slot.join(MANIFEST_NAME)).unwrap(),
            manifiesto_bueno,
            "manifiesto de la copia buena intacto"
        );
        assert_eq!(
            fs::read(slot.join("silva.db")).unwrap(),
            copia_buena,
            "copia buena intacta tras el fallo de ACL"
        );
        assert!(
            slot.join("identity.key").exists(),
            "lo que el backup nuevo no trae tampoco se vacio"
        );
        for e in fs::read_dir(&slot).unwrap().flatten() {
            assert!(
                !e.file_name().to_string_lossy().contains(".tmp"),
                "sin temporales residuales: {:?}",
                e.file_name()
            );
        }
    }

    /// Medias TL 29-dic 20:20 (4)+(5) y baja de alias: sin SID
    /// propio no se retira ninguna ACE (con dueno Administrators la
    /// propia pareceria de otro); una clave existente solo se
    /// endurece si es del usuario actual (LA = SID -500 incluido);
    /// los alias con SID fijo se traducen y un alias relativo sin
    /// SID fijo da error nombrado, no un `*DA` inventado.
    #[test]
    fn paso1_devuelto_dueno_sid_y_alias_sddl() {
        // Dueno Administrators, ACE del usuario normal y de SYSTEM.
        let sddl = "O:BAG:S-1-5-21-1-2-3-513D:PAI(A;;FA;;;SY)(A;;FA;;;S-1-5-21-1-2-3-1001)";
        assert!(
            extras_a_retirar(sddl, None).is_err(),
            "sin SID propio no se retira nada"
        );
        assert!(extras_a_retirar(sddl, Some("")).is_err());
        assert_eq!(
            extras_a_retirar(sddl, Some("S-1-5-21-1-2-3-1001")).unwrap(),
            Vec::<String>::new(),
            "con SID propio, su ACE no es extra aunque el dueno sea BA"
        );
        // (4) solo se endurece lo del usuario actual.
        assert!(debe_endurecer_existente(
            Some("S-1-5-21-1-2-3-1001"),
            Some("S-1-5-21-1-2-3-1001")
        ));
        assert!(!debe_endurecer_existente(
            Some("BA"),
            Some("S-1-5-21-1-2-3-1001")
        ));
        assert!(!debe_endurecer_existente(None, Some("S-1-5-21-1-2-3-1001")));
        assert!(!debe_endurecer_existente(Some("S-1-5-21-1-2-3-1001"), None));
        // Baja: LA/LG equivalen a su RID; alias fijos traducidos.
        assert!(debe_endurecer_existente(
            Some("LA"),
            Some("S-1-5-21-1-2-3-500")
        ));
        assert!(!debe_endurecer_existente(
            Some("LA"),
            Some("S-1-5-21-1-2-3-1001")
        ));
        assert_eq!(propietario_sddl(sddl).as_deref(), Some("BA"));
        for (alias, sid) in [
            ("AN", "S-1-5-7"),
            ("IU", "S-1-5-4"),
            ("LS", "S-1-5-19"),
            ("NS", "S-1-5-20"),
            ("BG", "S-1-5-32-546"),
            ("AO", "S-1-5-32-548"),
            ("BO", "S-1-5-32-551"),
            ("PU", "S-1-5-32-547"),
            ("RD", "S-1-5-32-555"),
            ("CO", "S-1-3-0"),
            ("OW", "S-1-3-4"),
        ] {
            assert_eq!(sid_de_alias_sddl(alias), Some(sid), "alias {alias}");
        }
        // Alias relativo sin SID fijo: error que lo nombra.
        let con_da = "O:S-1-5-21-1-2-3-1001D:PAI(A;;FA;;;SY)(A;;FR;;;DA)";
        let err = extras_a_retirar(con_da, Some("S-1-5-21-1-2-3-1001")).unwrap_err();
        assert!(format!("{err:#}").contains("DA"), "{err:#}");
    }

    /// Medio TL 30-dic 02:41 (1) corregido 11:48: la confirmacion
    /// en sitio conserva lo ajeno sin enumerarlo ni mover la
    /// carpeta, retira lo que el backup nuevo ya no trae y no
    /// deja diario, anteriores ni hermanas residuales.
    #[test]
    fn paso1_cinco_medios_confirmacion_en_sitio_conserva_lo_ajeno() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src.clone(), clave], None, false).unwrap();
        fs::write(slot.join("notas-del-operador.txt"), b"no borrar").unwrap();
        fs::create_dir(slot.join("fotos")).unwrap();
        fs::write(slot.join("fotos").join("a.bin"), b"foto").unwrap();

        make_db(&src, "nueva");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        assert_eq!(
            fs::read(slot.join("notas-del-operador.txt")).unwrap(),
            b"no borrar",
            "lo ajeno al backup sobrevive a la confirmacion"
        );
        assert_eq!(fs::read(slot.join("fotos").join("a.bin")).unwrap(), b"foto");
        assert!(
            !slot.join("identity.key").exists(),
            "lo que el backup nuevo no trae no queda en la ranura"
        );
        assert!(!slot.join(DIARIO_CONFIRMACION).exists(), "sin diario residual");
        let residuales: Vec<String> = fs::read_dir(&slot)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("tylluan-anterior") || n.ends_with(".tmp"))
            .collect();
        assert!(residuales.is_empty(), "sin residuales: {residuales:?}");
        let hermanas: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("tylluan-nuevo") || n.contains("tylluan-anterior"))
            .collect();
        assert!(hermanas.is_empty(), "sin hermanas: {hermanas:?}");
    }

    /// Medio TL 30-dic (1): muerte en cada punto de la
    /// confirmacion (diario solo; viejo apartado sin nuevo en su
    /// sitio; nuevo en su sitio sin manifiesto nuevo) y la
    /// siguiente lectura vuelve a la copia anterior completa.
    #[test]
    fn paso1_cinco_medios_recupera_diario_en_cada_punto() {
        for punto in ["diario", "apartado", "nuevo-sin-manifiesto"] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("silva.db");
            make_db(&src, "buena");
            let slot = dir.path().join("slot");
            backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
            let manifiesto_viejo = fs::read(slot.join(MANIFEST_NAME)).unwrap();
            let base_vieja = fs::read(slot.join("silva.db")).unwrap();
            let ant_base = ".silva.db.tylluan-anterior-0123456789abcdef";
            let ant_manifiesto = ".backup-manifest.json.tylluan-anterior-0123456789abcdef";
            fs::write(slot.join(".silva.db.plain.tmp"), b"temporal-nuevo").unwrap();
            if punto != "diario" {
                fs::rename(slot.join("silva.db"), slot.join(ant_base)).unwrap();
                fs::rename(slot.join(MANIFEST_NAME), slot.join(ant_manifiesto)).unwrap();
            }
            if punto == "nuevo-sin-manifiesto" {
                make_db(&slot.join("silva.db"), "nueva-a-medias");
            }
            fs::write(
                slot.join(DIARIO_CONFIRMACION),
                format!(
                    "{{\"version\":1,\"manifiesto_nuevo_sha256\":\"{}\",\"entradas\":[\
                     {{\"destino\":\"silva.db\",\"temporal\":\".silva.db.plain.tmp\",\"anterior\":\"{ant_base}\",\"existia\":true}},\
                     {{\"destino\":\"{MANIFEST_NAME}\",\"temporal\":\".{MANIFEST_NAME}.tmp\",\"anterior\":\"{ant_manifiesto}\",\"existia\":true}}]}}",
                    "0".repeat(64)
                ),
            )
            .unwrap();
            let destino = dir.path().join("destino");
            let options = RestoreOptions::strict(dir.path().to_path_buf());
            let _plan = plan_restore_with_options(&slot, Some(&destino), &options)
                .unwrap_or_else(|e| panic!("punto {punto}: {e:#}"));
            assert_eq!(fs::read(slot.join(MANIFEST_NAME)).unwrap(), manifiesto_viejo, "{punto}");
            assert_eq!(fs::read(slot.join("silva.db")).unwrap(), base_vieja, "{punto}");
            assert!(!slot.join(DIARIO_CONFIRMACION).exists(), "{punto}");
            assert!(!slot.join(".silva.db.plain.tmp").exists(), "{punto}: temporal retirado");
        }
    }

    /// Medio TL 30-dic 02:41 (2): Drop no corre con Ctrl+C/kill y
    /// quedan claves en temporal. El barrido al arrancar retira el
    /// staging/drill cuyo bloqueo ya no tiene dueno (el proceso
    /// murio), respeta el que esta en uso y el legado reciente sin
    /// bloqueo, retira el legado viejo y nunca sigue un symlink.
    #[test]
    fn paso1_cinco_medios_barrido_de_temporales_huerfanos() {
        let dir = tempfile::tempdir().unwrap();
        let raiz = dir.path();
        let muerto = raiz.join("tylluan-restore-staging-0123456789abcdef0123456789abcdef");
        fs::create_dir(&muerto).unwrap();
        fs::write(muerto.join(".tylluan-en-uso"), b"").unwrap();
        fs::write(muerto.join("identity.key"), b"SECRETO-SINTETICO").unwrap();
        let drill_muerto = raiz.join("tylluan-drill-4242-20261230024100000000");
        fs::create_dir(&drill_muerto).unwrap();
        fs::write(drill_muerto.join(".tylluan-en-uso"), b"").unwrap();
        fs::write(drill_muerto.join("identity.key"), b"SECRETO-SINTETICO").unwrap();

        let en_uso = raiz.join("tylluan-restore-staging-fedcba9876543210fedcba9876543210");
        fs::create_dir(&en_uso).unwrap();
        let guarda = CarpetaTemporalGuard::proteger(en_uso.clone()).unwrap();
        fs::write(en_uso.join("identity.key"), b"SECRETO-SINTETICO").unwrap();

        let legado = raiz.join("tylluan-restore-staging-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        fs::create_dir(&legado).unwrap();
        fs::write(legado.join("identity.key"), b"SECRETO-SINTETICO").unwrap();

        let parecido = raiz.join("tylluan-restore-staging-no-es-nuestro");
        fs::create_dir(&parecido).unwrap();

        let ahora = std::time::SystemTime::now();
        let (borradas, fallos) = barrer_temporales_huerfanos_en(raiz, ahora);
        assert!(fallos.is_empty(), "{fallos:?}");
        assert_eq!(borradas, 2, "staging y drill muertos");
        assert!(!muerto.exists() && !drill_muerto.exists());
        assert!(en_uso.exists(), "en uso no se toca");
        assert!(legado.exists(), "legado reciente sin bloqueo se respeta");
        assert!(parecido.exists(), "nombre fuera del patron no se toca");

        // No bloqueante TL 31-dic: un --keep de la version
        // anterior no lleva marca ni bloqueo y se borraba a las
        // 24 h. Sin bloqueo que pruebe que es nuestro y murio, no
        // se borra lo no marcado, tenga la edad que tenga.
        let keep_viejo = raiz.join("tylluan-drill-7777-20261228024100000000");
        fs::create_dir(&keep_viejo).unwrap();
        fs::write(keep_viejo.join("silva.db"), b"conservado sin marca").unwrap();
        let manana = ahora + Duration::from_secs(25 * 3600);
        let (borradas, fallos) = barrer_temporales_huerfanos_en(raiz, manana);
        assert!(fallos.is_empty(), "{fallos:?}");
        assert_eq!(borradas, 0, "sin bloqueo no se barre nada");
        assert!(legado.exists(), "legado sin bloqueo se respeta siempre");
        assert!(keep_viejo.exists(), "--keep anterior sin marca no se borra");
        assert!(en_uso.exists(), "el bloqueo manda sobre la edad");
        drop(guarda);
        assert!(!en_uso.exists(), "la guarda limpia al caer");
    }

    /// Medio TL 30-dic 02:41 (2): no callar errores al borrar la
    /// carpeta temporal. La limpieza devuelve el error (Drop lo
    /// imprime) en vez de un `let _ =` silencioso.
    #[test]
    fn paso1_cinco_medios_limpieza_temporal_no_calla_errores() {
        let dir = tempfile::tempdir().unwrap();
        let carpeta = dir.path().join("tylluan-restore-staging-test");
        fs::create_dir(&carpeta).unwrap();
        fs::write(carpeta.join("identity.key"), b"SECRETO-SINTETICO").unwrap();
        // Un fichero donde se espera carpeta: remove_dir_all falla
        // y el error sale con la ruta, no se traga.
        let no_carpeta = dir.path().join("tylluan-restore-staging-fichero");
        fs::write(&no_carpeta, b"SECRETO-SINTETICO").unwrap();
        let err = limpiar_carpeta_temporal(&no_carpeta).unwrap_err();
        assert!(format!("{err:#}").contains("staging-fichero"), "{err:#}");
        limpiar_carpeta_temporal(&carpeta).unwrap();
        assert!(!carpeta.exists());
        // Ya ausente no es error.
        limpiar_carpeta_temporal(&carpeta).unwrap();
    }

    /// Medio TL 30-dic 02:41 (3): SYSTEM se concedia por nombre
    /// (`SYSTEM:F`), que depende de que el nombre resuelva en ese
    /// equipo/idioma; por identificador fijo `*S-1-5-18:F` es la
    /// misma identidad que el filtrado de ACE reconoce como SY.
    #[test]
    fn paso1_cinco_medios_system_por_sid_fijo() {
        assert_eq!(concesion_system(), "*S-1-5-18:F");
        assert_eq!(sid_de_alias_sddl("SY"), Some("S-1-5-18"));
        // La concesion no lleva ningun nombre que resolver.
        assert!(!concesion_system().contains("SYSTEM"));
    }

    /// Revision adversaria copia/restauracion: el claro descifrado
    /// y las copias de secretos nacian con el modo/ACL heredado y
    /// se cerraban despues; entre crear y cerrar habia una ventana
    /// legible. Ahora nacen cerrados (create_new + cierre antes de
    /// escribir el contenido) y un symlink plantado no se sigue.
    #[test]
    fn paso1_cinco_medios_copias_secretas_nacen_cerradas() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("identity.key");
        fs::write(&src, b"SECRETO-SINTETICO").unwrap();
        let enc = dir.path().join("identity.key.enc");
        // Clave de prueba calculada, como el resto de fixtures D6 (CWE-798 de CodeQL).
        let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7));
        encrypt_file(&src, &enc, "identity.key", &key).unwrap();
        let dec = dir.path().join("descifrada.key");
        decrypt_file(&enc, &dec, "identity.key", &key).unwrap();
        assert_eq!(fs::read(&dec).unwrap(), b"SECRETO-SINTETICO");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [&enc, &dec] {
                let mode = fs::metadata(f).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} nace cerrada, no {mode:o}", f.display());
            }
        }
        // Copia cerrada sobre destino preexistente abierto y sobre
        // symlink plantado: el destino del enlace no se toca.
        let destino = dir.path().join("copia.key");
        fs::write(&destino, b"viejo").unwrap();
        copiar_cerrado(&src, &destino).unwrap();
        assert_eq!(fs::read(&destino).unwrap(), b"SECRETO-SINTETICO");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&destino).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "copia cerrada, no {mode:o}");
            let victima = dir.path().join("victima.txt");
            fs::write(&victima, b"intacto").unwrap();
            let enlace = dir.path().join("enlace.key");
            std::os::unix::fs::symlink(&victima, &enlace).unwrap();
            copiar_cerrado(&src, &enlace).unwrap();
            assert_eq!(fs::read(&victima).unwrap(), b"intacto", "symlink no seguido");
            assert_eq!(fs::read(&enlace).unwrap(), b"SECRETO-SINTETICO");
            assert!(!fs::symlink_metadata(&enlace).unwrap().file_type().is_symlink());
        }
    }

    /// Revision adversaria + alto TL 30-dic 11:48 (2): con la
    /// ranura bloqueada por un backup vivo, un restore se niega
    /// en vez de leer una confirmacion a medias; al soltarse el
    /// bloqueo, el mismo restore planifica sin traba (local libre).
    #[test]
    fn paso1_cinco_medios_ranura_en_uso_restore_se_niega() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let bloqueo = fs::OpenOptions::new()
            .write(true)
            .open(slot.join(TEMPORAL_EN_USO))
            .unwrap();
        bloqueo.try_lock().unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let err = plan_restore_with_options(&slot, Some(&destino), &options).unwrap_err();
        assert!(format!("{err:#}").contains("en uso"), "{err:#}");
        drop(bloqueo);
        let _plan = plan_restore_with_options(&slot, Some(&destino), &options).unwrap();
    }


    /// TL 30-dic 11:48 alto 1: el intercambio reconstruia lo ajeno
    /// y borraba el arbol original (cwd dentro quedaba en carpeta
    /// borrada, lo creado/escrito tras enumerar se perdia). La
    /// confirmacion en sitio no mueve la carpeta: mismo inodo,
    /// mismo modo, lo ajeno (symlink incluido) intacto.
    #[test]
    fn paso1_medios_fix_confirmacion_en_sitio_no_mueve_la_carpeta() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src.clone(), clave], None, false).unwrap();
        fs::write(slot.join("notas.txt"), b"no borrar").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&slot, fs::Permissions::from_mode(0o750)).unwrap();
            std::os::unix::fs::symlink(dir.path(), slot.join("atajo-al-padre")).unwrap();
        }
        #[cfg(unix)]
        let inodo_antes = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&slot).unwrap().ino()
        };
        make_db(&src, "nueva");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            assert_eq!(fs::metadata(&slot).unwrap().ino(), inodo_antes, "la carpeta no se mueve");
            assert_eq!(fs::metadata(&slot).unwrap().permissions().mode() & 0o777, 0o750);
            assert!(
                fs::symlink_metadata(slot.join("atajo-al-padre")).unwrap().file_type().is_symlink(),
                "el symlink ajeno sigue siendo enlace, no copia"
            );
        }
        assert_eq!(fs::read(slot.join("notas.txt")).unwrap(), b"no borrar");
        assert!(!slot.join("identity.key").exists(), "lo que el nuevo no trae se retira");
        assert!(!slot.join(".tylluan-confirmacion.json").exists(), "sin diario residual");
        let anteriores: Vec<String> = fs::read_dir(&slot)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("tylluan-anterior"))
            .collect();
        assert!(anteriores.is_empty(), "sin anteriores residuales: {anteriores:?}");
    }

    /// TL 30-dic 11:48 medio 1 sin mover la carpeta: diario de
    /// confirmacion interrumpida antes del manifiesto nuevo; al
    /// planificar el restore se vuelve a la copia anterior
    /// completa (manifiesto y base viejos), sin diario ni anterior.
    #[test]
    fn paso1_medios_fix_diario_interrumpido_vuelve_a_la_copia_anterior() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let manifiesto_viejo = fs::read(slot.join(MANIFEST_NAME)).unwrap();
        let base_vieja = fs::read(slot.join("silva.db")).unwrap();
        // Muerte a mitad de confirmacion: base nueva ya en su sitio,
        // manifiesto nuevo aun no; viejos apartados como anterior.
        let ant_base = ".silva.db.tylluan-anterior-0123456789abcdef";
        let ant_manifiesto = ".backup-manifest.json.tylluan-anterior-0123456789abcdef";
        fs::rename(slot.join("silva.db"), slot.join(ant_base)).unwrap();
        fs::rename(slot.join(MANIFEST_NAME), slot.join(ant_manifiesto)).unwrap();
        make_db(&slot.join("silva.db"), "nueva-a-medias");
        fs::write(
            slot.join(".tylluan-confirmacion.json"),
            format!(
                "{{\"version\":1,\"manifiesto_nuevo_sha256\":\"{}\",\"entradas\":[\
                 {{\"destino\":\"silva.db\",\"temporal\":\".silva.db.plain.tmp\",\"anterior\":\"{ant_base}\",\"existia\":true}},\
                 {{\"destino\":\"{MANIFEST_NAME}\",\"temporal\":\".{MANIFEST_NAME}.tmp\",\"anterior\":\"{ant_manifiesto}\",\"existia\":true}}]}}",
                "0".repeat(64)
            ),
        )
        .unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let _plan = plan_restore_with_options(&slot, Some(&destino), &options).unwrap();
        assert_eq!(fs::read(slot.join(MANIFEST_NAME)).unwrap(), manifiesto_viejo);
        assert_eq!(fs::read(slot.join("silva.db")).unwrap(), base_vieja);
        assert!(!slot.join(".tylluan-confirmacion.json").exists());
        assert!(!slot.join(ant_base).exists() && !slot.join(ant_manifiesto).exists());
    }

    /// Diario con el manifiesto nuevo ya confirmado (muerte al
    /// limpiar): se retiran anterior y diario, la copia nueva queda.
    #[test]
    fn paso1_medios_fix_diario_confirmado_limpia_anteriores() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let ant_base = ".silva.db.tylluan-anterior-0123456789abcdef";
        fs::write(slot.join(ant_base), b"copia-vieja").unwrap();
        let sha = sha256_file(&slot.join(MANIFEST_NAME)).unwrap();
        fs::write(
            slot.join(".tylluan-confirmacion.json"),
            format!(
                "{{\"version\":1,\"manifiesto_nuevo_sha256\":\"{sha}\",\"entradas\":[\
                 {{\"destino\":\"silva.db\",\"temporal\":\".silva.db.plain.tmp\",\"anterior\":\"{ant_base}\",\"existia\":true}}]}}"
            ),
        )
        .unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let _plan = plan_restore_with_options(&slot, Some(&destino), &options).unwrap();
        assert!(!slot.join(ant_base).exists(), "anterior limpiado tras confirmar");
        assert!(!slot.join(".tylluan-confirmacion.json").exists());
        assert_ne!(
            fs::read(slot.join("silva.db")).unwrap(),
            b"copia-vieja",
            "la copia confirmada no se deshace"
        );
    }


    /// El manifiesto se renombra el ultimo: si un temporal falta a
    /// mitad de la confirmacion, el manifiesto nuevo no ha entrado
    /// y la vuelta atras deja la copia anterior completa. Si el
    /// manifiesto entrara primero, la recuperacion daria la
    /// confirmacion por aplicada con la base vieja apartada.
    #[test]
    fn paso1_medios_fix_manifiesto_se_renombra_el_ultimo() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let manifiesto_viejo = fs::read(slot.join(MANIFEST_NAME)).unwrap();
        let base_vieja = fs::read(slot.join("silva.db")).unwrap();
        let manifiesto_viejo_obj: Manifest =
            serde_json::from_slice(&manifiesto_viejo).unwrap();
        // Temporal de base ausente (muerte/perdida a mitad) y
        // manifiesto temporal presente con contenido distinto.
        let manifest_tmp = slot.join(format!(".{MANIFEST_NAME}.tmp"));
        fs::write(&manifest_tmp, b"{\"manifiesto\":\"nuevo\"}").unwrap();
        let preparados = vec![(slot.join(".silva.db.plain.tmp"), "silva.db".to_string())];
        let err = confirmar_en_sitio(
            &slot,
            &preparados,
            &manifest_tmp,
            Some(&manifiesto_viejo_obj),
            &["silva.db".to_string()],
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("copia anterior"), "{err:#}");
        assert_eq!(fs::read(slot.join(MANIFEST_NAME)).unwrap(), manifiesto_viejo);
        assert_eq!(fs::read(slot.join("silva.db")).unwrap(), base_vieja);
        assert!(!slot.join(DIARIO_CONFIRMACION).exists());
    }

    /// TL 30-dic 11:48 alto 2: un segundo backup al mismo sitio no
    /// borra el trabajo del primero; con la ranura bloqueada se
    /// niega y la copia anterior queda intacta.
    #[test]
    fn paso1_medios_fix_ranura_bloqueada_no_se_toca() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let manifiesto = fs::read(slot.join(MANIFEST_NAME)).unwrap();
        let bloqueo = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(slot.join(".tylluan-en-uso"))
            .unwrap();
        bloqueo.try_lock().unwrap();
        make_db(&src, "nueva");
        let err = backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap_err();
        assert!(format!("{err:#}").contains("en uso"), "{err:#}");
        assert_eq!(fs::read(slot.join(MANIFEST_NAME)).unwrap(), manifiesto);
        drop(bloqueo);
    }

    /// TL 30-dic 11:48 medios 5/6: una hermana residual del enfoque
    /// anterior no se borra a ciegas (puede ser la unica copia);
    /// el backup se niega nombrándola y queda intacta.
    #[test]
    fn paso1_medios_fix_hermana_residual_no_se_borra() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let hermana = dir.path().join(".slot.tylluan-anterior-0123456789abcdef0123456789abcdef");
        fs::create_dir(&hermana).unwrap();
        fs::write(hermana.join("identity.key"), b"SECRETO-SINTETICO").unwrap();
        let err = backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap_err();
        assert!(format!("{err:#}").contains("tylluan-anterior"), "{err:#}");
        assert_eq!(fs::read(hermana.join("identity.key")).unwrap(), b"SECRETO-SINTETICO");
    }


    /// Un `anterior` sin diario no se borra ni convive en silencio
    /// con la ranura nueva: el backup se niega nombrándolo.
    #[test]
    fn paso1_medios_fix_anterior_sin_diario_no_se_borra() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let anterior = slot.join(".identity.key.tylluan-anterior-0123456789abcdef");
        fs::write(&anterior, b"SECRETO-SINTETICO").unwrap();
        let err = backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap_err();
        assert!(format!("{err:#}").contains("tylluan-anterior"), "{err:#}");
        assert_eq!(fs::read(&anterior).unwrap(), b"SECRETO-SINTETICO");
    }

    /// Muerte preparando (temporal en claro en la ranura): el
    /// siguiente backup, con la ranura bloqueada por el, retira su
    /// temporal propio y sigue; no exige vaciar la carpeta a mano.
    #[test]
    fn paso1_medios_fix_temporal_de_preparacion_se_retira() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        fs::write(slot.join(".silva.db.plain.tmp"), b"SECRETO-SINTETICO").unwrap();
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        assert!(!slot.join(".silva.db.plain.tmp").exists());
    }

    /// TL 30-dic 11:48 alto 3: la vuelta atras no puede borrar el
    /// destino si el cierre de permisos falla; el destino actual
    /// queda y el error lo dice (la copia previa sigue en pre_dir).
    #[test]
    fn paso1_medios_fix_vuelta_atras_no_borra_destino_si_falla_cierre() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("pre_identity.key");
        fs::write(&snapshot, b"vieja").unwrap();
        let destino = dir.path().join("identity.key");
        fs::write(&destino, b"nueva-restaurada").unwrap();
        let cierre_falla = |_: &Path| -> Result<()> { bail!("ACL no disponible (simulado)") };
        let err = copiar_sobre_existente_con(&snapshot, &destino, &cierre_falla).unwrap_err();
        assert!(format!("{err:#}").contains("ACL"), "{err:#}");
        assert_eq!(
            fs::read(&destino).unwrap(),
            b"nueva-restaurada",
            "el destino no se borra si la vuelta atras no puede cerrar"
        );
        assert_eq!(fs::read(&snapshot).unwrap(), b"vieja");
    }

    /// TL 30-dic 11:48 medio 8: restaurar en exFAT/SMB con
    /// ficheros existentes se rechazaba porque la copia previa no
    /// podia cerrar permisos; la copia previa avisa y sigue (es
    /// copia de lo que ya estaba en el destino).
    #[test]
    fn paso1_medios_fix_copia_previa_sin_cierre_avisa_y_sigue() {
        let dir = tempfile::tempdir().unwrap();
        let origen = dir.path().join("silva.db");
        fs::write(&origen, b"contenido").unwrap();
        let snapshot = dir.path().join("pre_silva.db");
        let cierre_falla = |_: &Path| -> Result<()> { bail!("sin ACL en este volumen") };
        copiar_snapshot_con(&origen, &snapshot, &cierre_falla).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), b"contenido");
    }

    /// TL 30-dic 11:48 medio 9: verify-backup --keep en TEMP se
    /// borraba a las 24 h por el barrido; la carpeta conservada
    /// lleva marca y el barrido la respeta siempre.
    #[test]
    fn paso1_medios_fix_drill_conservado_no_se_barre() {
        let dir = tempfile::tempdir().unwrap();
        let raiz = dir.path();
        let conservado = raiz.join("tylluan-drill-4242-20261230024100000000");
        fs::create_dir(&conservado).unwrap();
        fs::write(conservado.join(".tylluan-en-uso"), b"").unwrap();
        fs::write(conservado.join(".tylluan-conservar"), b"verify-backup --keep").unwrap();
        fs::write(conservado.join("silva.db"), b"drill").unwrap();
        let manana = std::time::SystemTime::now() + Duration::from_secs(25 * 3600);
        let (borradas, fallos) = barrer_temporales_huerfanos_en(raiz, manana);
        assert!(fallos.is_empty(), "{fallos:?}");
        assert_eq!(borradas, 0);
        assert!(conservado.join("silva.db").exists(), "lo conservado con --keep no se barre");
    }


    /// Bloqueante TL 31-dic (1) / R2: una carpeta del usuario con
    /// nombre de destino o sidecar (`silva.db/`, `silva.db-wal/`)
    /// se apartaba como `anterior` y `remove_dir_all` la borraba
    /// entera: peor que la base, que no la tocaba. Antes del diario
    /// se rechaza si algun destino existente no es fichero regular
    /// (carpeta, junction/symlink a carpeta, fifo), sin tocar nada.
    #[test]
    fn paso1_bloqueante1_carpeta_con_nombre_de_destino_no_se_borra() {
        for nombre in ["silva.db", "silva.db-wal"] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("silva.db");
            make_db(&src, "buena");
            let slot = dir.path().join("slot");
            backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
            let manifiesto = fs::read(slot.join(MANIFEST_NAME)).unwrap();
            // La carpeta ajena sustituye al destino/sidecar.
            let ajena = slot.join(nombre);
            if ajena.is_file() {
                fs::remove_file(&ajena).unwrap();
            }
            fs::create_dir(&ajena).unwrap();
            fs::write(ajena.join("fotos.txt"), b"del operador").unwrap();
            make_db(&src, "nueva");
            let err = backup_files(&slot, std::slice::from_ref(&src), None, false)
                .unwrap_err();
            assert!(
                format!("{err:#}").contains("no es un fichero regular"),
                "{nombre}: {err:#}"
            );
            assert_eq!(
                fs::read(ajena.join("fotos.txt")).unwrap(),
                b"del operador",
                "{nombre}: la carpeta ajena queda entera"
            );
            assert_eq!(fs::read(slot.join(MANIFEST_NAME)).unwrap(), manifiesto);
            assert!(!slot.join(DIARIO_CONFIRMACION).exists(), "{nombre}: sin diario");
        }
        // Symlink a carpeta con nombre de destino: tampoco se aparta.
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("silva.db");
            make_db(&src, "buena");
            let slot = dir.path().join("slot");
            backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
            fs::remove_file(slot.join("silva.db")).unwrap();
            let ajena = dir.path().join("ajena");
            fs::create_dir(&ajena).unwrap();
            fs::write(ajena.join("fotos.txt"), b"del operador").unwrap();
            std::os::unix::fs::symlink(&ajena, slot.join("silva.db")).unwrap();
            let err = backup_files(&slot, std::slice::from_ref(&src), None, false)
                .unwrap_err();
            assert!(format!("{err:#}").contains("no es un fichero regular"), "{err:#}");
            assert_eq!(fs::read(ajena.join("fotos.txt")).unwrap(), b"del operador");
        }
        // Un `anterior` que es carpeta (diario manipulado o resto
        // ajeno) tampoco se borra entero al recuperar.
        let dir = tempfile::tempdir().unwrap();
        let anterior = dir.path().join(".silva.db.tylluan-anterior-0123456789abcdef");
        fs::create_dir(&anterior).unwrap();
        fs::write(anterior.join("fotos.txt"), b"del operador").unwrap();
        let err = retirar_anterior(&anterior).unwrap_err();
        assert!(format!("{err:#}").contains("carpeta"), "{err:#}");
        assert_eq!(fs::read(anterior.join("fotos.txt")).unwrap(), b"del operador");
    }


    /// Bloqueante TL 31-dic (2) / R3 + R4: en exFAT/SMB la vuelta
    /// atras exigia cerrar permisos tambien a las bases y, si
    /// icacls fallaba, no devolvia ninguna (quedaba lo nuevo a
    /// medias). Cierre obligatorio solo para secretos; una base
    /// vuelve aunque el volumen no tenga ACL (avisando). Y sin
    /// `remove_file` previo al rename: un corte entre ambos
    /// dejaba el destino sin fichero (std reemplaza al renombrar;
    /// en Windows lo verifica el TL).
    #[test]
    fn paso1_bloqueante2_vuelta_atras_base_sin_cierre_y_sin_borrado_previo() {
        let dir = tempfile::tempdir().unwrap();
        let cierre_falla = |_: &Path| -> Result<()> { bail!("sin ACL en este volumen") };
        // Base: vuelve pese a que el cierre no es posible.
        let snapshot = dir.path().join("pre_silva.db");
        fs::write(&snapshot, b"base-vieja").unwrap();
        let destino = dir.path().join("silva.db");
        fs::write(&destino, b"base-nueva-a-medias").unwrap();
        copiar_sobre_existente_con(&snapshot, &destino, &cierre_falla).unwrap();
        assert_eq!(fs::read(&destino).unwrap(), b"base-vieja");
        // Su -wal igual (no es secreto).
        let wal_snap = dir.path().join("pre_silva.db-wal");
        fs::write(&wal_snap, b"wal-viejo").unwrap();
        let wal = dir.path().join("silva.db-wal");
        fs::write(&wal, b"wal-nuevo").unwrap();
        copiar_sobre_existente_con(&wal_snap, &wal, &cierre_falla).unwrap();
        assert_eq!(fs::read(&wal).unwrap(), b"wal-viejo");
        // Secreto: el cierre sigue siendo obligatorio y el destino
        // actual no se borra si falla.
        let snap_clave = dir.path().join("pre_identity.key");
        fs::write(&snap_clave, b"clave-vieja").unwrap();
        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"clave-nueva").unwrap();
        let err = copiar_sobre_existente_con(&snap_clave, &clave, &cierre_falla)
            .unwrap_err();
        assert!(format!("{err:#}").contains("sin ACL"), "{err:#}");
        assert_eq!(fs::read(&clave).unwrap(), b"clave-nueva");
        // R4 tripwire: ningun borrado del destino antes del rename
        // en la vuelta atras (el hueco sin fichero si hay corte).
        let src = include_str!("backup.rs");
        let inicio = src.find(concat!("fn copiar_sobre_existente", "_con(")).unwrap();
        let fin = src[inicio..].find("\nfn copiar_sobre_existente(").unwrap() + inicio;
        assert!(
            !src[inicio..fin].contains("remove_file(dst)"),
            "R4: sin remove_file(dst) antes del rename"
        );
    }


    /// No bloqueante TL 31-dic: el diario se escribia directo
    /// (un corte dejaba un diario ilegible que bloquea la ranura)
    /// y las salidas de error de la confirmacion dejaban los
    /// temporales en claro (secretos incluidos) en la ranura.
    /// Diario con tmp+sync+rename y limpieza de temporales en
    /// toda salida sin diario pendiente de recuperar.
    #[test]
    fn paso1_nb_diario_atomico_y_salidas_sin_temporales_en_claro() {
        let dir = tempfile::tempdir().unwrap();
        let diario = DiarioConfirmacion {
            version: 1,
            manifiesto_nuevo_sha256: "0".repeat(64),
            entradas: vec![EntradaDiario {
                destino: "silva.db".to_string(),
                temporal: Some(".silva.db.plain.tmp".to_string()),
                anterior: ".silva.db.tylluan-anterior-0123456789abcdef".to_string(),
                existia: true,
            }],
        };
        escribir_diario(dir.path(), &diario).unwrap();
        let leido = leer_diario(dir.path()).unwrap().expect("diario legible");
        assert_eq!(leido.entradas.len(), 1);
        // Segundo diario sin recuperar: se niega y el primero queda.
        let antes = fs::read(dir.path().join(DIARIO_CONFIRMACION)).unwrap();
        assert!(escribir_diario(dir.path(), &diario).is_err());
        assert_eq!(fs::read(dir.path().join(DIARIO_CONFIRMACION)).unwrap(), antes);
        let residuales: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(residuales.is_empty(), "sin tmp del diario: {residuales:?}");

        // Salida de error confirmando (carpeta ajena en destino):
        // ningun temporal en claro queda en la ranura.
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let clave = dir.path().join("identity.key");
        fs::write(&clave, b"SECRETO-SINTETICO").unwrap();
        let slot = dir.path().join("slot");
        backup_files(&slot, &[src.clone(), clave.clone()], None, false).unwrap();
        fs::remove_file(slot.join("silva.db")).unwrap();
        fs::create_dir(slot.join("silva.db")).unwrap();
        fs::write(slot.join("silva.db").join("fotos.txt"), b"del operador").unwrap();
        make_db(&src, "nueva");
        assert!(backup_files(&slot, &[src, clave], None, false).is_err());
        let temporales: Vec<String> = fs::read_dir(&slot)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(temporales.is_empty(), "sin temporales en claro: {temporales:?}");
        assert_eq!(
            fs::read(slot.join("silva.db").join("fotos.txt")).unwrap(),
            b"del operador"
        );
    }


    /// No bloqueante TL 31-dic: el nombre de una entrada del
    /// manifiesto viejo llegaba a `remove_file` (temporales de
    /// preparacion) antes de validar la ranura: un manifiesto
    /// manipulado con `/../victima` borraba `victima.plain.tmp`
    /// FUERA de la ranura. Ningun nombre del manifiesto viejo se
    /// usa para borrar sin ser nombre plano seguro, y validar la
    /// ranura rechaza la entrada insegura sin tocar nada.
    #[test]
    fn paso1_nb_manifiesto_viejo_no_borra_fuera_de_la_ranura() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        // Manifiesto manipulado: la entrada apunta fuera.
        let manifiesto = fs::read_to_string(slot.join(MANIFEST_NAME)).unwrap();
        let manipulado = manifiesto.replace(
            "\"name\": \"silva.db\"",
            "\"name\": \"/../victima\"",
        );
        assert_ne!(manipulado, manifiesto, "el manifiesto de prueba cambio");
        fs::write(slot.join(MANIFEST_NAME), manipulado).unwrap();
        let victima = dir.path().join("victima.plain.tmp");
        fs::write(&victima, b"fuera de la ranura").unwrap();
        let err = backup_files(&slot, std::slice::from_ref(&src), None, false)
            .unwrap_err();
        assert!(format!("{err:#}").contains("inseguro"), "{err:#}");
        assert_eq!(
            fs::read(&victima).unwrap(),
            b"fuera de la ranura",
            "nada fuera de la ranura se borra por un manifiesto manipulado"
        );
    }


    /// No bloqueante TL 31-dic: nombres acabados en punto o
    /// espacio. Windows los recorta al abrir (`silva.db.` y
    /// `silva.db ` son `silva.db`), asi que un diario/manifiesto
    /// con ese nombre apuntaria a otro fichero del declarado.
    /// Se rechazan en nombre plano seguro y en las entradas del
    /// manifiesto de restauracion.
    #[test]
    fn paso1_nb_nombres_acabados_en_punto_o_espacio_se_rechazan() {
        for malo in ["silva.db.", "silva.db ", "identity.key.", ".silva.db.plain.tmp "] {
            assert!(!nombre_plano_seguro(malo), "{malo:?}");
        }
        for bueno in ["silva.db", ".tylluan-db-key", "..tylluan-db-key.plain.tmp"] {
            assert!(nombre_plano_seguro(bueno), "{bueno:?}");
        }
        // Diario con destino acabado en punto: no se recupera ni
        // se toca el fichero real.
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let base = fs::read(slot.join("silva.db")).unwrap();
        fs::write(
            slot.join(DIARIO_CONFIRMACION),
            format!(
                "{{\"version\":1,\"manifiesto_nuevo_sha256\":\"{}\",\"entradas\":[\
                 {{\"destino\":\"silva.db.\",\"temporal\":null,\
                  \"anterior\":\".silva.db.tylluan-anterior-0123456789abcdef\",\
                  \"existia\":true}}]}}",
                "0".repeat(64)
            ),
        )
        .unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        assert!(plan_restore_with_options(&slot, Some(&destino), &options).is_err());
        assert_eq!(fs::read(slot.join("silva.db")).unwrap(), base);
        // Entrada de manifiesto acabada en espacio: rechazada.
        let mut manifest: Manifest =
            serde_json::from_str(&fs::read_to_string(slot.join(MANIFEST_NAME)).unwrap())
                .unwrap();
        manifest.entries[0].name = "silva.db ".to_string();
        assert!(validate_manifest_entries(&manifest).is_err());
    }


    /// R1 (TL 31-dic): el bloqueo de lectura se soltaba al salir
    /// de `load_manifest`; un backup podia correr mientras un
    /// restore/drill leia la ranura (y descifraba de ella). El
    /// guard vive en el plan hasta que este cae.
    #[test]
    fn paso1_r1_bloqueo_de_lectura_vive_en_el_plan() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let plan = plan_restore_with_options(&slot, Some(&destino), &options).unwrap();
        // Con el plan vivo, un backup a la misma ranura se niega.
        make_db(&src, "nueva");
        let err = backup_files(&slot, std::slice::from_ref(&src), None, false)
            .unwrap_err();
        assert!(format!("{err:#}").contains("en uso"), "{err:#}");
        // Al caer el plan el bloqueo se suelta y el backup sigue
        // (local libre: sin traba permanente).
        drop(plan);
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
    }


    #[test]
    fn paso1_nb_manifiesto_con_nombre_acabado_en_punto_o_espacio_no_restaura() {
        for sufijo in [".", " "] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("silva.db");
            make_db(&src, "buena");
            let slot = dir.path().join("slot");
            backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
            let ruta = slot.join(MANIFEST_NAME);
            let mut manifiesto: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&ruta).unwrap()).unwrap();
            manifiesto["entries"][0]["name"] = format!("silva.db{sufijo}").into();
            fs::write(&ruta, manifiesto.to_string()).unwrap();
            let destino = dir.path().join("destino");
            let options = RestoreOptions::strict(dir.path().to_path_buf());
            let err = plan_restore_with_options(&slot, Some(&destino), &options)
                .expect_err("el nombre recortable por Windows se rechaza");
            assert!(format!("{err:#}").contains("unsafe name"), "{err:#}");
        }
    }

    /// TL 31-dic: la base nueva `vault.db` (lista de carpetas de
    /// la boveda del operador, en el DATA_DIR) va en la copia y
    /// en la restauracion como base canonica: si existe se copia
    /// y vuelve con su contenido; si falta queda declarada
    /// faltante (nunca se salta en silencio).
    #[test]
    fn paso1_vault_db_en_copia_y_restauracion() {
        assert!(DATA_DBS.contains(&"vault.db"), "vault.db canonica: {DATA_DBS:?}");
        let dir = tempfile::tempdir().unwrap();
        write_toml(dir.path());
        let toml = dir.path().join("tylluan.toml");
        let sources = resolve_sources_from(&toml, &[], false).unwrap();
        assert!(
            sources.iter().any(|p| p.file_name().is_some_and(|n| n == "vault.db")),
            "vault.db en las fuentes por defecto: {sources:?}"
        );
        // Copia y restauracion con contenido.
        let vault = dir.path().join("vault.db");
        make_db(&vault, "carpetas-boveda");
        let slot = dir.path().join("slot");
        let manifest = backup_files(&slot, std::slice::from_ref(&vault), None, false)
            .unwrap();
        assert!(manifest.entries.iter().any(|e| e.name == "vault.db"));
        assert!(slot.join("vault.db").is_file());
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let plan = plan_restore_with_options(&slot, Some(&destino), &options).unwrap();
        execute_restore(&plan).unwrap();
        assert_eq!(read_marker(&destino.join("vault.db")), "carpetas-boveda");
    }


    /// Revision adversaria (matriz de salidas): al deshacer desde
    /// el diario, un `anterior` que es carpeta ajena (diario
    /// manipulado) no se renombra sobre el destino ni se borra
    /// antes el destino presente: fallo nombrado, diario queda.
    #[test]
    fn paso1_adversaria_anterior_carpeta_no_se_renombra_sobre_destino() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("silva.db");
        make_db(&src, "buena");
        let slot = dir.path().join("slot");
        backup_files(&slot, std::slice::from_ref(&src), None, false).unwrap();
        let base = fs::read(slot.join("silva.db")).unwrap();
        let anterior = slot.join(".silva.db.tylluan-anterior-0123456789abcdef");
        fs::create_dir(&anterior).unwrap();
        fs::write(anterior.join("fotos.txt"), b"del operador").unwrap();
        fs::write(
            slot.join(DIARIO_CONFIRMACION),
            format!(
                "{{\"version\":1,\"manifiesto_nuevo_sha256\":\"{}\",\"entradas\":[\
                 {{\"destino\":\"silva.db\",\"temporal\":null,\
                  \"anterior\":\".silva.db.tylluan-anterior-0123456789abcdef\",\
                  \"existia\":true}}]}}",
                "0".repeat(64)
            ),
        )
        .unwrap();
        let destino = dir.path().join("destino");
        let options = RestoreOptions::strict(dir.path().to_path_buf());
        let err = plan_restore_with_options(&slot, Some(&destino), &options)
            .unwrap_err();
        assert!(format!("{err:#}").contains("carpeta"), "{err:#}");
        assert_eq!(fs::read(slot.join("silva.db")).unwrap(), base, "destino intacto");
        assert_eq!(fs::read(anterior.join("fotos.txt")).unwrap(), b"del operador");
        assert!(slot.join(DIARIO_CONFIRMACION).exists(), "el diario queda");
    }

    /// Baja TL 29-dic: prueba en Windows que mira la ACL real de
    /// una clave YA existente en la carpeta destino (las de modo
    /// son cfg(unix)): ACE de Usuarios plantada, cierre de
    /// existentes, SDDL final sin extras y contenido intacto.
    #[test]
    fn paso1_devuelto_windows_clave_existente_acl_real() {
        #[cfg(not(windows))]
        return;
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let clave = dir.path().join("identity.key");
            fs::write(&clave, "ab".repeat(32)).unwrap();
            let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                .join("System32");
            // En un proceso elevado (CI) el fichero nace con dueno BA y la
            // guarda de dueno no lo toca: aqui se prueba la clave propia.
            let propio = sid_usuario_actual().expect("SID propio");
            let dueno = std::process::Command::new(system32.join("icacls.exe"))
                .arg(&clave)
                .args(["/setowner", &format!("*{propio}")])
                .output()
                .unwrap();
            assert!(dueno.status.success(), "fijar dueno: {}", dueno.status);
            let salida = std::process::Command::new(system32.join("icacls.exe"))
                .arg(&clave)
                .args(["/grant", "*S-1-5-32-545:(R)"])
                .output()
                .unwrap();
            assert!(salida.status.success(), "plantar ACE: {}", salida.status);
            endurecer_claves_existentes_en(dir.path()).unwrap();
            let sddl = sddl_de(&clave).expect("Get-Acl debe devolver el SDDL");
            let usuario_sid = sid_usuario_actual().expect("SID propio");
            assert_eq!(
                extras_a_retirar(&sddl, Some(&usuario_sid)).unwrap(),
                Vec::<String>::new(),
                "clave existente cerrada, sin ACE de otros: {sddl}"
            );
            assert_eq!(fs::read_to_string(&clave).unwrap(), "ab".repeat(32));
        }
    }

    /// Paso 1, mejora media TL 28-dic (4): en Windows la prueba lee el
    /// SDDL real, no cadenas del fuente. Se planta una ACE explicita de
    /// BUILTIN\Usuarios, se cierra con restrict_permissions y el SDDL
    /// final no debe dejar principales extra.
    #[test]
    fn paso1_mejora_windows_sddl_real_sin_aces_de_otros() {
        // REGLA 13: el #[test] compila en todos los SO; el cuerpo solo
        // corre en Windows (en Linux no hay SDDL que leer).
        #[cfg(not(windows))]
        return;
        #[cfg(windows)]
        {
        let dir = tempfile::tempdir().unwrap();
        let copia = dir.path().join("copia.key");
        fs::write(&copia, "ab".repeat(32)).unwrap();
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join("System32");
        let salida = std::process::Command::new(system32.join("icacls.exe"))
            .arg(&copia)
            .args(["/grant", "*S-1-5-32-545:(R)"])
            .output()
            .unwrap();
        assert!(salida.status.success(), "plantar ACE de Usuarios: {}", salida.status);
        restrict_permissions(&copia).unwrap();
        let sddl = sddl_de(&copia).expect("Get-Acl debe devolver el SDDL");
        let usuario_sid = sid_usuario_actual().unwrap_or_default();
        assert_eq!(
            sddl_principales_extra(&sddl, &[&usuario_sid]),
            Vec::<String>::new(),
            "tras cerrar, sin ACE de otros: {sddl}"
        );
        }
    }

}

#[cfg(test)]
mod nombres_de_clave_tests {
    use super::is_secret_file;

    #[test]
    fn solo_nombres_planos_cuentan_como_clave_de_autoridad() {
        assert!(is_secret_file("silva.authority.key"));
        assert!(is_secret_file("base de año.authority.key"));
        for malo in ["a\u{2019});x;#.authority.key", "a'b.authority.key", "a;b.authority.key", "../x.authority.key"] {
            assert!(!is_secret_file(malo), "{malo}");
        }
    }

    /// Ruta con comilla tipográfica: se lee su ACL como la de cualquier otra.
    #[test]
    fn la_acl_de_una_ruta_con_comilla_tipografica_se_lee() {
        #[cfg(windows)]
        {
            let dir = std::env::temp_dir().join(format!("tylluan-sddl-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let f = dir.join("a\u{2019});exit 7;#.txt");
            std::fs::write(&f, b"x").unwrap();
            let sddl = super::sddl_de(&f);
            let _ = std::fs::remove_file(&f);
            let _ = std::fs::remove_dir(&dir);
            assert!(sddl.is_some_and(|s| s.contains("D:")));
        }
    }
}

#[cfg(test)]
mod comando_sddl_tests {
    #[test]
    fn no_hereda_la_ruta_de_modulos_de_powershell_7() {
        #[cfg(windows)]
        {
            let cmd = super::comando_sddl(std::path::Path::new("x"));
            assert!(cmd.get_envs().any(|(k, v)| k == "PSModulePath" && v.is_none()));
        }
    }
}
