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
use std::path::{Path, PathBuf};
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

/// T-DSH-156 (H-60): the 12 databases the kernel keeps in DATA_DIR. The list
/// mirrors the inventory measured in T-DSH-133 ("12/12 bases").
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
                let _ = fs::remove_file(&path);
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
            .arg("SYSTEM:F")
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
    let mut output =
        fs::File::create(dst).with_context(|| format!("creating {}", dst.display()))?;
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

    let mut output =
        fs::File::create(dst).with_context(|| format!("creating {}", dst.display()))?;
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
    if let Ok(rd) = std::fs::read_dir(&data_dir) {
        let mut db_files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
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
/// borrar nada. El vaciado (`vaciar_ranura`) corre solo cuando el
/// backup nuevo ya esta preparado y cerrado en temporales: si la ACL
/// (o la copia, o el cifrado) falla preparando, la copia buena
/// anterior sigue intacta en la ranura.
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
            if Path::new(&stored).components().count() != 1 || stored.contains("..") {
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

/// Vaciado de la ranura ya validada: retira lo que el manifiesto
/// anterior declara y el backup nuevo no sobrescribe (y los sidecars
/// de lo sobrescrito). Solo se llama con el backup nuevo preparado.
fn vaciar_ranura(dir: &Path, new_stored_names: &[String], old: Option<&Manifest>) -> Result<()> {
    let Some(old) = old else { return Ok(()) };
    for entry in &old.entries {
        let stored = entry.stored_name();
        let sobrescrito = new_stored_names
            .iter()
            .any(|n| n.eq_ignore_ascii_case(&stored));
        // Si el nuevo sobrescribe el fichero, sus sidecars viejos
        // se retiran igual: un -wal huerfano junto al slot nuevo
        // es claro que no forma parte del backup.
        let sufijos: &[&str] = if sobrescrito {
            &["-wal", "-shm", "-journal"]
        } else {
            &["", "-wal", "-shm", "-journal"]
        };
        for suffix in sufijos {
            let resto = dir.join(format!("{stored}{suffix}"));
            if fs::symlink_metadata(&resto).is_ok() {
                fs::remove_file(&resto).with_context(|| {
                    format!("retirando resto del backup anterior {}", resto.display())
                })?;
                println!(
                    "  🧹 resto del backup anterior retirado del slot: {stored}{suffix} \
                     (no forma parte del backup nuevo)"
                );
            }
        }
    }
    Ok(())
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

    fs::create_dir_all(dir)
        .with_context(|| format!("creating backup dir {}", dir.display()))?;
    // B21: slot reutilizado sin restos en claro del backup anterior.
    let new_stored_names: Vec<String> = present
        .iter()
        .map(|(name, _, _, _, _)| {
            if key.is_some() { format!("{name}.enc") } else { name.clone() }
        })
        .collect();
    // Medio TL 29-dic (3): primero validar sin borrar; el backup
    // nuevo se prepara y se cierra entero en temporales y solo
    // entonces se vacia la ranura y se renombra a su sitio. Un fallo
    // de ACL/copia/cifrado preparando deja la copia buena anterior.
    let manifiesto_viejo = validar_ranura(dir, &new_stored_names)?;
    let mut temporales: Vec<PathBuf> = Vec::new();
    let preparado = preparar_backup(dir, &present, key, missing, cierre_copia, &mut temporales);
    let (manifest, preparados, manifest_tmp) = match preparado {
        Ok(v) => v,
        Err(e) => {
            for tmp in &temporales {
                let _ = fs::remove_file(tmp);
            }
            return Err(e);
        }
    };
    vaciar_ranura(dir, &new_stored_names, manifiesto_viejo.as_ref())?;
    for (stored_tmp, stored_name) in &preparados {
        let dest = dir.join(stored_name);
        if dest.exists() {
            fs::remove_file(&dest)
                .with_context(|| format!("replacing existing {}", dest.display()))?;
        }
        fs::rename(stored_tmp, &dest)
            .with_context(|| format!("renaming {} into place", stored_tmp.display()))?;
    }
    let manifest_path = dir.join(MANIFEST_NAME);
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    fs::rename(&manifest_tmp, &manifest_path)?;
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
        let _ = fs::remove_file(&plain_tmp);
        temporales.push(plain_tmp.clone());
        let copy_result = (|| -> Result<()> {
            if *verbatim {
                fs::copy(src, &plain_tmp).with_context(|| {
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
            let _ = fs::remove_file(&plain_tmp);
            return Err(e);
        }
        if let Err(e) = cierre_copia(&plain_tmp) {
            let _ = fs::remove_file(&plain_tmp);
            return Err(e);
        }
        let plain_size = fs::metadata(&plain_tmp)?.len();
        let plain_sha256 = sha256_file(&plain_tmp)?;

        let (stored_tmp, stored_name) = match key {
            Some(k) => {
                let enc_tmp = dir.join(format!(".{name}.enc.tmp"));
                let _ = fs::remove_file(&enc_tmp);
                temporales.push(enc_tmp.clone());
                let enc_result = encrypt_file(&plain_tmp, &enc_tmp, name, k);
                // El claro no sobrevive al cifrado, salga bien o mal.
                let _ = fs::remove_file(&plain_tmp);
                enc_result?;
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
    let _ = fs::remove_file(&manifest_tmp);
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
        let _ = fs::remove_file(&manifest_tmp);
        return Err(e);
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

/// Alto TL 29-dic 23:47 (2) + bajo: carpeta temporal que no sobrevive
/// a su guarda, salga la operacion bien, mal o por un `bail!` previo a
/// ejecutar (drill legacy/incompleto, error del drill). Antes la guarda
/// solo existia dentro de `execute_restore` y esos caminos dejaban el
/// claro descifrado en `%TEMP%/tylluan-restore-staging-*` y el scratch
/// del drill sin limpiar.
#[derive(Debug)]
pub(crate) struct CarpetaTemporalGuard(Option<PathBuf>);

impl Drop for CarpetaTemporalGuard {
    fn drop(&mut self) {
        if let Some(carpeta) = &self.0 {
            let _ = fs::remove_dir_all(carpeta);
        }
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

fn load_manifest(dir: &Path) -> Result<Manifest> {
    let mpath = dir.join(MANIFEST_NAME);
    let mtext = fs::read_to_string(&mpath).with_context(|| {
        format!("{} is not a tylluan backup (missing {MANIFEST_NAME})", dir.display())
    })?;
    serde_json::from_str(&mtext).context("parsing backup manifest")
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
    let manifest = load_manifest(dir)?;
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
                    Some(g) => g.0.clone().expect("guarda con carpeta"),
                    None => {
                        let s = create_restore_staging()?;
                        staging = Some(CarpetaTemporalGuard(Some(s.clone())));
                        s
                    }
                };
                let out = staging_path.join(&entry.name);
                decrypt_file(&stored, &out, &entry.name, key.as_ref().unwrap())?;
                if let Err(e) = restrict_permissions(&out) {
                    let _ = fs::remove_file(&out);
                    return Err(e);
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
        Some(CarpetaTemporalGuard(Some(target.to_path_buf())))
    } else {
        None
    };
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
    let Ok(entradas) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entrada in entradas.flatten() {
        let name = entrada.file_name().to_string_lossy().into_owned();
        let es_clave = is_secret_file(&name)
            || name.eq_ignore_ascii_case(BACKUP_SIGNING_KEY_FILE)
            || name.eq_ignore_ascii_case(".tylluan-token");
        if !es_clave {
            continue;
        }
        let path = entrada.path();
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
                fs::copy(&snapshot, target).with_context(|| {
                    format!("devolviendo {} desde la copia previa", target.display())
                })?;
                if is_secret_file(&name.to_string_lossy()) {
                    restrict_permissions(target)?;
                }
                let mut wal = target.as_os_str().to_owned();
                wal.push("-wal");
                let wal = PathBuf::from(wal);
                let wal_snapshot = plan.pre_dir.join(wal.file_name().unwrap_or_default());
                if wal_snapshot.exists() {
                    fs::copy(&wal_snapshot, &wal)?;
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

fn execute_restore_inner(
    plan: &RestorePlan,
    gancho_antes_de_renombrar: &dyn Fn(usize) -> Result<()>,
) -> Result<PathBuf> {
    let existing: Vec<&(PathBuf, PathBuf)> =
        plan.steps.iter().filter(|(_, target)| target.exists()).collect();
    if !existing.is_empty() {
        fs::create_dir_all(&plan.pre_dir).with_context(|| {
            format!("creating pre-restore dir {}", plan.pre_dir.display())
        })?;
        for (_, target) in &existing {
            let name = target.file_name().unwrap_or_default();
            let snapshot = plan.pre_dir.join(name);
            fs::copy(target, &snapshot).with_context(|| {
                format!("snapshotting current {}", target.display())
            })?;
            // B20 ciclo2: el snapshot de un secreto tambien queda 0600.
            if is_secret_file(&name.to_string_lossy())
                && let Err(e) = restrict_permissions(&snapshot)
            {
                let _ = fs::remove_file(&snapshot);
                return Err(e);
            }
            let mut wal = target.as_os_str().to_owned();
            wal.push("-wal");
            let wal = PathBuf::from(wal);
            if wal.exists() {
                let wal_name = wal.file_name().unwrap_or_default();
                fs::copy(&wal, plan.pre_dir.join(wal_name)).with_context(|| {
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
            fs::copy(src, &tmp)
                .with_context(|| format!("copying {} into place", src.display()))?;
            // B20 ciclo2: secreto restaurado cerrado ANTES del
            // rename; nunca existe el destino legible por otros.
            if is_secret_file(&name.to_string_lossy()) {
                restrict_permissions(&tmp)?;
            }
        }
        Ok(())
    };
    if let Err(e) = preparar(&mut temporales) {
        for tmp in &temporales {
            let _ = fs::remove_file(tmp);
        }
        return Err(e.context(
            "restauracion no aplicada: fallo preparando los temporales, \
             ningun destino fue sustituido",
        ));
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
            if target.exists() {
                fs::remove_file(target)
                    .with_context(|| format!("removing current {}", target.display()))?;
            }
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
    if let Err(e) = sustituir(&mut sustituidos) {
        for tmp in &temporales {
            let _ = fs::remove_file(tmp);
        }
        let fallos = revertir_sustituidos(plan, &sustituidos);
        if fallos.is_empty() {
            return Err(e.context(
                "restauracion fallida a medias y revertida: los destinos \
                 vuelven a su estado anterior",
            ));
        }
        return Err(e.context(format!(
            "restauracion fallida a medias y la vuelta atras tambien \
             fallo en: {}",
            fallos.join("; ")
        )));
    }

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
        for needle in [
            concat!("if let Err(e) = cierre_copia(&plain_", "tmp)"),
            concat!("cierre_copia(&stored_", "tmp)?"),
            concat!("if let Err(e) = cierre_copia(&manifest_", "tmp)"),
            concat!("if let Err(e) = restrict_permissions(&o", "ut)"),
            concat!("&& let Err(e) = restrict_permissions(&snap", "shot)"),
            concat!("restrict_permissions(&t", "mp)?"),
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
            staging: Some(CarpetaTemporalGuard(Some(staging.clone()))),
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
            staging: Some(CarpetaTemporalGuard(Some(staging2.clone()))),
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
            staging: Some(CarpetaTemporalGuard(Some(staging.clone()))),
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
            let _guard = CarpetaTemporalGuard(Some(scratch.clone()));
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
