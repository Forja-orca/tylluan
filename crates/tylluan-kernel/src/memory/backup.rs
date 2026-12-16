use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::fs;
use tracing::{info, warn, error, debug};
use chrono::{Local, Datelike};

/// Manages rotating backups for TylluanNexus databases.
pub struct BackupManager {
    backup_dir: PathBuf,
}

impl Default for BackupManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BackupManager {
    pub fn new() -> Self {
        // D4986 (opcion A del TL): la carpeta de copias sigue al DATA_DIR efectivo.
        // Antes era `data/backups` relativo al cwd, asi que el backup de una instancia
        // con TYLLUAN_DATA_DIR propio caia en el directorio equivocado.
        Self::with_dir(crate::config::data_file("backups"))
    }

    pub fn with_dir(backup_dir: PathBuf) -> Self {
        // D6: si la carpeta nace aquí, nace cerrada (700 en Unix): guarda
        // copias completas de la memoria. Si ya existía no se le reescriben
        // permisos sin orden del operador; los ficheros de cada ciclo sí
        // se cierran a 600 al publicarse.
        let existed = backup_dir.exists();
        fs::create_dir_all(&backup_dir).ok();
        if !existed {
            restrict_permissions(&backup_dir, 0o700);
        }
        Self { backup_dir }
    }

    /// ¿Hay ya copias/manifiestos de ciclos anteriores? Distingue una
    /// instalación nueva (aún sin bases: nada que copiar todavía) de una
    /// establecida a la que de repente le faltan todas las bases
    /// (borrado, DATA_DIR equivocado): lo segundo es error, no arranque.
    /// D6 programación: cuándo toca el primer ciclo tras arrancar y cada
    /// cuánto se repite. Antes era «24 h desde el arranque, primer tick
    /// saltado»: un kernel reiniciado a diario no hacía backup NUNCA.
    /// Ahora manda la edad del manifiesto más reciente: sin manifiesto,
    /// primer ciclo a los 5 min (bases ya creadas, sin competir con el
    /// arranque); manifiesto vencido, al minuto; si no, cuando cumpla el
    /// intervalo. El operador puede fijar
    /// `TYLLUAN_BACKUP_INTERVAL_SECS` / `TYLLUAN_BACKUP_INITIAL_DELAY_SECS`.
    pub fn schedule(&self) -> (u64, u64) {
        let newest_age_secs = newest_backup_manifest(&self.backup_dir).and_then(|(t, _)| {
            std::time::SystemTime::now()
                .duration_since(t)
                .ok()
                .map(|d| d.as_secs())
        });
        backup_schedule_from_values(
            std::env::var("TYLLUAN_BACKUP_INTERVAL_SECS").ok().as_deref(),
            std::env::var("TYLLUAN_BACKUP_INITIAL_DELAY_SECS")
                .ok()
                .as_deref(),
            newest_age_secs,
        )
    }

    fn has_previous_backup(&self) -> bool {
        let Ok(entries) = fs::read_dir(&self.backup_dir) else {
            return false;
        };
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            (name.starts_with("manifest_") && name.ends_with(".json"))
                || name.ends_with(".db.bak")
        })
    }

    /// Perform a high-integrity backup of all critical databases.
    /// Uses SQLite's VACUUM INTO for atomic hot backups with WAL integrity,
    /// or simple copy as fallback.
    ///
    /// D6 contract: complete or loud. Every database that exists in the
    /// DATA_DIR is copied this cycle or named in `failed`; missing critical
    /// databases are named in `missing`; either makes the cycle return
    /// `Err` (the scheduler logs it, never blocks boot) instead of a
    /// silent partial success. If encryption at rest is requested but
    /// this binary has no SQLCipher, nothing is written at all
    /// (fail-closed, never a plaintext copy).
    ///
    /// Arranque/instalación nueva: si aún no existe NINGUNA base y nunca
    /// hubo un ciclo anterior, no hay nada que proteger todavía; el ciclo
    /// se aplaza con aviso y SIN manifiesto (no se reclama un backup que
    /// no existe) y el arranque no se rompe. En cuanto existe alguna
    /// base —o hubo copias anteriores— que falte alguna es INCOMPLETO y
    /// devuelve `Err`: un DATA_DIR vacío en una instalación establecida
    /// jamás se da por bueno.
    pub async fn backup_all(&self) -> Result<()> {
        info!("💾 [BackupManager] Starting scheduled brain backup...");
        let established = self.has_previous_backup();
        let encrypt_requested = crate::config::encrypt_at_rest_requested().await?;
        let report = self
            .backup_sources(&database_sources(), encrypt_requested)
            .await?;
        if report.is_preinit(established) {
            warn!(
                "⚠️ [BackupManager] Aún no existe ninguna base en el DATA_DIR ({}): \
                 instalación nueva o arranque sin inicializar; no se escribe \
                 manifiesto ni se da el backup por hecho, se reintenta en el \
                 próximo ciclo. Faltantes: {}",
                crate::config::data_dir().display(),
                report.missing.join(", ")
            );
            return Ok(());
        }
        if !report.missing.is_empty() {
            warn!(
                "⚠️ [BackupManager] Faltan {} base(s) en el DATA_DIR ({}): no se han copiado: {}",
                report.missing.len(),
                crate::config::data_dir().display(),
                report.missing.join(", ")
            );
        }
        warn!("⚠️ [BackupManager] Copia en el mismo disco{}: protégela con cifrado de disco o cópiala fuera (3-2-1).",
            if report.encrypted { "" } else { " y sin cifrar (encrypt_at_rest desactivado o binario sin SQLCipher)" });
        report.ensure_complete(established)?;
        // Drill del propio ciclo: el manifiesto recién publicado tiene que
        // verificar contra los slots recién escritos; si no, el ciclo no
        // se da por bueno aunque las copias parecieran salir.
        let verified = verify_backup_slot(&self.backup_dir, report.day)
            .context("el backup automático no pasa su propia verificación SHA-256")?;
        info!(
            "💾 [BackupManager] Brain backup cycle completed ({} bases, {} verificadas).",
            report.copied.len(),
            verified
        );
        Ok(())
    }

    /// Núcleo comprobable del backup automático (D6). Solo entran en el
    /// manifiesto las copias hechas EN ESTE ciclo: antes, si VACUUM y el
    /// fallback fallaban, se hasheaba el fichero viejo del slot y el
    /// manifiesto lo presentaba como copia fresca.
    pub async fn backup_sources(
        &self,
        databases: &[(String, PathBuf)],
        encrypt_requested: bool,
    ) -> Result<BackupReport> {
        if encrypt_requested && !cfg!(feature = "encryption") {
            bail!(
                "encrypt_at_rest=true pero este binario no se compiló con \
                 SQLCipher (--features encryption): backup automático \
                 rechazado sin escribir nada (fail-closed, nunca en claro)"
            );
        }
        let day_of_week = Local::now().weekday().number_from_monday(); // 1-7
        let mut report = BackupReport {
            copied: Vec::new(),
            missing: Vec::new(),
            failed: Vec::new(),
            encrypted: encrypt_requested,
            day: day_of_week,
        };
        let mut manifiesto: Vec<serde_json::Value> = Vec::new();

        for (label, src_path) in databases {
            if !src_path.exists() {
                report.missing.push(label.clone());
                continue;
            }
            let target_filename = format!("{label}_{day_of_week}.db.bak");
            let target_path = self.backup_dir.join(&target_filename);
            // D6: la copia nace en temporal y solo reemplaza el slot tras
            // pasar cifrado + hash. Un fallo (o una copia en claro pese a
            // encrypt_at_rest) jamás destruye la copia buena anterior.
            let vacuum_tmp = target_path.with_extension("tmp");
            let copy_tmp = target_path.with_extension("copy.tmp");
            let tmp_path = if self.vacuum_into_tmp(label, src_path, &vacuum_tmp) {
                Some(vacuum_tmp.clone())
            } else if BackupManager::fallback_into_tmp(label, src_path, &copy_tmp).await {
                Some(copy_tmp.clone())
            } else {
                None
            };
            let Some(tmp_path) = tmp_path else {
                report.failed.push(label.clone());
                continue;
            };
            // D6 fail-closed: si se pidió cifrado, la copia NO puede ser
            // SQLite en claro (VACUUM INTO desde SQLCipher podría producir
            // claro según la build), ni un fichero corto/ilegible que no
            // se pueda demostrar cifrado. Se borra el temporal, el slot
            // anterior se conserva y cuenta como fallo.
            if encrypt_requested && !looks_encrypted(&tmp_path) {
                error!(
                    "🛑 [BackupManager] La copia de {label} no se puede demostrar cifrada pese a encrypt_at_rest: se borra el temporal {} y se conserva el slot anterior",
                    tmp_path.display()
                );
                let _ = fs::remove_file(&tmp_path);
                report.failed.push(label.clone());
                continue;
            }
            let (hash, bytes) = match sha256_file(&tmp_path) {
                Ok(v) => v,
                Err(e) => {
                    error!("🛑 [BackupManager] No se pudo hashear la copia de {label}: {e}");
                    let _ = fs::remove_file(&tmp_path);
                    report.failed.push(label.clone());
                    continue;
                }
            };
            if let Err(e) = replace_file(&tmp_path, &target_path) {
                error!(
                    "🛑 [BackupManager] No se pudo publicar la copia de {label} en {}: {e}",
                    target_path.display()
                );
                let _ = fs::remove_file(&tmp_path);
                report.failed.push(label.clone());
                continue;
            }
            restrict_permissions(&target_path, 0o600);
            manifiesto.push(serde_json::json!({
                "label": label,
                "file": target_filename,
                "sha256": hash,
                "bytes": bytes,
            }));
            report.copied.push(label.clone());
        }

        if report.copied.is_empty() {
            // Sin ninguna copia nueva no se toca el manifiesto anterior:
            // sigue describiendo verazmente los slots que quedan, y un
            // ciclo vacío jamás destruye la metadata de la última copia
            // buena. `backup_all` decide si es pre-init o error.
            return Ok(report);
        }

        // Manifiesto v2 atómico (tmp + sync + rename), JSON de verdad
        // (antes se construía a mano sin escapar etiquetas). Solo lista
        // copias de ESTE ciclo; faltantes/fallidas van declaradas y hacen
        // fallar la verificación del slot.
        let manifest = serde_json::json!({
            "version": 2,
            "day": day_of_week,
            "created_at": chrono::Local::now().to_rfc3339(),
            "encrypted": encrypt_requested,
            "missing": report.missing,
            "failed": report.failed,
            "files": manifiesto,
        });
        let manifest_path = self.backup_dir.join(format!("manifest_{day_of_week}.json"));
        let manifest_tmp = self.backup_dir.join(format!(".manifest_{day_of_week}.json.tmp"));
        {
            let mut f = fs::File::create(&manifest_tmp).with_context(|| {
                format!("creando manifiesto {}", manifest_tmp.display())
            })?;
            f.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
            f.sync_all()?;
        }
        restrict_permissions(&manifest_tmp, 0o600);
        replace_file(&manifest_tmp, &manifest_path).with_context(|| {
            format!("publicando manifiesto {}", manifest_path.display())
        })?;
        Ok(report)
    }

    /// VACUUM INTO a temporal. `true` solo si el temporal quedó con la
    /// copia nueva; publicar en el slot es paso aparte, tras cifrado+hash
    /// (antes el rename se ignoraba con `let _` y el slot viejo se
    /// hasheaba como fresco).
    fn vacuum_into_tmp(&self, label: &str, src_path: &Path, tmp_path: &Path) -> bool {
        let conn = match crate::config::open_db(src_path) {
            Ok(c) => c,
            Err(e) => {
                warn!("⚠️ [BackupManager] Failed to open {label} for VACUUM INTO: {e}, falling back to copy");
                return false;
            }
        };
        let _ = fs::remove_file(tmp_path);
        let escaped = tmp_path.to_string_lossy().replace('\'', "''");
        let sql = format!("VACUUM INTO '{escaped}'");
        match conn.execute_batch(&sql) {
            Ok(()) => {
                debug!("✅ [BackupManager] VACUUM INTO backup created for {label}: {}", tmp_path.display());
                true
            }
            Err(e) => {
                warn!("⚠️ [BackupManager] VACUUM INTO failed for {label}: {e}, falling back to copy");
                let _ = fs::remove_file(tmp_path);
                false
            }
        }
    }

    /// Verify the integrity of a database file using SQLite PRAGMA.
    pub async fn check_integrity(db_path: &str) -> Result<bool> {
        if !Path::new(db_path).exists() {
            return Ok(true); // Nothing to check
        }

        let conn = crate::config::open_db(std::path::Path::new(db_path))
            .with_context(|| format!("Failed to open {db_path} for integrity check"))?;
        
        let status: String = conn.query_row("PRAGMA integrity_check;", [], |row| row.get(0))?;
        
        if status == "ok" {
            Ok(true)
        } else {
            error!("❌ [IntegrityCheck] Database corrupted at {}: {}", db_path, status);
            Ok(false)
        }
    }


    /// U-BACKUP-AUTO (T7474, guard H3 de ronin-2): fallback de copia directa
    /// cuando VACUUM INTO no llego a hacerse. Lo tipico es que la fuente este
    /// CORRUPTA, y el fallback antiguo machacaba el slot del dia con esos bytes,
    /// destruyendo la mejor copia disponible. Fail-closed: solo se copia si la
    /// fuente pasa PRAGMA integrity_check; si esta corrupta (Ok(false)) o no se
    /// puede verificar (Err), se conserva el slot previo y se registra.
    /// D6: copia a temporal (un corte a mitad no trunca el slot bueno) y
    /// devuelve si la copia se hizo de verdad. Publicar en el slot es
    /// paso aparte, tras cifrado+hash.
    async fn fallback_into_tmp(label: &str, src_path: &Path, tmp_path: &Path) -> bool {
        let fuente_sana = BackupManager::check_integrity(&src_path.to_string_lossy())
            .await
            .unwrap_or(false);
        if !fuente_sana {
            error!(
                "🛑 [BackupManager] Fuente de {} NO pasa integrity_check: NO se machaca el slot del dia (se conserva la copia previa)",
                label
            );
            return false;
        }
        let _ = fs::remove_file(tmp_path);
        match fs::copy(src_path, tmp_path) {
            Ok(_) => {
                debug!("✅ [BackupManager] Copy backup created for {}: {}", label, tmp_path.display());
                true
            }
            Err(e) => {
                warn!("⚠️ [BackupManager] Failed to backup {}: {}", label, e);
                let _ = fs::remove_file(tmp_path);
                false
            }
        }
    }

    /// Solo tests: fallback completo temporal→slot, para probar el guard
    /// H3 sin montar un ciclo entero.
    #[cfg(test)]
    async fn fallback_backup(label: &str, src_path: &Path, target_path: &Path) -> bool {
        let tmp_path = target_path.with_extension("copy.tmp");
        if !BackupManager::fallback_into_tmp(label, src_path, &tmp_path).await {
            return false;
        }
        match replace_file(&tmp_path, target_path) {
            Ok(()) => true,
            Err(_) => {
                let _ = fs::remove_file(&tmp_path);
                false
            }
        }
    }
}

/// Resultado de un ciclo de backup automático (D6): qué se copió de verdad,
/// qué faltaba y qué falló. Nada de éxitos parciales silenciosos.
#[derive(Debug, Default)]
pub struct BackupReport {
    pub copied: Vec<String>,
    pub missing: Vec<String>,
    pub failed: Vec<String>,
    pub encrypted: bool,
    /// Slot (día de la semana 1-7) en el que cayó este ciclo.
    pub day: u32,
}

impl BackupReport {
    /// Instalación nueva / arranque aún sin bases: no existe ninguna
    /// fuente, nada falló y nunca hubo un ciclo anterior. No es un
    /// backup bueno (no hay manifiesto que lo reclame): es «todavía no
    /// hay nada que copiar», y no debe romper el arranque.
    pub fn is_preinit(&self, established: bool) -> bool {
        !established
            && self.copied.is_empty()
            && self.failed.is_empty()
            && !self.missing.is_empty()
    }

    /// Completo o error (D6). Parcial con faltantes/fallidas, vacío en
    /// instalación establecida, o vacío sin explicación: `Err`. El único
    /// vacío tolerado es pre-init, que `backup_all` trata aparte.
    pub fn ensure_complete(&self, established: bool) -> Result<()> {
        if self.copied.is_empty() {
            bail!(
                "backup automático sin ninguna base copiada{} (faltantes: {}; fallidas: {})",
                if established {
                    " en una instalación con copias anteriores"
                } else {
                    ""
                },
                self.missing.join(", "),
                self.failed.join(", ")
            );
        }
        if !self.failed.is_empty() || !self.missing.is_empty() {
            bail!(
                "backup automático INCOMPLETO: copiadas {}, faltantes [{}], fallidas [{}]",
                self.copied.len(),
                self.missing.join(", "),
                self.failed.join(", ")
            );
        }
        Ok(())
    }
}

/// Permisos cerrados en Unix para copias/manifiestos (memoria completa).
/// En Windows manda la ACL de la carpeta destino.
fn restrict_permissions(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// Reemplaza `target` por `tmp`. En Unix el rename sobrescribe
/// atómicamente; en Windows no, así que el anterior se aparta a `.prev`
/// y se restaura si el rename del nuevo falla.
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    if cfg!(unix) || !target.exists() {
        return fs::rename(tmp, target);
    }
    let prev = target.with_extension("prev");
    let _ = fs::remove_file(&prev);
    fs::rename(target, &prev)?;
    match fs::rename(tmp, target) {
        Ok(()) => {
            let _ = fs::remove_file(&prev);
            Ok(())
        }
        Err(e) => {
            let _ = fs::rename(&prev, target);
            Err(e)
        }
    }
}

/// D6 fail-closed: solo se acepta como cifrada una copia legible de al
/// menos una cabecera cuyo inicio NO sea el magic de SQLite en claro
/// (SQLCipher cifra también la cabecera). Corto/ilegible/en claro: no
/// demostrable => se rechaza.
fn looks_encrypted(path: &Path) -> bool {
    let mut buf = [0u8; 16];
    match fs::File::open(path).and_then(|mut f| f.read_exact(&mut buf)) {
        Ok(()) => &buf != b"SQLite format 3\0",
        Err(_) => false,
    }
}

/// SHA-256 en streaming + tamaño (no cargar bases enteras en RAM).
fn sha256_file(path: &Path) -> Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    let mut f = fs::File::open(path).with_context(|| format!("abriendo {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}

/// D6 drill del slot automático: verifica el manifiesto de un día contra
/// los ficheros guardados (SHA-256 + tamaño). Un byte alterado, un fichero
/// ausente o un manifiesto con faltantes/fallidas hace fallar la
/// verificación. Devuelve cuántos ficheros verificaron.
pub fn verify_backup_slot(backup_dir: &Path, day_of_week: u32) -> Result<usize> {
    let manifest_path = backup_dir.join(format!("manifest_{day_of_week}.json"));
    let text = fs::read_to_string(&manifest_path).with_context(|| {
        format!("sin manifiesto de backup {}", manifest_path.display())
    })?;
    let manifest: serde_json::Value =
        serde_json::from_str(&text).context("manifiesto de backup no es JSON válido")?;
    if let Some(day) = manifest.get("day").and_then(|v| v.as_u64())
        && day != u64::from(day_of_week)
    {
        bail!("manifiesto del slot {day_of_week} declara day={day}: no es de este slot");
    }
    let encrypted = manifest
        .get("encrypted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    for field in ["missing", "failed"] {
        if let Some(list) = manifest.get(field).and_then(|v| v.as_array())
            && !list.is_empty()
        {
            bail!(
                "slot {day_of_week} incompleto: {field} = {}",
                serde_json::to_string(list).unwrap_or_default()
            );
        }
    }
    let files = manifest
        .get("files")
        .and_then(|v| v.as_array())
        .filter(|f| !f.is_empty())
        .ok_or_else(|| anyhow::anyhow!("slot {day_of_week} sin ficheros en el manifiesto"))?;
    let mut seen = std::collections::HashSet::new();
    for entry in files {
        // Manifiestos v1 no traían "file": era <label>_<día>.db.bak.
        let file = entry
            .get("file")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                entry
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|label| format!("{label}_{day_of_week}.db.bak"))
            })
            .ok_or_else(|| anyhow::anyhow!("entrada de manifiesto sin fichero"))?;
        if file.contains('/') || file.contains('\\') || file.contains("..") {
            bail!("entrada de manifiesto con nombre inseguro: {file}");
        }
        if !seen.insert(file.clone()) {
            bail!("entrada duplicada en el manifiesto: {file}");
        }
        // Manifiesto que reclama cifrado con una copia en claro dentro:
        // el hash puede cuadrar y aun así es una copia en claro.
        if encrypted && !looks_encrypted(&backup_dir.join(&file)) {
            bail!("{file} está en claro (o ilegible) pese a que el manifiesto declara cifrado");
        }
        let expected = entry
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("{file} sin SHA-256 en el manifiesto"))?;
        let (got, bytes) = sha256_file(&backup_dir.join(&file))?;
        if got != expected {
            bail!("SHA-256 mismatch en {file}: manifiesto {expected}, fichero {got}");
        }
        if let Some(expected_bytes) = entry.get("bytes").and_then(|v| v.as_u64())
            && bytes != expected_bytes
        {
            bail!("tamaño mismatch en {file}: manifiesto {expected_bytes}, fichero {bytes}");
        }
    }
    Ok(files.len())
}

/// Bases que se copian y su etiqueta, resueltas contra el **DATA_DIR efectivo**
/// (D4986). Antes eran literales `"data/..."` relativos al cwd, así que una
/// instancia con `TYLLUAN_DATA_DIR` propio hacía el backup de **otra** carpeta (o de
/// ninguna) y lo daba por bueno.
pub fn database_sources() -> Vec<(String, std::path::PathBuf)> {
    // P0 seguridad pasiva: antes solo 4 bases fijas de ~15; ahora se
    // descubren todas las .db del DATA_DIR (las 4 críticas siempre, aunque
    // falten, para que el aviso de faltantes siga existiendo).
    let mut out: Vec<(String, std::path::PathBuf)> = Vec::new();
    for (label, file) in [("silva", "silva.db"), ("tylluan", "tylluan.db"), ("mailbox", "mailbox.db"), ("audit", "audit.db")] {
        out.push((label.to_string(), crate::config::data_file(file)));
    }
    if let Ok(entries) = fs::read_dir(crate::config::data_dir()) {
        let mut extra: Vec<(String, std::path::PathBuf)> = entries.flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "db").unwrap_or(false))
            .filter_map(|p| p.file_stem().map(|s| (s.to_string_lossy().to_string(), p.clone())))
            .filter(|(label, _)| !out.iter().any(|(l, _)| l == label))
            .collect();
        extra.sort();
        out.extend(extra);
    }
    out
}

/// Manifiesto automático más reciente (mtime, slot 1-7), si hay alguno.
fn newest_backup_manifest(backup_dir: &Path) -> Option<(std::time::SystemTime, u32)> {
    let mut best: Option<(std::time::SystemTime, u32)> = None;
    for day in 1..=7u32 {
        let path = backup_dir.join(format!("manifest_{day}.json"));
        if let Ok(modified) = fs::metadata(&path).and_then(|m| m.modified())
            && best.is_none_or(|(t, _)| modified > t)
        {
            best = Some((modified, day));
        }
    }
    best
}

/// Slot (1-7) del manifiesto automático más reciente, si hay alguno.
fn newest_backup_manifest_day(backup_dir: &Path) -> Option<u32> {
    newest_backup_manifest(backup_dir).map(|(_, day)| day)
}

/// Núcleo comprobable de `BackupManager::schedule`: (primer ciclo en
/// segundos, intervalo en segundos), con valores de entorno ya leídos.
pub fn backup_schedule_from_values(
    interval_env: Option<&str>,
    initial_env: Option<&str>,
    newest_age_secs: Option<u64>,
) -> (u64, u64) {
    let interval = interval_env
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(24 * 3600)
        .clamp(60, 7 * 24 * 3600);
    let initial = match initial_env.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(v) => v.clamp(1, 24 * 3600),
        None => match newest_age_secs {
            None => 300.min(interval),
            Some(age) if age >= interval => 60.min(interval),
            Some(age) => interval - age,
        },
    };
    (initial, interval)
}

/// Helper to run a full system integrity check at startup.
///
/// D6/arranque: que las bases críticas aún no existan (instalación
/// nueva) o que el último slot automático no verifique se AVISA, nunca
/// rompe el arranque: esta función devuelve `Ok` y el llamador continúa.
/// Lo que no se hace es resumirlo como «healthy» en silencio.
pub async fn run_startup_integrity_check() -> Result<()> {
    info!("🛡️ [Integrity] Running startup database validation...");
    
    let critical = database_sources()
        .into_iter()
        .filter(|(label, _)| label == "silva" || label == "tylluan")
        .map(|(_, path)| path)
        .collect::<Vec<_>>();
    for db in critical {
        let db_str = db.to_string_lossy().to_string();
        // D4986: `check_integrity` devuelve Ok(true) para un fichero que no existe
        // («nada que comprobar»), así que antes un DATA_DIR vacío se resumía como
        // «healthy». Se dice explícitamente que falta.
        if !db.exists() {
            warn!(
                "⚠️ [Integrity] no existe {} (DATA_DIR {}): no hay nada que verificar",
                db.display(),
                crate::config::data_dir().display()
            );
            continue;
        }
        match BackupManager::check_integrity(&db_str).await {
            Ok(true) => info!("✅ [Integrity] {} is healthy", db_str),
            Ok(false) => {
                warn!("⚠️ [Integrity] {} reported issues! Attempting recovery from last backup...", db_str);
                // Future: Implement auto-restore from backup_dir
            }
            Err(e) => error!("❌ [Integrity] Could not verify {}: {}", db_str, e),
        }
    }

    // D6 drill al arrancar: el slot automático más reciente tiene que
    // verificar (SHA-256) o se avisa en el log; sin manifiesto aún
    // (instalación nueva) no hay nada que verificar y no se inventa un
    // «ok». Nunca bloquea el arranque.
    let backup_dir = crate::config::data_file("backups");
    match newest_backup_manifest_day(&backup_dir) {
        Some(day) => match verify_backup_slot(&backup_dir, day) {
            Ok(n) => info!("✅ [Integrity] último backup automático (slot {day}) verifica: {n} fichero(s)"),
            Err(e) => error!(
                "❌ [Integrity] el último backup automático (slot {day}) NO verifica: {e}. \
                 No restaures de ese slot sin revisar; el arranque continúa"
            ),
        },
        None => info!("ℹ️ [Integrity] aún no hay backup automático que verificar"),
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_check_integrity_nonexistent_and_valid() {
        assert!(BackupManager::check_integrity("data/nonexistent_db_12345.db").await.unwrap());

        let temp_dir = tempfile::tempdir().unwrap();
        let test_db = temp_dir.path().join("test_integrity.db");
        {
            let conn = crate::config::open_db(&test_db).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'val');").unwrap();
        }
        assert!(BackupManager::check_integrity(&test_db.to_string_lossy()).await.unwrap());
    }

    #[tokio::test]
    async fn test_backup_all_with_vacuum_into() {
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        assert!(mgr.backup_dir.exists());
        // D6: ya no "salta en silencio sin error": el núcleo reporta
        // faltantes/fallidas y backup_all devuelve Err si incompleto.
        let src = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&src).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('x');").unwrap();
        }
        let report = mgr
            .backup_sources(&[("silva".to_string(), src)], false)
            .await
            .unwrap();
        assert_eq!(report.copied, vec!["silva".to_string()]);
        assert!(report.missing.is_empty() && report.failed.is_empty());
    }

    /// D6: si una base existente está corrupta, no entra en el manifiesto
    /// hasheando el slot viejo como si fuera copia fresca (bug anterior),
    /// queda en `failed`, y el slot previo se conserva. La verificación
    /// del slot detecta después un byte alterado.
    #[tokio::test]
    async fn manifiesto_no_hashea_slot_viejo_y_byte_alterado_falla() {
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        let buena = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&buena).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('ok');").unwrap();
        }
        let corrupta = temp_dir.path().join("audit.db");
        fs::write(&corrupta, b"no-es-sqlite").unwrap();
        // Slot viejo de audit: no debe presentarse como copia de hoy.
        let dia = Local::now().weekday().number_from_monday();
        fs::write(backup_dir.join(format!("audit_{dia}.db.bak")), b"COPIA_VIEJA").unwrap();

        let report = mgr
            .backup_sources(
                &[
                    ("silva".to_string(), buena),
                    ("audit".to_string(), corrupta),
                    ("mailbox".to_string(), temp_dir.path().join("mailbox.db")),
                ],
                false,
            )
            .await
            .unwrap();
        assert_eq!(report.copied, vec!["silva".to_string()]);
        assert_eq!(report.failed, vec!["audit".to_string()]);
        assert_eq!(report.missing, vec!["mailbox".to_string()]);
        assert_eq!(
            fs::read(backup_dir.join(format!("audit_{dia}.db.bak"))).unwrap(),
            b"COPIA_VIEJA",
            "el slot previo se conserva, pero no se vende como fresco"
        );
        let manifest: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(backup_dir.join(format!("manifest_{dia}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["files"].as_array().unwrap().len(), 1);
        assert_eq!(manifest["failed"][0], "audit");
        // Drill del slot: incompleto => falla aunque silva esté íntegra.
        assert!(verify_backup_slot(&backup_dir, dia).is_err());

        // Ciclo completo íntegro: drill pasa; un byte alterado lo rompe.
        let mgr2 = BackupManager::with_dir(backup_dir.clone());
        let buena2 = temp_dir.path().join("silva.db");
        let report = mgr2
            .backup_sources(&[("silva".to_string(), buena2)], false)
            .await
            .unwrap();
        assert_eq!(report.copied.len(), 1);
        assert_eq!(verify_backup_slot(&backup_dir, dia).unwrap(), 1);
        let slot = backup_dir.join(format!("silva_{dia}.db.bak"));
        let mut bytes = fs::read(&slot).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&slot, &bytes).unwrap();
        let err = verify_backup_slot(&backup_dir, dia).unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "got: {err}");
    }

    /// D6 fail-closed: cifrado pedido sin SQLCipher en el binario =>
    /// error y ni un fichero escrito.
    #[cfg(not(feature = "encryption"))]
    #[tokio::test]
    async fn cifrado_pedido_sin_sqlcipher_no_escribe_nada() {
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        let src = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&src).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT);").unwrap();
        }
        let err = mgr
            .backup_sources(&[("silva".to_string(), src)], true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fail-closed"), "got: {err}");
        assert_eq!(
            fs::read_dir(&backup_dir).unwrap().count(),
            0,
            "no debe quedar copia en claro ni manifiesto"
        );
    }

    /// D4986 (opción A del TL): las bases del backup siguen al DATA_DIR efectivo.
    /// MUTACION: volver a `PathBuf::from(format!("data/{file}"))` en `data_file` deja
    /// este test en rojo.
    #[tokio::test]
    async fn las_bases_del_backup_siguen_al_data_dir() {
        let _g = crate::test_env::serial();
        let previo = std::env::var("TYLLUAN_DATA_DIR").ok();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", "D:/tmp/instancia-backup") };
        let fuentes = super::database_sources();
        let backup_dir = BackupManager::new().backup_dir.clone();
        match previo {
            Some(p) => unsafe { std::env::set_var("TYLLUAN_DATA_DIR", p) },
            None => unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") },
        }

        assert!(fuentes.len() >= 4, "silva, tylluan, mailbox, audit como mínimo");
        for (label, path) in &fuentes {
            assert!(
                path.starts_with("D:/tmp/instancia-backup"),
                "la base {label} tiene que colgar del DATA_DIR: {}",
                path.display()
            );
        }
        assert!(
            backup_dir.starts_with("D:/tmp/instancia-backup"),
            "la carpeta de copias tambien: {}",
            backup_dir.display()
        );
    }

    /// U-BACKUP-AUTO (T7474, guard H3): el fallback NO machaca el slot del dia
    /// si la fuente esta corrupta. MUTACION: dentro de fallback_backup, cambiar
    /// fuente_sana por true (copiar siempre, como el fallback antiguo) deja este
    /// test en rojo: el slot quedaria con los bytes corruptos de la fuente.
    #[tokio::test]
    async fn el_fallback_no_machaca_el_slot_del_dia_si_la_fuente_esta_corrupta() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot = temp_dir.path().join("silva_1.db.bak");
        fs::write(&slot, b"COPIA_BUENA_PREVIA").unwrap();
        let fuente = temp_dir.path().join("silva.db");
        fs::write(&fuente, b"no-es-una-base-sqlite").unwrap();

        BackupManager::fallback_backup("silva", &fuente, &slot).await;

        let tras = fs::read(&slot).unwrap();
        assert_eq!(
            tras,
            b"COPIA_BUENA_PREVIA",
            "el slot del dia debe conservarse intacto (guard H3)"
        );
    }

    /// Camino sano del fallback: si la fuente pasa integrity_check, SI se copia.
    #[tokio::test]
    async fn el_fallback_copia_cuando_la_fuente_esta_sana() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot = temp_dir.path().join("tylluan_3.db.bak");
        fs::write(&slot, b"VIEJA").unwrap();
        let fuente = temp_dir.path().join("fuente_sana.db");
        {
            let conn = crate::config::open_db(&fuente).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('FILA_SANA_123');").unwrap();
        }

        BackupManager::fallback_backup("tylluan", &fuente, &slot).await;

        let tras = fs::read(&slot).unwrap();
        assert!(
            String::from_utf8_lossy(&tras).contains("FILA_SANA_123"),
            "el slot debe contener la copia de la fuente sana ({} bytes)",
            tras.len()
        );
    }

    /// D6/arranque: instalación nueva sin ninguna base todavía => ciclo
    /// aplazado (pre-init), sin manifiesto que reclame un backup
    /// inexistente y sin error que rompa el arranque. Pero el mismo
    /// vacío en una instalación con copias anteriores, o un parcial con
    /// alguna base ya creada, es INCOMPLETO y devuelve error.
    #[tokio::test]
    async fn sin_bases_todavia_es_preinit_no_error_ni_manifiesto() {
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        let sources = vec![
            ("silva".to_string(), temp_dir.path().join("silva.db")),
            ("mailbox".to_string(), temp_dir.path().join("mailbox.db")),
        ];
        assert!(!mgr.has_previous_backup());
        let report = mgr.backup_sources(&sources, false).await.unwrap();
        assert!(report.copied.is_empty() && report.failed.is_empty());
        assert_eq!(report.missing.len(), 2);
        assert!(report.is_preinit(false), "sin bases y sin historia: pre-init");
        assert!(
            !report.is_preinit(true),
            "con historia, el mismo vacío ya no es pre-init"
        );
        assert!(
            report.ensure_complete(true).is_err(),
            "vacío en instalación establecida: error, nunca éxito silencioso"
        );
        assert_eq!(
            fs::read_dir(&backup_dir).unwrap().count(),
            0,
            "pre-init no escribe manifiesto ni slots"
        );
        assert!(newest_backup_manifest_day(&backup_dir).is_none());

        // Parcial: una base ya existe y otra falta => incompleto aunque
        // no haya historia (ya hay algo que proteger y algo sin copiar).
        let src = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&src).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT);").unwrap();
        }
        let report = mgr.backup_sources(&sources, false).await.unwrap();
        assert_eq!(report.copied, vec!["silva".to_string()]);
        assert!(!report.is_preinit(false));
        let err = report.ensure_complete(false).unwrap_err();
        assert!(err.to_string().contains("INCOMPLETO"), "got: {err}");
        assert!(err.to_string().contains("mailbox"), "got: {err}");
    }

    /// D6: un ciclo sin ninguna copia nueva no destruye el manifiesto de
    /// la última copia buena; ese slot sigue verificando y el ciclo
    /// vacío en instalación establecida sigue siendo error.
    #[tokio::test]
    async fn ciclo_vacio_conserva_manifiesto_anterior_y_sigue_siendo_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        let src = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&src).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('ok');").unwrap();
        }
        let report = mgr
            .backup_sources(&[("silva".to_string(), src)], false)
            .await
            .unwrap();
        report.ensure_complete(false).unwrap();
        let dia = report.day;
        assert_eq!(verify_backup_slot(&backup_dir, dia).unwrap(), 1);
        let manifest_before =
            fs::read(backup_dir.join(format!("manifest_{dia}.json"))).unwrap();
        assert!(mgr.has_previous_backup());
        assert_eq!(newest_backup_manifest_day(&backup_dir), Some(dia));

        // La fuente desaparece (borrado / DATA_DIR equivocado).
        let report = mgr
            .backup_sources(
                &[("silva".to_string(), temp_dir.path().join("no-esta.db"))],
                false,
            )
            .await
            .unwrap();
        assert!(report.copied.is_empty());
        assert!(!report.is_preinit(true));
        assert!(report.ensure_complete(true).is_err());
        assert_eq!(
            fs::read(backup_dir.join(format!("manifest_{dia}.json"))).unwrap(),
            manifest_before,
            "el manifiesto bueno no se sobrescribe con un ciclo vacío"
        );
        assert_eq!(
            verify_backup_slot(&backup_dir, dia).unwrap(),
            1,
            "la última copia buena sigue verificando"
        );
    }

    /// D6 fail-closed de cabecera: en claro, corto o ilegible nunca se
    /// acepta como cifrado; un manifiesto que reclama cifrado con copia
    /// en claro dentro no verifica aunque el hash cuadre.
    #[test]
    fn copia_en_claro_no_pasa_por_cifrada_ni_en_verify() {
        let temp_dir = tempfile::tempdir().unwrap();
        let plain = temp_dir.path().join("plain.db.bak");
        fs::write(&plain, b"SQLite format 3\0resto-de-la-base").unwrap();
        assert!(!looks_encrypted(&plain));
        let short = temp_dir.path().join("short.db.bak");
        fs::write(&short, b"abc").unwrap();
        assert!(!looks_encrypted(&short));
        assert!(!looks_encrypted(&temp_dir.path().join("no-esta")));
        let opaque = temp_dir.path().join("opaque.db.bak");
        fs::write(&opaque, [7u8; 64]).unwrap();
        assert!(looks_encrypted(&opaque));

        let backup_dir = temp_dir.path().join("backups");
        fs::create_dir_all(&backup_dir).unwrap();
        let slot = backup_dir.join("silva_2.db.bak");
        fs::copy(&plain, &slot).unwrap();
        let (hash, bytes) = sha256_file(&slot).unwrap();
        let manifest = serde_json::json!({
            "version": 2, "day": 2, "encrypted": true,
            "missing": [], "failed": [],
            "files": [{"label": "silva", "file": "silva_2.db.bak",
                       "sha256": hash, "bytes": bytes}],
        });
        fs::write(
            backup_dir.join("manifest_2.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let err = verify_backup_slot(&backup_dir, 2).unwrap_err();
        assert!(err.to_string().contains("en claro"), "got: {err}");

        // Manifiesto de otro slot / entrada duplicada: también falla.
        let manifest = serde_json::json!({
            "version": 2, "day": 3, "encrypted": false,
            "missing": [], "failed": [],
            "files": [{"label": "silva", "file": "silva_2.db.bak",
                       "sha256": hash, "bytes": bytes}],
        });
        fs::write(
            backup_dir.join("manifest_2.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        assert!(verify_backup_slot(&backup_dir, 2).is_err());
    }

    /// D6 programación: sin manifiesto el primer ciclo es a los 5 min
    /// (no a las 24 h: reiniciar a diario dejaba sin backup), vencido al
    /// minuto, vigente cuando cumpla; entorno del operador acotado.
    #[test]
    fn programacion_primer_ciclo_segun_edad_del_manifiesto() {
        assert_eq!(backup_schedule_from_values(None, None, None), (300, 86400));
        assert_eq!(
            backup_schedule_from_values(None, None, Some(90000)),
            (60, 86400)
        );
        assert_eq!(
            backup_schedule_from_values(None, None, Some(3600)),
            (82800, 86400)
        );
        assert_eq!(
            backup_schedule_from_values(Some("60"), Some("5"), None),
            (5, 60)
        );
        assert_eq!(
            backup_schedule_from_values(Some("1"), Some("0"), None),
            (1, 60),
            "valores absurdos se acotan, no se obedecen"
        );
        assert_eq!(
            backup_schedule_from_values(Some("basura"), Some("basura"), None),
            (300, 86400)
        );
    }

    /// D6: slot y manifiesto nacen cerrados en Unix (600).
    /// REGLA 13: el #[test] compila en todos los SO; se gatea el cuerpo.
    #[tokio::test]
    async fn slot_y_manifiesto_con_permisos_600() {
        #[cfg(unix)]
        {
        use std::os::unix::fs::PermissionsExt;
        let temp_dir = tempfile::tempdir().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let mgr = BackupManager::with_dir(backup_dir.clone());
        assert_eq!(
            fs::metadata(&backup_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let src = temp_dir.path().join("silva.db");
        {
            let conn = crate::config::open_db(&src).unwrap();
            conn.execute_batch("CREATE TABLE t (v TEXT);").unwrap();
        }
        let report = mgr
            .backup_sources(&[("silva".to_string(), src)], false)
            .await
            .unwrap();
        for name in [
            format!("silva_{}.db.bak", report.day),
            format!("manifest_{}.json", report.day),
        ] {
            assert_eq!(
                fs::metadata(backup_dir.join(&name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600,
                "{name} debe ser 600"
            );
        }
        }
    }
}
