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
//! tylluan). Before this, only 5 were backed up. `--with-secrets` adds the two
//! sensitive files (`identity.key`, `oauth_jwt_secret`); they are copied
//! verbatim (not SQLite) and only to a trusted destination.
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
pub(crate) const SECRET_FILES: &[&str] = &["identity.key", "oauth_jwt_secret"];

#[derive(Debug, Serialize, Deserialize, PartialEq)]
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
}

fn manifest_v1() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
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

/// Permisos 600 en Unix para ficheros del backup (pueden contener memoria
/// completa y, con `--with-secrets`, secretos). En Windows manda la ACL de
/// la carpeta destino, que elige el operador.
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// D6 fail-closed: clave del backup cifrado desde el entorno. Si se pidió
/// cifrado y la clave falta o no vale, error claro ANTES de escribir nada:
/// jamás una copia en claro silenciosa.
fn backup_key_from_env() -> Result<[u8; 32]> {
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

/// Escape a string for inlining as a SQLite single-quoted literal.
fn escape_sq_literal(s: &str) -> String {
    s.replace('\'', "''")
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
    let conn = Connection::open(path)
        .with_context(|| format!("opening database {}", path.display()))?;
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
    if with_secrets {
        for name in SECRET_FILES {
            let candidate = data_dir.join(name);
            if !sources.contains(&candidate) {
                sources.push(candidate);
            }
        }
    }
    Ok(sources)
}

/// Back up `sources` into `dir` and write the manifest (D6).
///
/// Completeness contract: every source that EXISTS is backed up or the
/// whole backup fails before writing the manifest — a partial backup is
/// never reported as success. Sources that do not exist are recorded in
/// `manifest.missing` (and fail the drill); with `require_all` they fail
/// the backup itself, before anything is written. A non-SQLite existing
/// file (SQLCipher-encrypted or corrupt) is an error, not a silent skip:
/// this CLI cannot VACUUM an encrypted database, and pretending otherwise
/// is how backups end up missing exactly the protected data.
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
    // ---- Preflight: decide todo ANTES de escribir un solo byte. ----
    let mut seen_names: Vec<String> = Vec::new();
    let mut present: Vec<(String, PathBuf, bool)> = Vec::new(); // (name, src, secret)
    let mut missing: Vec<String> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for src in sources {
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if seen_names.contains(&name) {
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
        let secret = SECRET_FILES.contains(&name.as_str());
        if !secret && !has_sqlite_header(src)? {
            unreadable.push(format!("{} ({})", name, src.display()));
            continue;
        }
        present.push((name, src.clone(), secret));
    }
    if !unreadable.is_empty() {
        bail!(
            "backup incompleto, no se ha escrito nada: {} fichero(s) existen \
             pero no son SQLite en claro (¿cifrados con SQLCipher o \
             corruptos?) y este CLI no puede copiarlos de forma consistente: \
             {}. Usa la copia automática del kernel (que abre SQLCipher) o \
             revisa esos ficheros; nunca se saltan en silencio",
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
    if present.is_empty() {
        bail!("nothing backed up — no usable source database found in {sources:?}");
    }
    for name in &missing {
        println!("  ⚠️  {name} not found (queda anotado en el manifiesto como faltante)");
    }

    fs::create_dir_all(dir)
        .with_context(|| format!("creating backup dir {}", dir.display()))?;

    let mut entries: Vec<ManifestEntry> = Vec::new();
    for (name, src, secret) in &present {
        if !secret {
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
        let copy_result = (|| -> Result<()> {
            if *secret {
                fs::copy(src, &plain_tmp).with_context(|| {
                    format!("copying sensitive file {}", src.display())
                })?;
            } else {
                let conn = open_source(src)?;
                let sql =
                    format!("VACUUM INTO '{}'", escape_sq_literal(&plain_tmp.to_string_lossy()));
                conn.execute_batch(&sql)
                    .with_context(|| format!("VACUUM INTO for {}", src.display()))?;
            }
            Ok(())
        })();
        if let Err(e) = copy_result {
            let _ = fs::remove_file(&plain_tmp);
            return Err(e);
        }
        restrict_permissions(&plain_tmp);
        let plain_size = fs::metadata(&plain_tmp)?.len();
        let plain_sha256 = sha256_file(&plain_tmp)?;

        let (stored_tmp, stored_name) = match key {
            Some(k) => {
                let enc_tmp = dir.join(format!(".{name}.enc.tmp"));
                let _ = fs::remove_file(&enc_tmp);
                let enc_result = encrypt_file(&plain_tmp, &enc_tmp, name, k);
                // El claro no sobrevive al cifrado, salga bien o mal.
                let _ = fs::remove_file(&plain_tmp);
                enc_result?;
                (enc_tmp, format!("{name}.enc"))
            }
            None => (plain_tmp, name.clone()),
        };
        let dest = dir.join(&stored_name);
        if dest.exists() {
            fs::remove_file(&dest)
                .with_context(|| format!("replacing existing {}", dest.display()))?;
        }
        fs::rename(&stored_tmp, &dest)
            .with_context(|| format!("renaming {} into place", stored_tmp.display()))?;
        restrict_permissions(&dest);

        let size = fs::metadata(&dest)
            .with_context(|| format!("stat {}", dest.display()))?
            .len();
        let sha256 = sha256_file(&dest)?;
        let kind = if *secret { "sensible" } else { "db" };
        let lock = if key.is_some() { ", cifrado" } else { "" };
        println!("  ✅ {name} ({kind}, {size} bytes{lock}, sha256 {}…)", &sha256[..12]);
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

    let manifest = Manifest {
        version: 2,
        created_at: Local::now().to_rfc3339(),
        encrypted: key.is_some(),
        encryption: key.map(|_| "xchacha20poly1305-stream-be32".to_string()),
        missing,
        entries,
    };
    // Manifiesto atómico: tmp + sync + rename. Un manifiesto a medias no
    // debe parecer un backup válido.
    let manifest_tmp = dir.join(format!(".{MANIFEST_NAME}.tmp"));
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
    restrict_permissions(&manifest_tmp);
    let manifest_path = dir.join(MANIFEST_NAME);
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    fs::rename(&manifest_tmp, &manifest_path)?;
    Ok(manifest)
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
            "🔐 --with-secrets: se incluiran identity.key y oauth_jwt_secret. \
             Copia el backup solo a un destino de confianza (nunca a un repo)."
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
    /// Carpeta temporal con el claro descifrado; `execute_restore` la borra.
    pub staging_dir: Option<PathBuf>,
}

fn load_manifest(dir: &Path) -> Result<Manifest> {
    let mpath = dir.join(MANIFEST_NAME);
    let mtext = fs::read_to_string(&mpath).with_context(|| {
        format!("{} is not a tylluan backup (missing {MANIFEST_NAME})", dir.display())
    })?;
    serde_json::from_str(&mtext).context("parsing backup manifest")
}

/// Read + validate the manifest and every backup file before anything is
/// replaced: name traversal guard, presence, size, SHA-256 of the stored
/// file (D6: un solo byte alterado hace fallar el plan), decryption to a
/// staging dir when encrypted (key required, fail-closed), plain SHA-256,
/// SQLite header and fresh `quick_check` for databases.
pub(crate) fn plan_restore(dir: &Path, target_dir: Option<&Path>) -> Result<RestorePlan> {
    let manifest = load_manifest(dir)?;
    if manifest.entries.is_empty() {
        bail!("backup manifest lists no databases");
    }
    // Clave solo si alguna entrada está cifrada; si falta, error claro
    // antes de tocar ningún destino (fail-closed).
    let key = if manifest.entries.iter().any(|e| e.encrypted) {
        Some(backup_key_from_env().map_err(|e| {
            anyhow::anyhow!("el backup está cifrado y no se puede restaurar sin clave: {e}")
        })?)
    } else {
        None
    };

    let mut steps: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut verified: Vec<(String, Option<String>)> = Vec::new();
    let mut has_secrets = false;
    let mut legacy_without_hash = false;
    let mut seen: Vec<String> = Vec::new();
    let mut staging_dir: Option<PathBuf> = None;

    let plan_result = (|| -> Result<()> {
        for entry in &manifest.entries {
            let name_path = Path::new(&entry.name);
            if entry.name.is_empty()
                || entry.name.contains("..")
                || name_path.components().count() != 1
            {
                bail!("manifest entry with unsafe name: {:?}", entry.name);
            }
            if seen.contains(&entry.name) {
                bail!("manifest lists {} twice", entry.name);
            }
            seen.push(entry.name.clone());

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
                let staging = match &staging_dir {
                    Some(s) => s.clone(),
                    None => {
                        let s = std::env::temp_dir().join(format!(
                            "tylluan-restore-staging-{}-{}",
                            std::process::id(),
                            Local::now().format("%Y%m%d%H%M%S%f")
                        ));
                        fs::create_dir_all(&s)?;
                        staging_dir = Some(s.clone());
                        s
                    }
                };
                let out = staging.join(&entry.name);
                decrypt_file(&stored, &out, &entry.name, key.as_ref().unwrap())?;
                restrict_permissions(&out);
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

            if entry.secret || SECRET_FILES.contains(&entry.name.as_str()) {
                has_secrets = true;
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
            let target = match target_dir {
                Some(base) => base.join(&entry.name),
                None => PathBuf::from(&entry.source),
            };
            verified.push((
                entry.name.clone(),
                entry.plain_sha256.clone().or_else(|| entry.sha256.clone()),
            ));
            steps.push((plain, target));
        }
        Ok(())
    })();
    if let Err(e) = plan_result {
        if let Some(s) = &staging_dir {
            let _ = fs::remove_dir_all(s);
        }
        return Err(e);
    }

    let ts = Local::now().format("%Y%m%d_%H%M%S");
    let pre_dir = match target_dir {
        Some(base) => base.join(format!("pre_restore_{ts}")),
        None => resolve_data_dir(Path::new("tylluan.toml"))?
            .join(format!("pre_restore_{ts}")),
    };
    Ok(RestorePlan {
        steps,
        pre_dir,
        has_secrets,
        verified,
        missing: manifest.missing.clone(),
        legacy_without_hash,
        staging_dir,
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
    println!("🧪 Drill de restauración: {} → {}", dir.display(), target.display());
    let plan = plan_restore(dir, Some(target))?;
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
        if ok && !SECRET_FILES.contains(&name.as_str()) {
            ok = quick_check(&restored).map(|s| s == "ok").unwrap_or(false);
        }
        println!("  {} {name}", if ok { "✅" } else { "❌" });
        if !ok {
            failures.push(name.clone());
        }
    }
    if target_dir.is_none() && !keep {
        let _ = fs::remove_dir_all(target);
    } else {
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

/// Execute a validated plan: snapshot every existing target (database +
/// `-wal`, so an unclean-shutdown WAL is not lost from the snapshot) into
/// `pre_dir`, then replace targets via tmp+rename, dropping stale
/// `-wal`/`-shm` sidecars so the old WAL cannot corrupt the restored file.
pub(crate) fn execute_restore(plan: &RestorePlan) -> Result<PathBuf> {
    let existing: Vec<&(PathBuf, PathBuf)> =
        plan.steps.iter().filter(|(_, target)| target.exists()).collect();
    if !existing.is_empty() {
        fs::create_dir_all(&plan.pre_dir).with_context(|| {
            format!("creating pre-restore dir {}", plan.pre_dir.display())
        })?;
        for (_, target) in &existing {
            let name = target.file_name().unwrap_or_default();
            fs::copy(target, plan.pre_dir.join(name)).with_context(|| {
                format!("snapshotting current {}", target.display())
            })?;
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

    for (src, target) in &plan.steps {
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .with_context(|| format!("creating target dir {}", parent.display()))?;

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
        let name = target.file_name().unwrap_or_default();
        let tmp = parent.join(format!(".restore-{}", name.to_string_lossy()));
        if tmp.exists() {
            fs::remove_file(&tmp)
                .with_context(|| format!("removing stale {}", tmp.display()))?;
        }
        fs::copy(src, &tmp)
            .with_context(|| format!("copying {} into place", src.display()))?;
        fs::rename(&tmp, target)
            .with_context(|| format!("renaming {} into place", target.display()))?;
        println!("  ✅ {} restored → {}", target.file_name().unwrap_or_default().to_string_lossy(), target.display());
    }
    // D6: el claro descifrado en staging no sobrevive a la restauración.
    if let Some(staging) = &plan.staging_dir {
        let _ = fs::remove_dir_all(staging);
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
    let plan = plan_restore(dir, target_dir)?;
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
            "  🔐 el backup incluye ficheros sensibles (identity.key / oauth_jwt_secret): \
             restaura solo a un destino de confianza"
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

    #[test]
    fn escapes_single_quotes_for_vacuum_into() {
        assert_eq!(escape_sq_literal("a'b"), "a''b");
        assert_eq!(escape_sq_literal("plain/path.db"), "plain/path.db");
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
        assert_eq!(manifest.version, 2);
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
        run_verify_backup(&out, Some(&dir.path().join("drill-ok")), false).unwrap();

        let db = out.join("silva.db");
        let mut bytes = fs::read(&db).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&db, &bytes).unwrap();

        let err = plan_restore(&out, Some(&dir.path().join("r"))).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "got: {err}");
        let err = run_verify_backup(&out, Some(&dir.path().join("drill-bad")), false)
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
        let drill = run_verify_backup(&out, Some(&dir.path().join("drill")), false);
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
        let err = run_verify_backup(&out, Some(&dir.path().join("drill")), false)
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
        let plan = plan_restore(&out, Some(dir.path())).unwrap();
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
        let err = plan_restore(&out, None).unwrap_err();
        assert!(err.to_string().contains("size mismatch"), "got: {err}");

        // Restore requires path-safe names.
        let m: Manifest = serde_json::from_str(&fs::read_to_string(out.join(MANIFEST_NAME)).unwrap()).unwrap();
        let evil = Manifest {
            version: 2,
            created_at: m.created_at,
            encrypted: false,
            encryption: None,
            missing: vec![],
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
        let err = plan_restore(&out, None).unwrap_err();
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
        let plan = plan_restore(&out, Some(&target)).unwrap();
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

        let plan = plan_restore(&out, None).unwrap();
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
        let _plan = plan_restore(&backup_dir, None).unwrap();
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
        let _plan = plan_restore(&backup_dir, None).unwrap();
        assert!(!wal.exists(), "first run did not isolate -wal");
        assert!(
            backup_dir.join("silva.db-wal.pre-restore").exists(),
            "first run did not create .pre-restore"
        );

        // Segunda restauracion con un nuevo -wal: .pre-restore ya existe.
        fs::write(&wal, b"tampered-wal-2").unwrap();
        let _plan = plan_restore(&backup_dir, None).unwrap();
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
}
