//! Oleada3-C: abrir bases SQLCipher desde el CLI (`backup`, `repair-fts`)
//! con la MISMA clave que usa el kernel, para que el cifrado en reposo por
//! defecto del binario oficial no deje al operador sin backup ni reparación.
//!
//! Reglas (anti-jaula + fail-closed):
//! - El CLI nunca genera una clave nueva: solo lee la existente
//!   (`TYLLUAN_DB_KEY` > llavero del sistema > semilla `.tylluan-db-key`,
//!   el mismo orden que `config::ensure_db_key` del kernel).
//! - Una base en claro se abre como siempre, sin pedir clave.
//! - Una base cifrada sin clave válida es error duro en llano; nunca se
//!   copia «a ciegas» ni se salta en silencio.
//! - Sin la feature `encryption` (compilación a mano), una base cifrada
//!   también es error en llano con el camino de salida.
//!
//! B33: la clave depende de la identidad estable de la instalacion
//! (`.tylluan-install-id` dentro de la carpeta de datos), no de como se
//! escriba la ruta. El CLI lee esa identidad (nunca la crea) y prueba
//! primero la cuenta/dominio estables; despues, para instalaciones
//! legadas aun sin migrar, las variantes equivalentes de la ruta, y
//! manda la que abre la base.

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::io::Read;
use std::path::Path;
#[cfg(feature = "encryption")]
use std::path::PathBuf;

pub(crate) const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// ¿El fichero es un SQLite en claro (o está vacío/ausente, que SQLite
/// trata como base nueva)? `false` = cifrado SQLCipher o corrupto.
pub(crate) fn looks_plaintext(path: &Path) -> Result<bool> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let mut buf = [0u8; 16];
    let mut filled = 0usize;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
    Ok(filled == 0 || (filled == 16 && &buf == SQLITE_MAGIC))
}

fn open_flags(readonly: bool) -> OpenFlags {
    if readonly {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    }
}

/// Abre una base en claro o cifrada. Devuelve también la clave usada
/// (`Some` solo si la base estaba cifrada), para exportaciones.
pub(crate) fn open_db(path: &Path, readonly: bool) -> Result<(Connection, Option<String>)> {
    if looks_plaintext(path)? {
        let conn = Connection::open_with_flags(path, open_flags(readonly))
            .with_context(|| format!("opening database {}", path.display()))?;
        return Ok((conn, None));
    }
    #[cfg(not(feature = "encryption"))]
    {
        bail!(
            "{} está cifrada con SQLCipher y este tylluan-cli se compiló sin soporte \
             de cifrado: no se puede abrir ni copiar de forma consistente. Usa el \
             binario oficial de release (ya lleva SQLCipher) o recompila con: \
             cargo build --release -p tylluan-cli --features encryption",
            path.display()
        );
    }
    #[cfg(feature = "encryption")]
    {
        let data_dir = path.parent().unwrap_or(Path::new("."));
        let candidates = key_candidates(data_dir)?;
        let mut last_err = String::new();
        for key_hex in &candidates {
            let conn = Connection::open_with_flags(path, open_flags(readonly))
                .with_context(|| format!("opening database {}", path.display()))?;
            conn.pragma_update(None, "hexkey", key_hex)
                .with_context(|| format!("aplicando la clave a {}", path.display()))?;
            match conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(())) {
                Ok(()) => return Ok((conn, Some(key_hex.clone()))),
                Err(e) => last_err = e.to_string(),
            }
        }
        bail!(
            "la clave de cifrado no abre {} ({last_err}): clave errónea o fichero \
             corrupto; no se ha tocado nada. Revisa que TYLLUAN_DB_KEY (si la defines) \
             sea la misma con la que se cifró, que ejecutas como el mismo usuario del \
             sistema (llavero) y que la carpeta de datos es la misma. Sin la clave, la \
             base cifrada no se puede recuperar: restaura tu copia de seguridad",
            path.display()
        );
    }
}

/// Copia consistente de `src` a `dst` en claro (temporal interno del
/// backup cifrado: nunca se publica en claro si la fuente estaba cifrada,
/// porque `backup_files` exige clave de backup en ese caso).
/// En claro: `VACUUM INTO`. Cifrada: `sqlcipher_export` a un adjunto sin
/// clave, que produce el SQLite en claro equivalente.
pub(crate) fn copy_to_plaintext(src: &Path, dst: &Path) -> Result<()> {
    let (conn, key_used) = open_db(src, false)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let dst_sql = dst.to_string_lossy().replace('\'', "''");
    if key_used.is_none() {
        conn.execute_batch(&format!("VACUUM INTO '{dst_sql}'"))
            .with_context(|| format!("VACUUM INTO for {}", src.display()))?;
        return Ok(());
    }
    #[cfg(feature = "encryption")]
    {
        conn.execute_batch(&format!(
            "ATTACH DATABASE '{dst_sql}' AS tylluan_plain KEY ''"
        ))
        .with_context(|| format!("adjuntando temporal en claro para {}", src.display()))?;
        let exported = conn
            .query_row("SELECT sqlcipher_export('tylluan_plain')", [], |_| Ok(()))
            .map_err(anyhow::Error::from);
        let detached = conn.execute_batch("DETACH DATABASE tylluan_plain");
        exported.with_context(|| format!("exportando {} para el backup", src.display()))?;
        detached?;
        Ok(())
    }
    #[cfg(not(feature = "encryption"))]
    {
        unreachable!("open_db ya rechazó la base cifrada sin feature encryption")
    }
}

/// Escrituras equivalentes de la carpeta de datos que el kernel pudo usar
/// al fijar la clave (cuenta del llavero / sal Argon2).
#[cfg(feature = "encryption")]
fn data_dir_variants(data_dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    push(data_dir.to_path_buf());
    if let Ok(canon) = fs::canonicalize(data_dir) {
        push(canon);
    }
    let text = data_dir.to_string_lossy().into_owned();
    if let Some(stripped) = text.strip_prefix("./") {
        push(PathBuf::from(stripped));
    } else if !data_dir.is_absolute() {
        push(PathBuf::from(format!("./{text}")));
    }
    out
}

#[cfg(feature = "encryption")]
fn dbus_is_available() -> bool {
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR")
        && Path::new(&runtime).join("bus").exists()
    {
        return true;
    }
    Path::new("/run/dbus/system_bus_socket").exists()
        || std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok()
}

/// Derivación idéntica a `config::derive_key_argon2` del kernel para la
/// semilla de fichero. Si el kernel cambia la derivación, cambia aquí.
#[cfg(feature = "encryption")]
pub(crate) fn derive_key_argon2(seed: &[u8], data_dir: &Path) -> Result<String> {
    derive_key_with_domain(seed, &data_dir.to_string_lossy())
}

/// B33: derivacion con el dominio guardado en la identidad de la
/// instalacion (identica a `config::derive_key_with_domain` del kernel).
#[cfg(feature = "encryption")]
pub(crate) fn derive_key_with_domain(seed: &[u8], salt_domain: &str) -> Result<String> {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(seed);
    hasher.update(salt_domain.as_bytes());
    let hash = hasher.finalize();
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&hash[..16]);
    let argon2 = argon2::Argon2::default();
    let mut key = [0u8; 32];
    argon2
        .hash_password_into(seed, &salt, &mut key)
        .map_err(|e| anyhow::anyhow!("Argon2id key derivation failed: {e}"))?;
    Ok(key.iter().map(|b| format!("{b:02x}")).collect())
}

/// B33: identidad estable leida de la carpeta (nunca se crea aqui).
#[cfg(feature = "encryption")]
fn read_install_identity(data_dir: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(data_dir.join(".tylluan-install-id")).ok()?;
    let mut id: Option<String> = None;
    let mut salt_domain: Option<String> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("id=") {
            id = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("salt_domain=") {
            salt_domain = Some(v.trim().to_string());
        }
    }
    let id = id?;
    let salt_domain = salt_domain?;
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) || salt_domain.is_empty() {
        return None;
    }
    Some((id, salt_domain))
}

/// Claves existentes candidatas, en el orden del kernel. Nunca genera.
#[cfg(feature = "encryption")]
fn key_candidates(data_dir: &Path) -> Result<Vec<String>> {
    if let Ok(key_hex) = std::env::var("TYLLUAN_DB_KEY") {
        if key_hex.len() == 64 && key_hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(vec![key_hex]);
        }
        bail!(
            "TYLLUAN_DB_KEY debe ser una cadena de 64 caracteres hexadecimales \
             (genera una con: openssl rand -hex 32); no se ha tocado nada"
        );
    }
    let variants = data_dir_variants(data_dir);
    let mut out: Vec<String> = Vec::new();
    let mut push = |k: String| {
        if !out.contains(&k) {
            out.push(k);
        }
    };
    let identity = read_install_identity(data_dir);
    // Llavero del sistema (solo lectura: jamás se crea una entrada aquí).
    // B33: primero la cuenta estable de la instalacion, luego las
    // legadas por grafia de ruta.
    if !(cfg!(target_os = "linux") && !dbus_is_available()) {
        let mut accounts: Vec<String> = Vec::new();
        if let Some((id, _)) = &identity {
            accounts.push(format!("install:{id}"));
        }
        for variant in &variants {
            accounts.push(variant.to_string_lossy().into_owned());
        }
        for account in &accounts {
            let account = account.clone();
            if let Ok(entry) = keyring::Entry::new("tylluan-nexus-db", &account)
                && let Ok(key_hex) = entry.get_password()
                && key_hex.len() == 64
                && key_hex.chars().all(|c| c.is_ascii_hexdigit())
            {
                push(key_hex);
            }
        }
    }
    // Semilla de fichero junto a las bases (fallback sin llavero).
    let seed_path = data_dir.join(".tylluan-db-key");
    if seed_path.exists() {
        let seed = fs::read(&seed_path)
            .with_context(|| format!("leyendo {}", seed_path.display()))?;
        if seed.len() != 32 {
            bail!(
                "{} debe tener exactamente 32 bytes (tiene {}): no se ha tocado nada",
                seed_path.display(),
                seed.len()
            );
        }
        // B33: primero el dominio guardado; luego grafias legadas.
        if let Some((_, salt_domain)) = &identity {
            push(derive_key_with_domain(&seed, salt_domain)?);
        }
        for variant in &variants {
            push(derive_key_argon2(&seed, variant)?);
        }
    }
    if out.is_empty() {
        bail!(
            "no se encontró la clave de cifrado de las bases en {}: ni TYLLUAN_DB_KEY, \
             ni entrada en el llavero del sistema para este usuario, ni semilla \
             .tylluan-db-key junto a las bases. Arranca el kernel una vez como este \
             usuario (él crea la clave) o define TYLLUAN_DB_KEY con la clave correcta. \
             No se ha tocado nada",
            data_dir.display()
        );
    }
    Ok(out)
}
