//! Oleada2-C bloque 9b: recuperación familiar verificable.
//! vsss-rs (MIT-OR-Apache, Feldman VSS sobre P-256) parte una clave maestra
//! en N partes; hacen falta K para reconstruirla (default 2-de-3). La clave
//! maestra cifra con age (MIT-OR-Apache, scrypt) el fichero que el operador
//! elija proteger (p. ej. la clave de la base de datos).
//!
//! Puertas e interruptores del operador:
//! - Todo es opt-in: `tylluan recovery split` solo corre con orden explícita;
//!   el uso normal de Tylluan no depende de esto ni se bloquea sin partes.
//! - K y N los elige el operador (`--threshold`, `--shares`; default 2-de-3,
//!   límites de cordura 2<=K<=N<=20 explicados en llano si se salen).
//! - Cada parte lleva el verificador Feldman: una parte falsa o de otro
//!   reparto se detecta ANTES de combinar, no produce una clave basura.
//! - Con menos de K partes no se descifra nada y se dice cuántas faltan.
//! - `combine` escribe el fichero recuperado solo donde el operador diga
//!   (`--out`), nunca encima de la base viva por defecto.

use anyhow::{Context, Result};
use p256::elliptic_curve::ff::{Field, PrimeField};
use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{EncodedPoint, ProjectivePoint, Scalar};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use vsss_rs::FeldmanVerifierSet;

pub const DEFAULT_THRESHOLD: usize = 2;
pub const DEFAULT_SHARES: usize = 3;
pub const MAX_SHARES: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareFile {
    pub format: String,
    pub threshold: usize,
    pub total: usize,
    /// Índice 1..=total de esta parte (para humanos; la x va dentro de share).
    pub index: usize,
    pub share_hex: String,
    /// Verificador Feldman: puntos P-256 comprimidos en hex (el primero es
    /// el generador). Público: no revela la clave.
    pub verifier_hex: Vec<String>,
}

pub fn validate_threshold(threshold: usize, total: usize) -> Result<()> {
    if threshold < 2 {
        anyhow::bail!(
            "el umbral debe ser al menos 2 (con 1, una sola parte abriría todo). \
             Default familiar: --threshold 2 --shares 3."
        );
    }
    if total < threshold {
        anyhow::bail!("no puede hacer falta más partes ({threshold}) de las que existen ({total})");
    }
    if total > MAX_SHARES {
        anyhow::bail!("máximo {MAX_SHARES} partes por reparto; pediste {total}");
    }
    Ok(())
}

fn passphrase_from_scalar(secret: &Scalar) -> age::secrecy::SecretString {
    age::secrecy::SecretString::from(hex::encode(secret.to_repr()))
}

fn age_encrypt(passphrase: age::secrecy::SecretString, plaintext: &[u8]) -> Result<Vec<u8>> {
    let encryptor = age::Encryptor::with_user_passphrase(passphrase);
    let mut out = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut out)
        .context("age: no se pudo preparar el cifrado")?;
    writer.write_all(plaintext).context("age: fallo cifrando")?;
    writer.finish().context("age: fallo cerrando el cifrado")?;
    Ok(out)
}

fn age_decrypt(passphrase: age::secrecy::SecretString, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let decryptor =
        age::Decryptor::new(ciphertext).map_err(|e| anyhow::anyhow!("age: fichero ilegible: {e}"))?;
    let identity = age::scrypt::Identity::new(passphrase);
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|e| {
            anyhow::anyhow!(
                "age: no se pudo descifrar ({e}). ¿Partes de otro reparto o fichero dañado?"
            )
        })?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).context("age: fallo leyendo el descifrado")?;
    Ok(out)
}

/// Reparte `payload` en `out_dir`: `payload.age` + `share-<i>.json`.
/// Devuelve las rutas de las partes. No sobrescribe un reparto existente
/// salvo que el operador lo pida (`force`): perder partes viejas por
/// accidente es justo lo que esto debe evitar.
pub fn split_recovery(
    payload: &[u8],
    out_dir: &Path,
    threshold: usize,
    total: usize,
    force: bool,
) -> Result<Vec<PathBuf>> {
    validate_threshold(threshold, total)?;
    if out_dir.join("payload.age").exists() && !force {
        anyhow::bail!(
            "ya hay un reparto en {}; no lo sobrescribo sin --force \
             (las partes antiguas dejarían de servir).",
            out_dir.display()
        );
    }
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("no se pudo crear {}", out_dir.display()))?;

    let mut rng = rand_core::OsRng;
    let secret = Scalar::random(&mut rng);
    let (shares, verifier): (Vec<Vec<u8>>, Vec<ProjectivePoint>) =
        vsss_rs::feldman::split_secret::<ProjectivePoint, u8, Vec<u8>>(
            threshold, total, secret, None, &mut rng,
        )
        .map_err(|e| anyhow::anyhow!("vsss: no se pudo repartir la clave: {e:?}"))?;

    let verifier_hex: Vec<String> = verifier
        .iter()
        .map(|p| hex::encode(p.to_encoded_point(true).as_bytes()))
        .collect();

    let ciphertext = age_encrypt(passphrase_from_scalar(&secret), payload)?;
    write_private(&out_dir.join("payload.age"), &ciphertext)
        .context("no se pudo escribir payload.age")?;

    let mut paths = Vec::with_capacity(total);
    for (i, share) in shares.iter().enumerate() {
        let file = ShareFile {
            format: "tylluan-recovery-share/1".into(),
            threshold,
            total,
            index: i + 1,
            share_hex: hex::encode(share),
            verifier_hex: verifier_hex.clone(),
        };
        let path = out_dir.join(format!("share-{}.json", i + 1));
        // F oleada2: cada parte es material de clave; 0600 en Unix desde
        // la creacion (nunca ventana legible por otros usuarios locales).
        write_private(&path, &serde_json::to_vec_pretty(&file)?)
            .with_context(|| format!("no se pudo escribir {}", path.display()))?;
        paths.push(path);
    }
    Ok(paths)
}

/// Escribe material sensible con permisos 0600 en Unix (tambien si el
/// fichero ya existia con permisos mas anchos: se estrechan). En Windows
/// manda la ACL del directorio que elija el operador (limite declarado).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn parse_verifier(share: &ShareFile) -> Result<Vec<ProjectivePoint>> {
    share
        .verifier_hex
        .iter()
        .map(|h| {
            let bytes = hex::decode(h).context("verificador de la parte ilegible (hex)")?;
            let point = EncodedPoint::from_bytes(&bytes)
                .map_err(|e| anyhow::anyhow!("verificador de la parte ilegible: {e}"))?;
            let decoded = ProjectivePoint::from_encoded_point(&point);
            if decoded.is_none().into() {
                anyhow::bail!("verificador de la parte no es un punto P-256 válido");
            }
            Ok(decoded.unwrap())
        })
        .collect()
}

/// Reconstruye el payload desde >=K partes verificadas + `payload.age`.
pub fn combine_recovery(share_paths: &[PathBuf], payload_age: &Path) -> Result<Vec<u8>> {
    if share_paths.is_empty() {
        anyhow::bail!("hacen falta partes: pasa al menos las del umbral (default 2)");
    }
    let mut parsed: Vec<ShareFile> = Vec::with_capacity(share_paths.len());
    for path in share_paths {
        let bytes = std::fs::read(path)
            .with_context(|| format!("no se pudo leer la parte {}", path.display()))?;
        let share: ShareFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} no es una parte de recuperación válida", path.display()))?;
        if share.format != "tylluan-recovery-share/1" {
            anyhow::bail!("{}: formato de parte desconocido ({})", path.display(), share.format);
        }
        parsed.push(share);
    }
    let threshold = parsed[0].threshold;
    validate_threshold(threshold, parsed[0].total)?;
    if parsed.len() < threshold {
        anyhow::bail!(
            "faltan partes: hacen falta {threshold} y trajiste {}. \
             Con menos no se puede abrir, ni siquiera a medias.",
            parsed.len()
        );
    }
    // Todas del mismo reparto: mismo verificador y umbral.
    for share in &parsed[1..] {
        if share.verifier_hex != parsed[0].verifier_hex || share.threshold != threshold {
            anyhow::bail!(
                "la parte {} es de otro reparto (verificador distinto); \
                 mezcla de repartos no abre nada.",
                share.index
            );
        }
    }
    // Índices distintos.
    let mut indices: Vec<usize> = parsed.iter().map(|s| s.index).collect();
    indices.sort_unstable();
    indices.dedup();
    if indices.len() != parsed.len() {
        anyhow::bail!("hay partes repetidas; hacen falta {threshold} partes distintas");
    }

    let verifier = parse_verifier(&parsed[0])?;
    let mut raw_shares: Vec<Vec<u8>> = Vec::with_capacity(parsed.len());
    for share in &parsed {
        let raw = hex::decode(&share.share_hex)
            .with_context(|| format!("parte {} ilegible (hex)", share.index))?;
        verifier.verify_share(&raw).map_err(|_| {
            anyhow::anyhow!(
                "la parte {} NO verifica (Feldman): es falsa, está dañada o es de otro reparto. \
                 No se combina nada con ella.",
                share.index
            )
        })?;
        raw_shares.push(raw);
    }

    let secret: Scalar = vsss_rs::combine_shares::<Scalar, u8, Vec<u8>>(&raw_shares)
        .map_err(|e| anyhow::anyhow!("vsss: no se pudo reconstruir la clave: {e:?}"))?;
    let ciphertext = std::fs::read(payload_age)
        .with_context(|| format!("no se pudo leer {}", payload_age.display()))?;
    age_decrypt(passphrase_from_scalar(&secret), &ciphertext)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ensayo(threshold: usize, total: usize) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = split_recovery(
            b"clave-de-la-base-de-datos-de-la-familia",
            dir.path(),
            threshold,
            total,
            false,
        )
        .unwrap();
        (dir, paths)
    }

    #[test]
    fn dos_de_tres_recupera_con_cualquier_par() {
        let (dir, paths) = ensayo(2, 3);
        assert_eq!(paths.len(), 3);
        for par in [[0, 1], [0, 2], [1, 2]] {
            let chosen: Vec<PathBuf> = par.iter().map(|&i| paths[i].clone()).collect();
            let out = combine_recovery(&chosen, &dir.path().join("payload.age")).unwrap();
            assert_eq!(out, b"clave-de-la-base-de-datos-de-la-familia");
        }
    }

    #[test]
    fn partes_y_payload_quedan_en_0600() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (dir, paths) = ensayo(2, 3);
            for p in paths.iter().chain([dir.path().join("payload.age")].iter()) {
                let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} debe ser 0600, es {mode:o}", p.display());
            }
        }
    }

    #[test]
    fn una_sola_parte_no_abre_y_se_explica() {
        let (dir, paths) = ensayo(2, 3);
        let err = combine_recovery(&paths[..1], &dir.path().join("payload.age")).unwrap_err();
        assert!(err.to_string().contains("faltan partes"), "{err}");
    }

    #[test]
    fn parte_falsa_se_detecta_antes_de_combinar() {
        let (dir, paths) = ensayo(2, 3);
        // Manipular la parte 2: Feldman debe rechazarla.
        let mut share: ShareFile =
            serde_json::from_slice(&std::fs::read(&paths[1]).unwrap()).unwrap();
        let mut raw = hex::decode(&share.share_hex).unwrap();
        raw[5] ^= 0xff;
        share.share_hex = hex::encode(raw);
        let fake = dir.path().join("share-falsa.json");
        std::fs::write(&fake, serde_json::to_vec(&share).unwrap()).unwrap();
        let err = combine_recovery(
            &[paths[0].clone(), fake],
            &dir.path().join("payload.age"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("NO verifica"), "{err}");
    }

    #[test]
    fn partes_de_otro_reparto_no_se_mezclan() {
        let (dir, paths) = ensayo(2, 3);
        let (_dir2, paths2) = ensayo(2, 3);
        let err = combine_recovery(
            &[paths[0].clone(), paths2[1].clone()],
            &dir.path().join("payload.age"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("otro reparto"), "{err}");
    }

    #[test]
    fn operador_elige_umbral_y_limites_en_llano() {
        // 3-de-5 también funciona: el operador manda.
        let (dir, paths) = ensayo(3, 5);
        let chosen: Vec<PathBuf> = vec![paths[4].clone(), paths[1].clone(), paths[2].clone()];
        let out = combine_recovery(&chosen, &dir.path().join("payload.age")).unwrap();
        assert_eq!(out, b"clave-de-la-base-de-datos-de-la-familia");
        assert!(validate_threshold(1, 3).is_err());
        assert!(validate_threshold(4, 3).is_err());
        assert!(validate_threshold(2, 21).is_err());
        assert!(validate_threshold(2, 3).is_ok());
    }

    #[test]
    fn no_sobrescribe_reparto_sin_force() {
        let (dir, _paths) = ensayo(2, 3);
        assert!(split_recovery(b"otro", dir.path(), 2, 3, false).is_err());
        assert!(split_recovery(b"otro", dir.path(), 2, 3, true).is_ok());
    }
}
