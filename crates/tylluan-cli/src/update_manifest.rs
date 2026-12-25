//! Oleada2-C bloque 5: manifiesto de actualización firmado (minisign-verify,
//! MIT) + anti-rollback + rollback con health-check.
//!
//! Puertas e interruptores del operador (Jose: defaults seguros, nada de
//! jaula; fricción solo en lo peligroso/irreversible):
//! - Firma: si el operador fija clave pública (`--update-pubkey <fichero>` o
//!   `TYLLUAN_UPDATE_PUBKEY`), la firma del manifiesto es obligatoria por
//!   defecto. Sin clave fijada, la actualización sigue como antes (checksum
//!   independiente) con aviso claro: el uso normal no se bloquea mientras el
//!   equipo no publique su clave. El operador puede exigir firma sin clave
//!   (`--require-signature`: entonces falta de clave = error con instrucciones)
//!   o relajarla a propósito (`--no-require-signature`, aviso en llano).
//! - Anti-rollback: secuencia monótona guardada en `update-state.json` junto
//!   a los binarios; una release con secuencia menor se rechaza. Interruptor:
//!   `--allow-downgrade` (orden explícita del operador, p. ej. volver atrás a
//!   propósito tras un fallo).
//! - Health-check: tras instalar, el binario nuevo debe responder
//!   `--version`; si falla, se restauran los binarios anteriores. Interruptor:
//!   `--no-health-check` (el operador asume el riesgo; queda avisado).
//!   `--health-url` añade una comprobación HTTP opcional del kernel.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Manifiesto firmado que la release publica como `update-manifest.json`
/// junto a `update-manifest.json.minisig`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    /// Versión semver de la release (sin `v`).
    pub version: String,
    /// Secuencia monótona anti-rollback: crece en cada release publicada,
    /// nunca se reutiliza. Una secuencia menor que la ya instalada = rechazo.
    pub sequence: u64,
    /// Target triple del artefacto (p. ej. x86_64-unknown-linux-gnu).
    pub target: String,
    /// Nombre del archivo de la release.
    pub archive: String,
    /// SHA-256 hex del archivo.
    pub sha256: String,
}

/// Estado local anti-rollback persistido junto a los binarios.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct UpdateState {
    pub highest_sequence: u64,
    pub highest_version: String,
    /// B23 (ciclo2): SHA-256 de (secuencia, version) para detectar un
    /// estado corrupto/editado a mano. Ausente solo se acepta en un
    /// estado legado con secuencia 0 (sin historia que resucitar): un
    /// legado con secuencia > 0 sin checksum es indistinguible de
    /// "editar la secuencia a la baja y borrar el checksum", asi que
    /// para y pide el interruptor de recuperacion. No es una firma
    /// (quien escribe en la carpeta de binarios puede recalcularlo y
    /// tambien sustituir los binarios); cierra corrupcion y edicion
    /// ingenua, no ese atacante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

fn state_checksum(highest_sequence: u64, highest_version: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"tylluan-update-state-v1\0");
    h.update(highest_sequence.to_be_bytes());
    h.update(b"\0");
    h.update(highest_version.as_bytes());
    hex::encode(h.finalize())
}

/// Política del operador para la puerta de firma. `None` = default seguro:
/// exigir firma solo si hay clave fijada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// Default: firma obligatoria si hay clave; sin clave, aviso y checksum.
    Default,
    /// El operador exige firma: sin clave o sin firma válida, no se instala.
    Require,
    /// El operador relaja a propósito: no se exige firma (aviso en llano).
    Relaxed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureDecision {
    /// Firma verificada contra la clave fijada.
    Verified,
    /// Sin clave fijada y política default: se sigue con checksum + aviso.
    ChecksumOnlyNoKey,
    /// El operador relajó la puerta a propósito.
    RelaxedByOperator,
}

/// Resuelve la clave pública fijada por el operador: `--update-pubkey`
/// manda; si no, `TYLLUAN_UPDATE_PUBKEY` (ruta a un fichero `.pub`).
/// Revisión F oleada2: si el operador fijó la variable pero el fichero es
/// ilegible (no existe, sin permiso, vacío), es ERROR DURO, nunca un
/// fail-open silencioso a "sin clave" — fijarla expresa la intención de
/// exigir firma, y perderla en silencio rebajaría la puerta sin avisar.
/// Quien quiera relajarlo lo hace a propósito: des-fija la variable o usa
/// `--no-require-signature` con una clave legible.
pub fn resolve_pubkey(
    flag_path: Option<&Path>,
    env_path: Option<&str>,
) -> Result<Option<String>> {
    if let Some(path) = flag_path {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!("no se pudo leer la clave publica {}", path.display())
        })?;
        if text.trim().is_empty() {
            anyhow::bail!("la clave publica {} esta vacia; no se instala sin firma valida", path.display());
        }
        return Ok(Some(text));
    }
    match env_path {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => anyhow::bail!(
            "TYLLUAN_UPDATE_PUBKEY esta fijada pero vacia: o apunta a tu fichero .pub              o des-fijala; no sigo como si no hubiera clave (fail-open silencioso prohibido)"
        ),
        Some(raw) => {
            let text = std::fs::read_to_string(raw).with_context(|| {
                format!(
                    "TYLLUAN_UPDATE_PUBKEY apunta a {raw} pero no se pudo leer: la firma                      era obligatoria en tu configuracion y no la rebajo en silencio.                      Corrige la ruta o des-fija la variable a proposito"
                )
            })?;
            if text.trim().is_empty() {
                anyhow::bail!(
                    "TYLLUAN_UPDATE_PUBKEY apunta a {raw} pero el fichero esta vacio;                      no sigo como si no hubiera clave"
                );
            }
            Ok(Some(text))
        }
    }
}

/// Verifica una firma minisign sobre `data`. Clave en formato fichero `.pub`
/// (dos líneas) o base64 de una línea; firma en formato `.minisig`.
pub fn verify_signature(public_key_text: &str, data: &[u8], signature_text: &str) -> Result<()> {
    let key = decode_public_key(public_key_text)
        .context("clave pública de actualización ilegible (¿fichero .pub de minisign?)")?;
    let signature = minisign_verify::Signature::decode(signature_text)
        .map_err(|e| anyhow::anyhow!("firma del manifiesto ilegible: {e}"))?;
    key.verify(data, &signature, false)
        .map_err(|e| anyhow::anyhow!("la firma del manifiesto NO verifica: {e}. No se instala nada."))
}

fn decode_public_key(text: &str) -> Result<minisign_verify::PublicKey> {
    let trimmed = text.trim();
    // Formato .pub: comentario + base64. Formato corto: solo base64.
    if trimmed.lines().count() > 1 {
        minisign_verify::PublicKey::decode(trimmed)
            .map_err(|e| anyhow::anyhow!("{e}"))
    } else {
        minisign_verify::PublicKey::from_base64(trimmed).map_err(|e| anyhow::anyhow!("{e}"))
    }
}

/// Decide la puerta de firma según política y clave. Función pura: testeable
/// sin red. `signature_text` es el `.minisig` descargado, si existe.
pub fn decide_signature(
    policy: SignaturePolicy,
    public_key_text: Option<&str>,
    manifest_bytes: &[u8],
    signature_text: Option<&str>,
) -> Result<SignatureDecision> {
    match policy {
        SignaturePolicy::Relaxed => Ok(SignatureDecision::RelaxedByOperator),
        SignaturePolicy::Require => {
            let key = public_key_text.ok_or_else(|| {
                anyhow::anyhow!(
                    "exigiste firma (--require-signature) pero no hay clave pública fijada. \
                     Fija la del equipo con --update-pubkey <fichero.pub> o TYLLUAN_UPDATE_PUBKEY, \
                     o quita --require-signature para volver al comportamiento normal."
                )
            })?;
            let sig = signature_text.ok_or_else(|| {
                anyhow::anyhow!(
                    "la release no publica update-manifest.json.minisig y exigiste firma; \
                     no se instala. Quita --require-signature si quieres asumirlo tú."
                )
            })?;
            verify_signature(key, manifest_bytes, sig)?;
            Ok(SignatureDecision::Verified)
        }
        SignaturePolicy::Default => match public_key_text {
            Some(key) => {
                let sig = signature_text.ok_or_else(|| {
                    anyhow::anyhow!(
                        "tienes clave pública fijada pero la release no publica firma del \
                         manifiesto; no se instala. Si es a propósito, usa --no-require-signature."
                    )
                })?;
                verify_signature(key, manifest_bytes, sig)?;
                Ok(SignatureDecision::Verified)
            }
            None => Ok(SignatureDecision::ChecksumOnlyNoKey),
        },
    }
}

pub fn parse_manifest(bytes: &[u8]) -> Result<UpdateManifest> {
    let manifest: UpdateManifest =
        serde_json::from_slice(bytes).context("update-manifest.json ilegible")?;
    if manifest.sha256.len() != 64
        || !manifest.sha256.chars().all(|c| c.is_ascii_hexdigit())
    {
        anyhow::bail!("update-manifest.json: sha256 no es un hex de 64 caracteres");
    }
    if manifest.version.trim().is_empty() || manifest.archive.trim().is_empty() {
        anyhow::bail!("update-manifest.json: versión o archivo vacíos");
    }
    Ok(manifest)
}

/// Anti-rollback: la secuencia entrante debe superar la mayor ya instalada.
/// Interruptor del operador: `allow_downgrade` (orden explícita).
pub fn check_anti_rollback(
    manifest: &UpdateManifest,
    state: &UpdateState,
    allow_downgrade: bool,
) -> Result<()> {
    if allow_downgrade {
        return Ok(());
    }
    // B23: reusar la misma secuencia para otra version es rollback
    // disfrazado; reinstalar la misma version/secuencia (reparacion)
    // sigue permitido sin friccion.
    if manifest.sequence == state.highest_sequence
        && state.highest_sequence > 0
        && manifest.version.trim_start_matches('v') != state.highest_version.trim_start_matches('v')
    {
        anyhow::bail!(
            "anti-rollback: la secuencia {} ya se uso para la version {} y esta              release dice ser {}; una secuencia no se reutiliza. No se instala.              Si es a proposito, repite con --allow-downgrade.",
            state.highest_sequence,
            state.highest_version,
            manifest.version
        );
    }
    if manifest.sequence < state.highest_sequence {
        anyhow::bail!(
            "anti-rollback: la release {} trae secuencia {} y ya instalaste la {} ({}). \
             Parece una vuelta atrás; no se instala. Si quieres volver atrás a propósito, \
             repite con --allow-downgrade.",
            manifest.version,
            manifest.sequence,
            state.highest_sequence,
            state.highest_version
        );
    }
    Ok(())
}

pub fn state_path(bin_dir: &Path) -> PathBuf {
    bin_dir.join(".tylluan-update-state.json")
}

/// B23 (ciclo2): cargar el estado anti-rollback es fail-closed. Antes,
/// borrar o corromper `.tylluan-update-state.json` devolvia secuencia 0
/// y cualquier release vieja volvia a ser instalable en silencio.
/// Ahora:
/// - Estado presente y valido (checksum si lo trae): manda el.
/// - Estado corrupto/ilegible/checksum que no casa: error en llano con
///   recuperacion guiada, no se instala nada.
/// - Estado ausente pero hay binarios Tylluan en la carpeta: puede ser
///   la primera actualizacion con manifiesto firmado o un estado
///   borrado; indistinguibles, asi que tambien para y pide el
///   interruptor de recuperacion. Sin binarios (instalacion nueva de
///   verdad) el estado vacio es legitimo.
///
/// La recuperacion guiada es `--reset-update-state`: cuarentena el
/// estado danado (no lo borra) y parte de cero solo en esa ejecucion,
/// como decision explicita del operador tras el aviso.
pub fn load_state(bin_dir: &Path) -> Result<UpdateState> {
    load_state_inner(bin_dir, false)
}

/// Como `load_state`, con el interruptor de recuperacion guiada del
/// operador. Devuelve tambien la ruta de cuarentena si hubo que apartar
/// un estado danado, para avisarlo en llano.
pub fn load_state_recovering(
    bin_dir: &Path,
    reset_by_operator: bool,
) -> Result<(UpdateState, Option<PathBuf>)> {
    match load_state_inner(bin_dir, reset_by_operator) {
        Ok(state) => {
            let quarantined = if reset_by_operator {
                quarantine_state(bin_dir)?
            } else {
                None
            };
            Ok((state, quarantined))
        }
        Err(e) => Err(e),
    }
}

fn quarantine_state(bin_dir: &Path) -> Result<Option<PathBuf>> {
    let path = state_path(bin_dir);
    if !path.exists() {
        return Ok(None);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut dest = bin_dir.join(format!(".tylluan-update-state.json.corrupt-{stamp}"));
    let mut n = 1u32;
    while dest.exists() {
        dest = bin_dir.join(format!(".tylluan-update-state.json.corrupt-{stamp}-{n}"));
        n += 1;
    }
    std::fs::rename(&path, &dest).with_context(|| {
        format!("no se pudo apartar el estado anti-rollback danado {}", path.display())
    })?;
    Ok(Some(dest))
}

fn load_state_inner(bin_dir: &Path, reset_by_operator: bool) -> Result<UpdateState> {
    let path = state_path(bin_dir);
    let guiada = "Recuperacion guiada: si este estado se perdio o se dano y quieres \
                  seguir tu, repite con --reset-update-state (aparta el estado danado \
                  en cuarentena, no lo borra, y parte de cero solo en esta ejecucion). \
                  Sin ese interruptor no instalo nada";
    match std::fs::read(&path) {
        Ok(bytes) => {
            let parsed: std::result::Result<UpdateState, _> = serde_json::from_slice(&bytes);
            match parsed {
                Ok(state)
                    if match state.checksum.as_deref() {
                        Some(c) => {
                            c == state_checksum(state.highest_sequence, &state.highest_version)
                        }
                        // B23 ciclo2: legado sin checksum solo con
                        // secuencia 0. Con historia (>0) borrar el
                        // campo ya no resucita el estado editado.
                        None => state.highest_sequence == 0,
                    } =>
                {
                    if reset_by_operator {
                        // El operador pide partir de cero aunque el estado
                        // sea legible: su carpeta, su decision, avisada.
                        return Ok(UpdateState::default());
                    }
                    Ok(state)
                }
                _ => {
                    if reset_by_operator {
                        return Ok(UpdateState::default());
                    }
                    anyhow::bail!(
                        "el estado anti-rollback {} esta corrupto o editado (o es un \
                         estado legado con historia y sin checksum, indistinguible \
                         de una edicion a la baja con el checksum borrado) y no sigo \
                         como si no hubiera historia (eso abriria la vuelta a una \
                         version vieja). No se instala nada. {guiada}",
                        path.display()
                    )
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let hay_binarios = ["tylluan-cli", "tylluan-cli.exe", "tylluan-nexus", "tylluan-nexus.exe"]
                .iter()
                .any(|name| bin_dir.join(name).exists());
            if hay_binarios && !reset_by_operator {
                anyhow::bail!(
                    "no hay estado anti-rollback ({}) pero si binarios Tylluan en {}: \
                     puede ser tu primera actualizacion con manifiesto firmado o un \
                     estado borrado, y no los distingo. No sigo con secuencia 0 en \
                     silencio. {guiada}",
                    path.display(),
                    bin_dir.display()
                );
            }
            Ok(UpdateState::default())
        }
        Err(e) => {
            if reset_by_operator {
                return Ok(UpdateState::default());
            }
            anyhow::bail!(
                "no se pudo leer el estado anti-rollback {} ({e}) y no sigo como si \
                 no hubiera historia. No se instala nada. {guiada}",
                path.display()
            )
        }
    }
}

/// Solo tests: el flujo real usa `save_state_after_load` con la historia cargada.
#[cfg(test)]
pub fn save_state(bin_dir: &Path, manifest: &UpdateManifest) -> Result<()> {
    save_state_inner(bin_dir, manifest, None)
}

/// Como `save_state`, con el estado que el operador ya cargo (y cuya
/// recuperacion guiada, si la hubo, ya aparto el fichero danado). B23
/// ciclo2: si el fichero desaparece entre la carga y el guardado, la
/// historia cargada se conserva en la fusion en vez de partir de cero
/// en silencio; si el fichero presente esta danado/editado, se para.
pub fn save_state_after_load(
    bin_dir: &Path,
    manifest: &UpdateManifest,
    loaded: &UpdateState,
) -> Result<()> {
    save_state_inner(bin_dir, manifest, Some(loaded))
}

fn save_state_inner(
    bin_dir: &Path,
    manifest: &UpdateManifest,
    loaded: Option<&UpdateState>,
) -> Result<()> {
    // Guardar tambien es fail-closed: si el estado existente esta danado
    // no se sobrescribe en silencio perdiendo la historia; la
    // recuperacion guiada ya lo aparto antes de instalar. Ausente con
    // binarios y sin carga previa del operador = error, no cero.
    let current = match load_state(bin_dir) {
        Ok(state) => match loaded {
            Some(prev) if prev.highest_sequence > state.highest_sequence => prev.clone(),
            _ => state,
        },
        Err(_) if !state_path(bin_dir).exists() && loaded.is_some() => {
            loaded.expect("comprobado arriba").clone()
        }
        Err(e) => return Err(e),
    };
    let highest_sequence = current.highest_sequence.max(manifest.sequence);
    let highest_version = if manifest.sequence >= current.highest_sequence {
        manifest.version.clone()
    } else {
        current.highest_version.clone()
    };
    let next = UpdateState {
        checksum: Some(state_checksum(highest_sequence, &highest_version)),
        highest_sequence,
        highest_version,
    };
    let tmp = bin_dir.join(".tylluan-update-state.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&next)?)
        .context("no se pudo guardar el estado anti-rollback")?;
    std::fs::rename(&tmp, state_path(bin_dir))
        .context("no se pudo guardar el estado anti-rollback")?;
    Ok(())
}

/// Copia de seguridad de los binarios actuales antes de reemplazarlos.
/// Devuelve el directorio de backup (vacío si no había binarios previos).
pub fn backup_binaries(bin_dir: &Path, names: &[String]) -> Result<PathBuf> {
    let backup = bin_dir.join(format!(".tylluan-backup-{}", std::process::id()));
    if backup.exists() {
        std::fs::remove_dir_all(&backup)?;
    }
    std::fs::create_dir_all(&backup)?;
    for name in names {
        let src = bin_dir.join(name);
        if src.exists() {
            std::fs::copy(&src, backup.join(name))
                .with_context(|| format!("no se pudo respaldar {}", src.display()))?;
        }
    }
    Ok(backup)
}

/// Restaura los binarios desde el backup (rollback). Los que no estaban en el
/// backup se retiran: el estado vuelve a ser el anterior a la actualización.
pub fn restore_binaries(bin_dir: &Path, backup: &Path, names: &[String]) -> Result<()> {
    for name in names {
        let saved = backup.join(name);
        let dest = bin_dir.join(name);
        if saved.exists() {
            // rename sobre destino existente funciona en Unix; en Windows hay
            // que retirar primero (el binario en uso puede impedirlo: error
            // claro, nunca silencio).
            #[cfg(windows)]
            {
                let _ = std::fs::remove_file(&dest);
            }
            std::fs::rename(&saved, &dest).or_else(|_| {
                std::fs::copy(&saved, &dest).map(|_| ())
            })
            .with_context(|| format!("rollback: no se pudo restaurar {}", dest.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
            }
        } else if dest.exists() {
            std::fs::remove_file(&dest)
                .with_context(|| format!("rollback: no se pudo retirar {}", dest.display()))?;
        }
    }
    Ok(())
}

/// Health-check por defecto: el CLI recién instalado responde `--version`.
/// Interruptor del operador: `--no-health-check` en el comando update.
pub fn health_check_binary(cli_path: &Path) -> Result<String> {
    let output = std::process::Command::new(cli_path)
        .arg("--version")
        .output()
        .with_context(|| format!("health-check: no se pudo ejecutar {}", cli_path.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "health-check: {} --version salió con {}: {}",
            cli_path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if version.is_empty() {
        anyhow::bail!("health-check: {} --version no imprimió nada", cli_path.display());
    }
    Ok(version)
}

/// Instala y, si el health-check falla, revierte. `install` y `health` se
/// inyectan para poder ensayar el rollback sin red ni binarios reales.
pub fn install_with_rollback<I, H>(
    bin_dir: &Path,
    names: &[String],
    install: I,
    health: H,
) -> Result<()>
where
    I: FnOnce() -> Result<()>,
    H: FnOnce() -> Result<String>,
{
    let backup = backup_binaries(bin_dir, names)?;
    let result = install().and_then(|()| health().map(|_| ()));
    match result {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&backup);
            Ok(())
        }
        Err(error) => {
            restore_binaries(bin_dir, &backup, names).with_context(|| {
                format!("la actualización falló ({error}) Y el rollback también falló")
            })?;
            let _ = std::fs::remove_dir_all(&backup);
            Err(error.context(
                "actualización revertida: los binarios anteriores están restaurados",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vector oficial del README de minisign-verify (MIT): firma de b"test".
    const PUBKEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const SIG: &str = "untrusted comment: signature from minisign secret key\n\
        RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
        trusted comment: timestamp:1633700835\tfile:test\tprehashed\n\
        wLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";

    fn manifest(sequence: u64) -> UpdateManifest {
        UpdateManifest {
            version: "0.18.0".into(),
            sequence,
            target: "x86_64-unknown-linux-gnu".into(),
            archive: "tylluan-x86_64-unknown-linux-gnu.tar.gz".into(),
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn firma_valida_verifica_y_manipulada_no() {
        verify_signature(PUBKEY, b"test", SIG).expect("vector oficial debe verificar");
        assert!(verify_signature(PUBKEY, b"test!", SIG).is_err());
        assert!(verify_signature(PUBKEY, b"test", "basura").is_err());
    }

    #[test]
    fn pubkey_env_ilegible_es_error_duro_no_fail_open() {
        // F oleada2: variable fijada a ruta inexistente => error, no None.
        let err = resolve_pubkey(None, Some("/no/existe/clave.pub")).unwrap_err();
        assert!(err.to_string().contains("TYLLUAN_UPDATE_PUBKEY"), "{err}");
        assert!(resolve_pubkey(None, Some("  ")).is_err(), "vacia tambien es error");
        // Sin fijar nada: uso normal sin clave, sin bloqueo.
        assert_eq!(resolve_pubkey(None, None).unwrap(), None);
        // Fichero legible via env y via flag.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("equipo.pub");
        std::fs::write(&p, PUBKEY).unwrap();
        assert_eq!(
            resolve_pubkey(None, Some(p.to_str().unwrap())).unwrap().as_deref(),
            Some(PUBKEY)
        );
        assert_eq!(
            resolve_pubkey(Some(&p), Some("/no/existe")).unwrap().as_deref(),
            Some(PUBKEY),
            "el flag manda sobre el env"
        );
        assert!(resolve_pubkey(Some(Path::new("/no/existe.pub")), None).is_err());
    }

    #[test]
    fn uso_normal_sin_clave_no_se_bloquea() {
        // Default sin clave fijada: checksum + aviso, nunca bloqueo.
        let d = decide_signature(SignaturePolicy::Default, None, b"{}", None).unwrap();
        assert_eq!(d, SignatureDecision::ChecksumOnlyNoKey);
    }

    #[test]
    fn operador_puede_exigir_y_relajar() {
        // Exigir sin clave: error con instrucciones, no instalación silenciosa.
        assert!(decide_signature(SignaturePolicy::Require, None, b"test", Some(SIG)).is_err());
        // Exigir con clave y firma buena: verifica.
        let d = decide_signature(SignaturePolicy::Require, Some(PUBKEY), b"test", Some(SIG))
            .unwrap();
        assert_eq!(d, SignatureDecision::Verified);
        // Con clave fijada (default) y firma manipulada: rechazo duro.
        assert!(
            decide_signature(SignaturePolicy::Default, Some(PUBKEY), b"otro", Some(SIG))
                .is_err()
        );
        // Relajar a propósito: pasa, marcado como decisión del operador.
        let d = decide_signature(SignaturePolicy::Relaxed, Some(PUBKEY), b"otro", None).unwrap();
        assert_eq!(d, SignatureDecision::RelaxedByOperator);
    }

    #[test]
    fn anti_rollback_rechaza_secuencia_menor_y_operador_puede_forzar() {
        let state = UpdateState { highest_sequence: 10, highest_version: "0.17.4".into(), checksum: None };
        assert!(check_anti_rollback(&manifest(9), &state, false).is_err());
        // B23: misma secuencia con otra version = reuso, rechazado;
        // reinstalar la misma version/secuencia sigue permitido.
        assert!(check_anti_rollback(&manifest(10), &state, false).is_err());
        let mut misma = manifest(10);
        misma.version = "0.17.4".into();
        assert!(check_anti_rollback(&misma, &state, false).is_ok());
        assert!(check_anti_rollback(&manifest(11), &state, false).is_ok());
        // Interruptor del operador: vuelta atrás explícita permitida.
        assert!(check_anti_rollback(&manifest(9), &state, true).is_ok());
    }

    #[test]
    fn manifiesto_ilegible_o_sin_hash_se_rechaza() {
        assert!(parse_manifest(b"no json").is_err());
        let mut m = manifest(1);
        m.sha256 = "xyz".into();
        assert!(parse_manifest(&serde_json::to_vec(&m).unwrap()).is_err());
        assert!(parse_manifest(&serde_json::to_vec(&manifest(1)).unwrap()).is_ok());
    }

    #[test]
    fn estado_anti_rollback_persiste_y_no_retrocede() {
        let dir = tempfile::tempdir().unwrap();
        save_state(dir.path(), &manifest(7)).unwrap();
        assert_eq!(load_state(dir.path()).unwrap().highest_sequence, 7);
        save_state(dir.path(), &manifest(3)).unwrap();
        assert_eq!(load_state(dir.path()).unwrap().highest_sequence, 7);
    }


    /// B23 ataque: estado corrupto, editado a la baja o borrado con
    /// binarios presentes. Nada de secuencia 0 silenciosa.
    #[test]
    fn b23_estado_corrupto_borrado_o_editado_falla_cerrado() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tylluan-cli"), b"binario").unwrap();
        // Borrado con binarios: para y guia.
        let err = load_state(dir.path()).unwrap_err();
        assert!(err.to_string().contains("--reset-update-state"), "got: {err}");
        // Corrupto: para y guia.
        std::fs::write(state_path(dir.path()), b"esto no es json").unwrap();
        let err = load_state(dir.path()).unwrap_err();
        assert!(err.to_string().contains("corrupto"), "got: {err}");
        // Editado a la baja con checksum viejo: para.
        save_state(dir.path(), &manifest(10)).unwrap_err();
        let (state, cuarentena) = load_state_recovering(dir.path(), true).unwrap();
        assert_eq!(state.highest_sequence, 0);
        let cuarentena = cuarentena.expect("el estado danado queda en cuarentena");
        assert!(cuarentena.exists(), "no se borra, se aparta");
        assert!(!state_path(dir.path()).exists());
        save_state_after_load(dir.path(), &manifest(10), &state).unwrap();
        assert_eq!(load_state(dir.path()).unwrap().highest_sequence, 10);
        let mut editado = load_state(dir.path()).unwrap();
        editado.highest_sequence = 1;
        std::fs::write(state_path(dir.path()), serde_json::to_vec(&editado).unwrap()).unwrap();
        assert!(load_state(dir.path()).is_err(), "checksum caza la edicion a la baja");
        // Y el rollback viejo no pasa contra el estado bueno restaurado.
        let (state, _) = load_state_recovering(dir.path(), true).unwrap();
        assert_eq!(state.highest_sequence, 0, "solo el interruptor parte de cero");
    }

    /// B23 legitimo: instalacion nueva sin binarios ni estado parte de
    /// cero sin friccion; legado sin checksum con secuencia 0 tambien.
    /// Un legado con historia y sin checksum pide el interruptor del
    /// operador la primera vez (cuarentena + guardar ya con checksum).
    #[test]
    fn b23_instalacion_nueva_y_legado_sin_friccion() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_state(dir.path()).unwrap().highest_sequence, 0);
        std::fs::write(
            state_path(dir.path()),
            br#"{"highest_sequence":0,"highest_version":""}"#,
        )
        .unwrap();
        assert_eq!(load_state(dir.path()).unwrap().highest_sequence, 0);
        save_state(dir.path(), &manifest(6)).unwrap();
        let state = load_state(dir.path()).unwrap();
        assert_eq!(state.highest_sequence, 6);
        assert!(state.checksum.is_some());

        // Legado con historia sin checksum: sin interruptor para, con
        // el interruptor del operador sigue y queda con checksum.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            state_path(dir.path()),
            br#"{"highest_sequence":5,"highest_version":"0.17.4"}"#,
        )
        .unwrap();
        let err = load_state(dir.path()).unwrap_err();
        assert!(err.to_string().contains("--reset-update-state"), "guiada: {err}");
        let (state, cuarentena) = load_state_recovering(dir.path(), true).unwrap();
        assert!(cuarentena.is_some(), "el legado queda apartado, no borrado");
        save_state_after_load(dir.path(), &manifest(6), &state).unwrap();
        let state = load_state(dir.path()).unwrap();
        assert_eq!(state.highest_sequence, 6);
        assert!(state.checksum.is_some());
    }

    /// B23 ciclo2 ataque: editar la secuencia a la baja Y borrar el
    /// checksum ya no resucita el estado legado; y borrar el estado
    /// entre la carga y el guardado no pierde la historia cargada.
    #[test]
    fn b23_editar_secuencia_y_borrar_checksum_no_resucita() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tylluan-cli"), b"binario").unwrap();
        let (state, _) = load_state_recovering(dir.path(), true).unwrap();
        save_state_after_load(dir.path(), &manifest(10), &state).unwrap();
        let bueno = load_state(dir.path()).unwrap();
        assert_eq!(bueno.highest_sequence, 10);
        // Ataque ingenuo: secuencia a la baja + checksum borrado.
        std::fs::write(
            state_path(dir.path()),
            br#"{"highest_sequence":1,"highest_version":"0.1.0"}"#,
        )
        .unwrap();
        let err = load_state(dir.path()).unwrap_err();
        assert!(err.to_string().contains("--reset-update-state"), "guiada: {err}");
        assert!(
            save_state(dir.path(), &manifest(2)).is_err(),
            "guardar tampoco pisa el estado editado en silencio"
        );
        // Borrado entre carga y guardado: la historia cargada manda.
        std::fs::remove_file(state_path(dir.path())).unwrap();
        assert!(
            save_state(dir.path(), &manifest(2)).is_err(),
            "sin carga previa, ausente con binarios no parte de cero"
        );
        save_state_after_load(dir.path(), &manifest(2), &bueno).unwrap();
        assert_eq!(
            load_state(dir.path()).unwrap().highest_sequence,
            10,
            "la historia no se pierde aunque el fichero desaparezca"
        );
    }

    #[test]
    fn rollback_restaura_binarios_si_health_falla() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["tylluan-cli".to_string(), "tylluan-nexus".to_string()];
        std::fs::write(dir.path().join("tylluan-cli"), b"viejo-cli").unwrap();
        std::fs::write(dir.path().join("tylluan-nexus"), b"viejo-nexus").unwrap();
        let bin = dir.path().to_path_buf();
        let result = install_with_rollback(
            dir.path(),
            &names,
            || {
                std::fs::write(bin.join("tylluan-cli"), b"nuevo-roto").unwrap();
                std::fs::write(bin.join("tylluan-nexus"), b"nuevo-roto").unwrap();
                Ok(())
            },
            || anyhow::bail!("health-check simulado: no arranca"),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(dir.path().join("tylluan-cli")).unwrap(), b"viejo-cli");
        assert_eq!(std::fs::read(dir.path().join("tylluan-nexus")).unwrap(), b"viejo-nexus");
    }

    #[test]
    fn instalacion_sana_no_revierte() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["tylluan-cli".to_string()];
        std::fs::write(dir.path().join("tylluan-cli"), b"viejo").unwrap();
        let bin = dir.path().to_path_buf();
        install_with_rollback(
            dir.path(),
            &names,
            || {
                std::fs::write(bin.join("tylluan-cli"), b"nuevo").unwrap();
                Ok(())
            },
            || Ok("tylluan-cli 0.18.0".to_string()),
        )
        .unwrap();
        assert_eq!(std::fs::read(dir.path().join("tylluan-cli")).unwrap(), b"nuevo");
    }
}
