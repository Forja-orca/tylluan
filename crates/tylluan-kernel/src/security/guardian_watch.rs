//! Oleada 5 bloque B — huecos 3 y 4 del guardian (sub-bloque 1.2).
//!
//! 3) **Vigia firmado fuera de sombra**: exportacion de solo lectura del
//!    estado del guardian + resumen del diario, firmada con HMAC-SHA256
//!    con subclave derivada de la clave de instalacion existente
//!    (`defense_shell::resolve_key`: token maestro o
//!    `.tylluan-defense-key` 0600). El vigia asincrono verifica el
//!    fichero exportado antes de regenerarlo: si la firma no verifica
//!    (manipulacion o rotacion de clave), NO lo pisa — preserva la
//!    evidencia, lo nombra como hallazgo en llano y nunca lo da por
//!    verde. Interruptor del operador:
//!    `[security.guardian_watch] vigia_firmado = "encendido"|"apagado"`.
//!
//! 4) **Autocuracion acotada**: lista blanca reversible SOLO de estado
//!    derivado malformado (ver [`heal_candidates`]), con snapshot previo
//!    preservado, verificacion tras reparar y rollback exacto.
//!    Interruptor: `autocuracion = "preguntar"` (default: solo propone,
//!    el operador confirma por endpoint) | `"apagado"` |
//!    `"automatica"` (solo la lista blanca). Nunca borra datos reales ni
//!    memoria: bases (silva/peers/diario/planes), `defense-shell.json`
//!    (incidentes/cuarentenas reales) y temporales huerfanos (carrera
//!    con escritura viva) quedan FUERA a proposito, porque repararlos
//!    no seria seguro ni reversible.

use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub const EXPORT_FILE: &str = "guardian-export.json";
pub const EXPORT_VERSION: u32 = 1;
const DOMAIN: &[u8] = b"tylluan-guardian-watch-v1:";
/// Tope de ids malos del diario en la exportacion (el conteo va entero).
const MAX_BAD_IDS: usize = 100;

// ---------------------------------------------------------------------------
// Interruptores del operador (lenguaje llano)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VigiaMode {
    Encendido,
    Apagado,
    /// Valor desconocido: se trata como encendido (default seguro de
    /// solo lectura) y se nombra, nunca se acepta en silencio.
    DesconocidoEncendido,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealMode {
    /// Default seguro: propone; solo repara si el operador confirma.
    Preguntar,
    Apagado,
    Automatica,
    /// Valor desconocido: cae a preguntar (nunca a automatica) y se nombra.
    DesconocidoPreguntar,
}

pub fn vigia_mode(raw: &str) -> VigiaMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "encendido" | "on" | "true" => VigiaMode::Encendido,
        "apagado" | "off" | "false" => VigiaMode::Apagado,
        _ => VigiaMode::DesconocidoEncendido,
    }
}

pub fn heal_mode(raw: &str) -> HealMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "preguntar" | "ask" => HealMode::Preguntar,
        "apagado" | "off" | "false" => HealMode::Apagado,
        "automatica" | "automática" | "auto" => HealMode::Automatica,
        _ => HealMode::DesconocidoPreguntar,
    }
}

impl VigiaMode {
    pub fn enabled(self) -> bool {
        self != VigiaMode::Apagado
    }
    pub fn plain(self, raw: &str) -> String {
        match self {
            VigiaMode::Encendido => "vigia firmado encendido".into(),
            VigiaMode::Apagado => {
                "vigia firmado apagado por el operador ([security.guardian_watch] vigia_firmado = \"apagado\"): no se exporta ni se verifica nada, y no se vende como verificado".into()
            }
            VigiaMode::DesconocidoEncendido => format!(
                "vigia_firmado = \"{raw}\" no es un valor conocido (encendido/apagado): se trata como encendido y se nombra aqui"
            ),
        }
    }
}

impl HealMode {
    pub fn plain(self, raw: &str) -> String {
        match self {
            HealMode::Preguntar => {
                "autocuracion en modo preguntar: solo propone reparaciones de la lista blanca; repara unicamente si el operador confirma".into()
            }
            HealMode::Apagado => {
                "autocuracion apagada por el operador ([security.guardian_watch] autocuracion = \"apagado\"): ni propone ni repara".into()
            }
            HealMode::Automatica => {
                "autocuracion automatica elegida por el operador: solo la lista blanca derivada reversible, con snapshot, verificacion y rollback".into()
            }
            HealMode::DesconocidoPreguntar => format!(
                "autocuracion = \"{raw}\" no es un valor conocido (preguntar/apagado/automatica): se trata como preguntar, nunca como automatica, y se nombra aqui"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Exportacion firmada (solo lectura sobre el estado; escribe su derivado)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalSummary {
    /// `false` = instalacion nueva sin diario todavia (no es hallazgo).
    pub present: bool,
    pub ok: usize,
    pub bad: usize,
    pub bad_ids: Vec<i64>,
    /// Error nombrado al verificar (diario presente pero ilegible).
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedExport {
    pub version: u32,
    pub generated_at_unix: i64,
    pub guardian: crate::security::guardian::GuardianReport,
    pub journal: JournalSummary,
    /// `sin-hallazgos` | `con-hallazgos` | `diario-ilegible`.
    pub estado: String,
    pub plain: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportEnvelope {
    pub export: SignedExport,
    pub algoritmo: String,
    pub firma_hmac_sha256: String,
}

/// Subclave con separacion de dominio desde la clave de instalacion.
pub fn watch_key(installation_key: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(DOMAIN);
    h.update(installation_key);
    h.finalize().into()
}

fn sign(key: &[u8; 32], canonical: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(canonical);
    hex(&mac.finalize().into_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// JSON canonico: claves ordenadas recursivamente, sin espacios. La
/// firma cubre cualquier campo presente, tambien uno anadido a mano.
fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json(&map[*k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub fn build_export(
    report: crate::security::guardian::GuardianReport,
    journal: JournalSummary,
    now_unix: i64,
) -> SignedExport {
    let estado = if journal.error.is_some() {
        "diario-ilegible"
    } else if report.findings.is_empty() && journal.bad == 0 {
        "sin-hallazgos"
    } else {
        "con-hallazgos"
    };
    let plain = match estado {
        "sin-hallazgos" => "Exportacion firmada del guardian: sin hallazgos y diario integro en el momento de exportar.".to_string(),
        "diario-ilegible" => "Exportacion firmada del guardian: el diario esta presente pero no se pudo verificar; se trata como sospechoso, nunca como bueno.".to_string(),
        _ => format!(
            "Exportacion firmada del guardian: {} hallazgo(s) del guardian y {} fila(s) del diario que no verifican; ver el detalle firmado.",
            report.findings.len(),
            journal.bad
        ),
    };
    SignedExport {
        version: EXPORT_VERSION,
        generated_at_unix: now_unix,
        guardian: report,
        journal,
        estado: estado.to_string(),
        plain,
    }
}

pub fn seal(export: &SignedExport, key: &[u8; 32]) -> Result<ExportEnvelope, String> {
    let value = serde_json::to_value(export).map_err(|e| e.to_string())?;
    Ok(ExportEnvelope {
        firma_hmac_sha256: sign(key, canonical_json(&value).as_bytes()),
        algoritmo: "HMAC-SHA256 (subclave de la clave de instalacion)".into(),
        export: export.clone(),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VerifyVerdict {
    /// Solo `true` si la firma verifica de verdad. Nunca verde en silencio.
    pub valida: bool,
    pub estado: String,
    pub plain: String,
    pub generated_at_unix: Option<i64>,
}

/// Verifica bytes de una exportacion (fichero o copia que trae el
/// operador). Firma invalida, JSON ilegible o version desconocida =
/// hallazgo en llano, jamas `valida`.
pub fn verify_export_bytes(bytes: &[u8], key: &[u8; 32]) -> VerifyVerdict {
    let hallazgo = |plain: String| VerifyVerdict {
        valida: false,
        estado: "hallazgo".into(),
        plain,
        generated_at_unix: None,
    };
    // Adaptacion del TL (lote 101): `serde_json::from_slice` sobre bytes leidos de
    // disco lo marca CodeQL (rust/unsafe-deserialization); es un `Value`, sin tipos
    // ejecutables. `Json::from_bytes` es la funcion oficial de axum para bytes ya
    // leidos (mismo criterio que el lote 98).
    let value: serde_json::Value = match axum::Json::<serde_json::Value>::from_bytes(bytes) {
        Ok(axum::Json(v)) => v,
        Err(e) => {
            return hallazgo(format!(
                "La exportacion del guardian no es JSON legible ({e}): se trata como manipulada o corrupta, nunca como buena."
            ));
        }
    };
    let (Some(export), Some(firma)) = (
        value.get("export"),
        value.get("firma_hmac_sha256").and_then(|f| f.as_str()),
    ) else {
        return hallazgo(
            "La exportacion del guardian no trae el contenido firmado o su firma: se trata como manipulada o corrupta, nunca como buena.".into(),
        );
    };
    if export.get("version").and_then(|v| v.as_u64()) != Some(EXPORT_VERSION as u64) {
        return hallazgo(
            "La exportacion del guardian es de una version desconocida: no se da por valida.".into(),
        );
    }
    // Comparacion en tiempo constante via HMAC verify.
    let firma_bytes = (0..firma.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(firma.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>();
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(canonical_json(export).as_bytes());
    let ok = firma_bytes
        .as_deref()
        .is_some_and(|b| mac.verify_slice(b).is_ok());
    if !ok {
        return hallazgo(
            "La firma de la exportacion del guardian NO verifica: alguien o algo la modifico tras firmarla, o la clave de instalacion roto. Se preserva tal cual como evidencia y no se da por buena.".into(),
        );
    }
    VerifyVerdict {
        valida: true,
        estado: export
            .get("estado")
            .and_then(|e| e.as_str())
            .unwrap_or("sin-estado")
            .to_string(),
        plain: "Firma valida: la exportacion es la que firmo el kernel, sin cambios posteriores.".into(),
        generated_at_unix: export.get("generated_at_unix").and_then(|v| v.as_i64()),
    }
}

pub fn export_path(data_dir: &Path) -> PathBuf {
    data_dir.join(EXPORT_FILE)
}

/// Escritura atomica del derivado firmado: tmp unico `create_new` 0600
/// mas rename (mismo patron que el snapshot de defensa). Un symlink
/// pre-plantado en el destino no se sigue para escribir el tmp, y el
/// rename sustituye el enlace, no su objetivo.
pub fn write_export(data_dir: &Path, envelope: &ExportEnvelope) -> Result<PathBuf, String> {
    let path = export_path(data_dir);
    let text = serde_json::to_string_pretty(envelope).map_err(|e| e.to_string())?;
    write_atomic_0600(&path, text.as_bytes())?;
    Ok(path)
}

pub(crate) fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("crear {}: {e}", dir.display()))?;
    }
    use rand::RngCore;
    let mut nonce = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        hex(&nonce)
    ));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("escribir temporal {}: {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let retry = std::fs::remove_file(path).and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e2) = retry {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("renombrar a {}: {e} (reintento: {e2})", path.display()));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Resumen del diario sin escribir nada (verificacion incremental
/// existente; su limite de cache de 1 h queda nombrado en docs y el
/// endpoint de auditoria verifica sin cache).
pub fn journal_summary(audit_db: &Path) -> JournalSummary {
    if !audit_db.exists() {
        return JournalSummary {
            present: false,
            ok: 0,
            bad: 0,
            bad_ids: Vec::new(),
            error: None,
        };
    }
    match crate::transport::server::handler_do::audit::verify_audit_chain_incremental_at(audit_db)
    {
        Ok(report) => {
            let mut bad_ids = report.hash_inconsistent.clone();
            bad_ids.extend(report.link_breaks.iter().copied());
            bad_ids.sort_unstable();
            bad_ids.dedup();
            JournalSummary {
                present: true,
                ok: report.ok,
                bad: report.bad(),
                bad_ids: bad_ids.into_iter().take(MAX_BAD_IDS).collect(),
                error: None,
            }
        }
        Err(e) => JournalSummary {
            present: true,
            ok: 0,
            bad: 0,
            bad_ids: Vec::new(),
            error: Some(e),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WatchCycle {
    pub modo: String,
    /// Veredicto sobre la exportacion anterior, si habia una.
    pub anterior: Option<VerifyVerdict>,
    /// `true` solo si se escribio una exportacion fresca firmada.
    pub exportada: bool,
    pub plain: String,
}

/// Un ciclo del vigia: verifica la exportacion anterior ANTES de
/// regenerar. Si no verifica, no la pisa (evidencia preservada) y el
/// ciclo devuelve hallazgo; la salida es del operador (autocuracion
/// confirmada, que aparta snapshot, o borrarla el a mano).
pub fn watch_cycle(
    data_dir: &Path,
    audit_db: &Path,
    config: Option<&crate::config::TylluanConfig>,
    installation_key: &[u8; 32],
    now_unix: i64,
) -> WatchCycle {
    let raw = config
        .map(|c| c.security.guardian_watch.vigia_firmado.clone())
        .unwrap_or_else(|| "encendido".into());
    let mode = vigia_mode(&raw);
    if !mode.enabled() {
        return WatchCycle {
            modo: mode.plain(&raw),
            anterior: None,
            exportada: false,
            plain: mode.plain(&raw),
        };
    }
    let key = watch_key(installation_key);
    let path = export_path(data_dir);
    let anterior = match std::fs::read(&path) {
        Ok(bytes) => Some(verify_export_bytes(&bytes, &key)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(VerifyVerdict {
            valida: false,
            estado: "hallazgo".into(),
            plain: format!(
                "La exportacion del guardian existe pero no se puede leer ({e}): se trata como sospechosa, nunca como buena, y no se pisa."
            ),
            generated_at_unix: None,
        }),
    };
    if let Some(v) = &anterior
        && !v.valida
    {
        return WatchCycle {
            modo: mode.plain(&raw),
            plain: format!(
                "Vigia firmado: HALLAZGO. {} No se ha regenerado la exportacion para no borrar la evidencia.",
                v.plain
            ),
            anterior,
            exportada: false,
        };
    }
    let report = crate::security::guardian::evaluate(
        &crate::security::guardian::kernel_snapshot_at(config, data_dir, audit_db),
    );
    let export = build_export(report, journal_summary(audit_db), now_unix);
    let plain_estado = export.plain.clone();
    match seal(&export, &key).and_then(|env| write_export(data_dir, &env)) {
        Ok(_) => WatchCycle {
            modo: mode.plain(&raw),
            anterior,
            exportada: true,
            plain: format!("Vigia firmado: exportacion fresca firmada. {plain_estado}"),
        },
        Err(e) => WatchCycle {
            modo: mode.plain(&raw),
            anterior,
            exportada: false,
            plain: format!(
                "Vigia firmado: no se pudo escribir la exportacion firmada ({e}); no se finge vigilancia."
            ),
        },
    }
}

/// Ultimo ciclo del vigia asincrono, para el endpoint del operador.
static LAST_CYCLE: std::sync::Mutex<Option<WatchCycle>> = std::sync::Mutex::new(None);

pub fn record_cycle(cycle: WatchCycle) {
    if let Ok(mut slot) = LAST_CYCLE.lock() {
        *slot = Some(cycle);
    }
}

pub fn last_cycle() -> Option<WatchCycle> {
    LAST_CYCLE.lock().ok().and_then(|s| s.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_report() -> crate::security::guardian::GuardianReport {
        crate::security::guardian::GuardianReport {
            catalog_version: crate::security::guardian::GUARDIAN_CATALOG_VERSION,
            findings: Vec::new(),
            evaluated_rules: vec!["G-01".into()],
            not_evaluated_rules: Vec::new(),
            not_evaluated_details: Vec::new(),
            cedar_mode: "enforce".into(),
            cedar_audit: Vec::new(),
        }
    }

    fn journal_ok() -> JournalSummary {
        JournalSummary { present: true, ok: 3, bad: 0, bad_ids: vec![], error: None }
    }

    #[test]
    fn export_legitimo_verifica_y_manipulado_es_hallazgo_nunca_verde() {
        let key = watch_key(&[7u8; 32]);
        let export = build_export(clean_report(), journal_ok(), 1_700_000_000);
        let env = seal(&export, &key).unwrap();
        let bytes = serde_json::to_vec(&env).unwrap();
        let v = verify_export_bytes(&bytes, &key);
        assert!(v.valida, "{v:?}");
        assert_eq!(v.estado, "sin-hallazgos");

        // Ataque: blanquear un hallazgo / cambiar el estado a mano.
        let mut tampered: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        tampered["export"]["estado"] = serde_json::json!("sin-hallazgos");
        tampered["export"]["journal"]["bad"] = serde_json::json!(0);
        tampered["export"]["generated_at_unix"] = serde_json::json!(1_800_000_000);
        let v = verify_export_bytes(&serde_json::to_vec(&tampered).unwrap(), &key);
        assert!(!v.valida && v.estado == "hallazgo", "{v:?}");

        // Ataque: campo anadido tambien rompe la firma (canonico total).
        let mut extra: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        extra["export"]["nota"] = serde_json::json!("todo bien");
        assert!(!verify_export_bytes(&serde_json::to_vec(&extra).unwrap(), &key).valida);

        // Otra clave (rotacion/forja) y basura: hallazgo, nunca verde.
        assert!(!verify_export_bytes(&bytes, &watch_key(&[9u8; 32])).valida);
        assert!(!verify_export_bytes(b"no json", &key).valida);
        assert!(!verify_export_bytes(b"{}", &key).valida);
    }

    #[test]
    fn interruptores_llanos_y_desconocido_seguro_nombrado() {
        assert!(vigia_mode("encendido").enabled());
        assert!(!vigia_mode("apagado").enabled());
        let desc = vigia_mode("quizas");
        assert!(desc.enabled() && desc.plain("quizas").contains("quizas"));
        assert_eq!(heal_mode("preguntar"), HealMode::Preguntar);
        assert_eq!(heal_mode("automatica"), HealMode::Automatica);
        let desc = heal_mode("lo-que-sea");
        assert_eq!(desc, HealMode::DesconocidoPreguntar);
        assert!(desc.plain("lo-que-sea").contains("nunca como automatica"));
    }

    #[test]
    fn ciclo_no_pisa_exportacion_manipulada_y_apagado_no_exporta() {
        let dir = std::env::temp_dir().join(format!(
            "tylluan-watch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let audit = dir.join("guild_audit.db");
        let key = [3u8; 32];

        // Legitimo: primer ciclo exporta firmado y verifica.
        let cycle = watch_cycle(&dir, &audit, None, &key, 100);
        assert!(cycle.exportada, "{cycle:?}");
        let bytes = std::fs::read(export_path(&dir)).unwrap();
        assert!(verify_export_bytes(&bytes, &watch_key(&key)).valida);

        // Ataque: manipular el fichero; el siguiente ciclo lo detecta
        // y NO lo pisa (evidencia intacta byte a byte).
        let mut tampered: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        tampered["export"]["estado"] = serde_json::json!("sin-hallazgos");
        tampered["export"]["plain"] = serde_json::json!("todo bien");
        let tampered_bytes = serde_json::to_vec(&tampered).unwrap();
        std::fs::write(export_path(&dir), &tampered_bytes).unwrap();
        let cycle = watch_cycle(&dir, &audit, None, &key, 200);
        assert!(!cycle.exportada, "{cycle:?}");
        assert!(cycle.plain.contains("HALLAZGO"), "{cycle:?}");
        assert_eq!(std::fs::read(export_path(&dir)).unwrap(), tampered_bytes);

        // Operador manda: apagado no exporta ni verifica, y lo nombra.
        let mut cfg = crate::config::TylluanConfig::default();
        cfg.security.guardian_watch.vigia_firmado = "apagado".into();
        std::fs::remove_file(export_path(&dir)).unwrap();
        let cycle = watch_cycle(&dir, &audit, Some(&cfg), &key, 300);
        assert!(!cycle.exportada && !export_path(&dir).exists(), "{cycle:?}");
        assert!(cycle.plain.contains("apagado por el operador"), "{cycle:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// Autocuracion acotada (hueco 4): lista blanca derivada reversible
// ---------------------------------------------------------------------------

pub const HEAL_DIR: &str = "guardian-heal";
const KEY_FILES: &[&str] = &[".tylluan-defense-key", ".tylluan-db-key"];
const CACHE_FILE: &str = "fingerprint_cache.json";

/// Lo que NO se autocura y por que, en llano (tambien va al endpoint):
/// repararlo no seria seguro ni reversible.
pub const HEAL_EXCLUDED_PLAIN: &str = "Fuera de la autocuracion a proposito: memoria y bases reales (silva.db, peers.db, diario de auditoria, planes pendientes) y defense-shell.json (incidentes y cuarentenas reales) nunca se tocan; las filas huerfanas dentro de esas bases tampoco, porque borrarlas seria borrar datos reales sin vuelta atras exacta. Los temporales huerfanos tampoco: pueden ser una escritura viva de otro proceso. Los permisos en Windows (ACL) tampoco: con la std no hay rollback exacto garantizado.";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealCandidate {
    pub id: String,
    pub sujeto: String,
    pub plain: String,
    pub reversible: String,
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

#[cfg(unix)]
fn unix_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o777)
}

/// Candidatos reales ahora mismo. Solo estado derivado malformado;
/// un symlink nunca es candidato (su rollback no seria exacto).
pub fn heal_candidates(data_dir: &Path, key: &[u8; 32]) -> Vec<HealCandidate> {
    let mut out = Vec::new();
    #[cfg(unix)]
    for name in KEY_FILES {
        let path = data_dir.join(name);
        if path.is_file() && !is_symlink(&path)
            && let Some(mode) = unix_mode(&path)
            && mode & 0o077 != 0
        {
            out.push(HealCandidate {
                id: format!("permisos-clave:{name}"),
                sujeto: (*name).to_string(),
                plain: format!(
                    "El fichero de clave {name} se puede leer/escribir por grupo u otros (modo {mode:o}); la reparacion lo deja solo para ti (600) sin tocar su contenido."
                ),
                reversible: "snapshot del modo anterior; rollback restaura el modo exacto".into(),
            });
        }
    }
    let cache = data_dir.join(CACHE_FILE);
    if cache.is_file() && !is_symlink(&cache) {
        let malformed = std::fs::read(&cache).map_or(true, |bytes| {
            serde_json::from_slice::<serde_json::Value>(&bytes).map_or(true, |v| {
                v.get("version").and_then(|x| x.as_u64()) != Some(1)
                    || !v.get("entries").is_some_and(|e| e.is_object())
            })
        });
        if malformed {
            out.push(HealCandidate {
                id: "cache-huellas-malformada".into(),
                sujeto: CACHE_FILE.into(),
                plain: "La cache derivada de huellas de modelos (fingerprint_cache.json) esta malformada; se regenera vacia y se recalcula sola. No es memoria ni dato real.".into(),
                reversible: "snapshot de los bytes exactos; rollback los restaura tal cual".into(),
            });
        }
    }
    let export = export_path(data_dir);
    if export.is_file() && !is_symlink(&export)
        && let Ok(bytes) = std::fs::read(&export)
        && !verify_export_bytes(&bytes, key).valida
    {
        out.push(HealCandidate {
            id: "exportacion-guardian-invalida".into(),
            sujeto: EXPORT_FILE.into(),
            plain: "La exportacion firmada del guardian no verifica (manipulada, corrupta o clave rotada); la reparacion aparta una copia intacta como evidencia y regenera una exportacion fresca firmada.".into(),
            reversible: "snapshot de los bytes exactos preservado; rollback los restaura tal cual".into(),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealOutcome {
    pub id: String,
    /// reparado | propuesto | apagado | sin-candidato | error | rollback
    pub estado: String,
    pub plain: String,
    pub snapshot: Option<String>,
}

fn heal_audit(data_dir: &Path, entry: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    let dir = data_dir.join(HEAL_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("crear {}: {e}", dir.display()))?;
    let path = dir.join("audit.jsonl");
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path).map_err(|e| format!("auditoria de autocuracion: {e}"))?;
    writeln!(f, "{entry}").map_err(|e| format!("auditoria de autocuracion: {e}"))?;
    f.sync_all().map_err(|e| format!("auditoria de autocuracion: {e}"))
}

fn snapshot_dir(data_dir: &Path, now_unix: i64) -> Result<PathBuf, String> {
    use rand::RngCore;
    let mut nonce = [0u8; 6];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let dir = data_dir.join(HEAL_DIR).join(format!("{now_unix}-{}", hex(&nonce)));
    std::fs::create_dir_all(&dir).map_err(|e| format!("crear snapshot {}: {e}", dir.display()))?;
    Ok(dir)
}

fn write_snapshot_meta(dir: &Path, meta: &serde_json::Value) -> Result<(), String> {
    write_atomic_0600(&dir.join("meta.json"), meta.to_string().as_bytes())
}

#[cfg(unix)]
fn restore_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("restaurar modo de {}: {e}", path.display()))
}

/// Aplica (o propone) una reparacion de la lista blanca. Sin
/// candidato real con ese id no toca nada: un id forjado contra un
/// dato real (`silva.db`, rutas con `..`) cae en `sin-candidato`.
pub fn heal_apply(
    data_dir: &Path,
    audit_db: &Path,
    config: Option<&crate::config::TylluanConfig>,
    installation_key: &[u8; 32],
    candidate_id: &str,
    confirmado_por_operador: bool,
    now_unix: i64,
) -> HealOutcome {
    let raw = config
        .map(|c| c.security.guardian_watch.autocuracion.clone())
        .unwrap_or_else(|| "preguntar".into());
    let mode = heal_mode(&raw);
    let outcome = |estado: &str, plain: String, snapshot: Option<String>| HealOutcome {
        id: candidate_id.to_string(),
        estado: estado.to_string(),
        plain,
        snapshot,
    };
    if mode == HealMode::Apagado {
        return outcome("apagado", mode.plain(&raw), None);
    }
    let key = watch_key(installation_key);
    let Some(candidate) = heal_candidates(data_dir, &key)
        .into_iter()
        .find(|c| c.id == candidate_id)
    else {
        return outcome(
            "sin-candidato",
            "No hay ninguna reparacion de la lista blanca con ese id sobre estado derivado malformado ahora mismo; no se ha tocado nada. Los datos reales nunca son candidatos.".into(),
            None,
        );
    };
    if mode != HealMode::Automatica && !confirmado_por_operador {
        return outcome(
            "propuesto",
            format!("Propuesta sin aplicar ({}): {}", mode.plain(&raw), candidate.plain),
            None,
        );
    }
    // Auditoria ANTES de tocar: sin auditoria no hay reparacion.
    if let Err(e) = heal_audit(data_dir, &serde_json::json!({
        "ts": now_unix, "accion": "inicio", "id": candidate.id,
        "sujeto": candidate.sujeto, "confirmado_por_operador": confirmado_por_operador,
        "modo": raw,
    })) {
        return outcome("error", format!("No se repara sin auditoria: {e}"), None);
    }
    let snap = match snapshot_dir(data_dir, now_unix) {
        Ok(d) => d,
        Err(e) => return outcome("error", e, None),
    };
    let snap_name = snap.file_name().map(|n| n.to_string_lossy().to_string());
    let result = heal_apply_inner(data_dir, audit_db, config, installation_key, &candidate, &snap, now_unix);
    let (estado, plain) = match result {
        Ok(plain) => ("reparado", plain),
        Err(e) => ("error", e),
    };
    let _ = heal_audit(data_dir, &serde_json::json!({
        "ts": now_unix, "accion": "resultado", "id": candidate.id,
        "estado": estado, "plain": plain, "snapshot": snap_name,
    }));
    outcome(estado, plain, snap_name)
}

fn heal_apply_inner(
    data_dir: &Path,
    audit_db: &Path,
    config: Option<&crate::config::TylluanConfig>,
    installation_key: &[u8; 32],
    candidate: &HealCandidate,
    snap: &Path,
    now_unix: i64,
) -> Result<String, String> {
    let key = watch_key(installation_key);
    if let Some(name) = candidate.id.strip_prefix("permisos-clave:") {
        #[cfg(unix)]
        {
            if !KEY_FILES.contains(&name) {
                return Err("fichero de clave fuera de la lista blanca".into());
            }
            let path = data_dir.join(name);
            let mode = unix_mode(&path).ok_or("no se pudo leer el modo actual")?;
            // Snapshot SOLO del modo: jamas una copia de la clave.
            write_snapshot_meta(snap, &serde_json::json!({
                "id": candidate.id, "sujeto": name, "tipo": "modo", "modo_original": mode,
            }))?;
            restore_mode(&path, 0o600)?;
            match unix_mode(&path) {
                Some(0o600) => Ok(format!(
                    "{name} queda solo para ti (600, antes {mode:o}); contenido intacto. Rollback con el snapshot restaura el modo exacto."
                )),
                other => {
                    let _ = restore_mode(&path, mode);
                    Err(format!("verificacion tras reparar fallo (modo {other:?}); rollback al modo {mode:o} aplicado"))
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = name;
            Err("permisos de clave: sin rollback exacto en esta plataforma, no se incluye".into())
        }
    } else if candidate.id == "cache-huellas-malformada" {
        let path = data_dir.join(CACHE_FILE);
        let original = std::fs::read(&path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        let mode = unix_mode(&path);
        write_atomic_0600(&snap.join("original.bin"), &original)?;
        write_snapshot_meta(snap, &serde_json::json!({
            "id": candidate.id, "sujeto": CACHE_FILE, "tipo": "bytes",
        }))?;
        write_atomic_0600(&path, br#"{"version":1,"entries":{}}"#)?;
        #[cfg(unix)]
        if let Some(mode) = mode {
            let _ = restore_mode(&path, mode);
        }
        let ok = std::fs::read(&path).is_ok_and(|b| {
            serde_json::from_slice::<serde_json::Value>(&b)
                .is_ok_and(|v| v.get("version").and_then(|x| x.as_u64()) == Some(1))
        });
        if ok {
            Ok("Cache de huellas regenerada vacia y verificada; los bytes malformados quedan en el snapshot y el rollback los restaura exactos.".into())
        } else {
            let _ = write_atomic_0600(&path, &original);
            Err("verificacion tras regenerar la cache fallo; rollback exacto aplicado".into())
        }
    } else if candidate.id == "exportacion-guardian-invalida" {
        let path = export_path(data_dir);
        let original = std::fs::read(&path).map_err(|e| e.to_string())?;
        write_atomic_0600(&snap.join("original.bin"), &original)?;
        write_snapshot_meta(snap, &serde_json::json!({
            "id": candidate.id, "sujeto": EXPORT_FILE, "tipo": "bytes",
        }))?;
        let report = crate::security::guardian::evaluate(
            &crate::security::guardian::kernel_snapshot_at(config, data_dir, audit_db),
        );
        let export = build_export(report, journal_summary(audit_db), now_unix);
        let envelope = seal(&export, &key)?;
        write_export(data_dir, &envelope)?;
        let ok = std::fs::read(&path)
            .is_ok_and(|b| verify_export_bytes(&b, &key).valida);
        if ok {
            Ok("Exportacion invalida apartada intacta en el snapshot como evidencia y exportacion fresca firmada verificada. Rollback restaura los bytes exactos apartados.".into())
        } else {
            let _ = write_atomic_0600(&path, &original);
            Err("la exportacion regenerada no verifico; rollback exacto aplicado".into())
        }
    } else {
        Err("reparacion fuera de la lista blanca".into())
    }
}

/// Rollback exacto desde un snapshot de autocuracion. El nombre se
/// confina a `guardian-heal/<snapshot>` y el sujeto a la lista blanca.
/// Correccion F (M-6): el snapshot no va firmado, asi que el tipo se
/// acota por sujeto como lo crea la reparacion legitima: `bytes` solo
/// para cache/exportacion (NUNCA sobrescribe el contenido de una
/// clave: su reparacion legitima solo toca permisos y no copia la
/// clave), `modo` solo para ficheros de clave y enmascarado a
/// `0o777` (sin setuid/setgid/sticky forjados). Un snapshot forjado
/// contra la clave se rechaza sin tocar nada.
pub fn heal_rollback(data_dir: &Path, snapshot_name: &str, now_unix: i64) -> HealOutcome {
    let outcome = |estado: &str, plain: String| HealOutcome {
        id: format!("rollback:{snapshot_name}"),
        estado: estado.to_string(),
        plain,
        snapshot: Some(snapshot_name.to_string()),
    };
    if snapshot_name.is_empty()
        || !snapshot_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return outcome("error", "Nombre de snapshot invalido; no se ha tocado nada.".into());
    }
    let snap = data_dir.join(HEAL_DIR).join(snapshot_name);
    if is_symlink(&snap.join("meta.json")) || is_symlink(&snap.join("original.bin")) {
        return outcome("error", "El snapshot contiene un enlace simbolico; rollback rechazado sin tocar nada.".into());
    }
    let meta: serde_json::Value = match std::fs::read(snap.join("meta.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        Some(m) => m,
        None => return outcome("error", "Snapshot no encontrado o ilegible; no se ha tocado nada.".into()),
    };
    let sujeto = meta.get("sujeto").and_then(|s| s.as_str()).unwrap_or("");
    let tipo = meta.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
    let es_clave = KEY_FILES.contains(&sujeto);
    let allowed = match tipo {
        // Bytes solo sobre estado derivado regenerable, jamas clave.
        "bytes" => sujeto == CACHE_FILE || sujeto == EXPORT_FILE,
        // Modo solo sobre la clave, como lo crea permisos-clave.
        "modo" => es_clave,
        _ => false,
    };
    if !allowed {
        return outcome(
            "error",
            format!("El snapshot apunta a «{sujeto}» con tipo «{tipo}», fuera de lo que la autocuracion crea (bytes solo cache/exportacion, modo solo clave); no se ha tocado nada."),
        );
    }
    let target = data_dir.join(sujeto);
    if is_symlink(&target) {
        return outcome("error", "El destino es un enlace simbolico; rollback rechazado sin tocar nada.".into());
    }
    let result = match tipo {
        "modo" => {
            #[cfg(unix)]
            {
                match meta.get("modo_original").and_then(|m| m.as_u64()) {
                    // Enmascarado a permisos ordinarios: un modo
                    // forjado con setuid no se restaura tal cual.
                    Some(mode) if mode <= 0o7777 => {
                        let mode = (mode as u32) & 0o777;
                        restore_mode(&target, mode)
                            .map(|()| format!("Modo exacto {mode:o} restaurado en {sujeto}."))
                    }
                    _ => Err("snapshot sin modo original valido".into()),
                }
            }
            #[cfg(not(unix))]
            {
                Err("rollback de modo no disponible en esta plataforma".into())
            }
        }
        "bytes" => match std::fs::read(snap.join("original.bin")) {
            Ok(bytes) => {
                #[cfg(unix)]
                let mode = unix_mode(&target);
                let written = write_atomic_0600(&target, &bytes);
                #[cfg(unix)]
                if written.is_ok()
                    && let Some(mode) = mode
                {
                    let _ = restore_mode(&target, mode & 0o777);
                }
                written.and_then(|()| {
                    let exact = std::fs::read(&target).is_ok_and(|b| b == bytes);
                    if exact {
                        Ok(format!("Bytes exactos del snapshot restaurados en {sujeto}."))
                    } else {
                        Err("el rollback no dejo los bytes exactos".into())
                    }
                })
            }
            Err(e) => Err(format!("snapshot sin bytes originales: {e}")),
        },
        _ => Err("snapshot de tipo desconocido".into()),
    };
    match result {
        Ok(plain) => {
            let _ = heal_audit(data_dir, &serde_json::json!({
                "ts": now_unix, "accion": "rollback", "snapshot": snapshot_name,
                "sujeto": sujeto, "plain": plain,
            }));
            outcome("rollback", plain)
        }
        Err(e) => outcome("error", e),
    }
}

#[cfg(test)]
mod heal_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tylluan-heal-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg_autocuracion(mode: &str) -> crate::config::TylluanConfig {
        let mut cfg = crate::config::TylluanConfig::default();
        cfg.security.guardian_watch.autocuracion = mode.into();
        cfg
    }

    #[test]
    fn autocuracion_no_toca_dato_real_ni_con_id_forjado() {
        let dir = temp_dir("real");
        std::fs::write(dir.join("silva.db"), b"memoria real").unwrap();
        std::fs::write(dir.join(CACHE_FILE), b"{malformado").unwrap();
        let cfg = cfg_autocuracion("automatica");
        for forged in ["silva.db", "../silva.db", "permisos-clave:silva.db", "borrar-memoria"] {
            let out = heal_apply(&dir, &dir.join("guild_audit.db"), Some(&cfg), &[1u8; 32], forged, true, 10);
            assert_eq!(out.estado, "sin-candidato", "{forged}: {out:?}");
        }
        assert_eq!(std::fs::read(dir.join("silva.db")).unwrap(), b"memoria real");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preguntar_propone_sin_tocar_y_confirmado_repara_con_rollback_exacto() {
        let dir = temp_dir("cache");
        let original = b"{esto no es json de cache".to_vec();
        std::fs::write(dir.join(CACHE_FILE), &original).unwrap();
        let audit = dir.join("guild_audit.db");

        // Default preguntar sin confirmar: propone, no toca.
        let cfg = cfg_autocuracion("preguntar");
        let out = heal_apply(&dir, &audit, Some(&cfg), &[1u8; 32], "cache-huellas-malformada", false, 10);
        assert_eq!(out.estado, "propuesto", "{out:?}");
        assert_eq!(std::fs::read(dir.join(CACHE_FILE)).unwrap(), original);

        // Apagado: ni con confirmacion (el interruptor manda).
        let cfg = cfg_autocuracion("apagado");
        let out = heal_apply(&dir, &audit, Some(&cfg), &[1u8; 32], "cache-huellas-malformada", true, 11);
        assert_eq!(out.estado, "apagado", "{out:?}");
        assert_eq!(std::fs::read(dir.join(CACHE_FILE)).unwrap(), original);

        // Operador confirma: repara, verifica, audita; rollback exacto.
        let cfg = cfg_autocuracion("preguntar");
        let out = heal_apply(&dir, &audit, Some(&cfg), &[1u8; 32], "cache-huellas-malformada", true, 12);
        assert_eq!(out.estado, "reparado", "{out:?}");
        let repaired = std::fs::read(dir.join(CACHE_FILE)).unwrap();
        assert_ne!(repaired, original);
        assert!(heal_candidates(&dir, &watch_key(&[1u8; 32])).is_empty());
        let audit_log = std::fs::read_to_string(dir.join(HEAL_DIR).join("audit.jsonl")).unwrap();
        assert!(audit_log.contains("cache-huellas-malformada") && audit_log.contains("reparado"), "{audit_log}");
        let snap = out.snapshot.expect("snapshot");
        let back = heal_rollback(&dir, &snap, 13);
        assert_eq!(back.estado, "rollback", "{back:?}");
        assert_eq!(std::fs::read(dir.join(CACHE_FILE)).unwrap(), original);

        // Rollback forjado fuera de la lista blanca: no toca nada.
        let forged = dir.join(HEAL_DIR).join("forjado");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(forged.join("meta.json"), r#"{"sujeto":"silva.db","tipo":"bytes"}"#).unwrap();
        std::fs::write(forged.join("original.bin"), b"pwned").unwrap();
        std::fs::write(dir.join("silva.db"), b"memoria real").unwrap();
        let back = heal_rollback(&dir, "forjado", 14);
        assert_eq!(back.estado, "error", "{back:?}");
        assert_eq!(std::fs::read(dir.join("silva.db")).unwrap(), b"memoria real");
        assert_eq!(heal_rollback(&dir, "../fuera", 15).estado, "error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permisos_clave_repara_sin_copiar_la_clave_y_rollback_modo_exacto() {
        // REGLA 13: se gatea el cuerpo, no la funcion.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = temp_dir("permisos");
            let key_path = dir.join(".tylluan-defense-key");
            std::fs::write(&key_path, "ab".repeat(32)).unwrap();
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let cfg = cfg_autocuracion("automatica");
            let out = heal_apply(
                &dir, &dir.join("guild_audit.db"), Some(&cfg), &[1u8; 32],
                "permisos-clave:.tylluan-defense-key", false, 20,
            );
            assert_eq!(out.estado, "reparado", "{out:?}");
            assert_eq!(unix_mode(&key_path), Some(0o600));
            assert_eq!(std::fs::read_to_string(&key_path).unwrap(), "ab".repeat(32));
            // El snapshot no contiene la clave, solo el modo.
            let snap = dir.join(HEAL_DIR).join(out.snapshot.clone().unwrap());
            assert!(!snap.join("original.bin").exists());
            let back = heal_rollback(&dir, &out.snapshot.unwrap(), 21);
            assert_eq!(back.estado, "rollback", "{back:?}");
            assert_eq!(unix_mode(&key_path), Some(0o644));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Correccion F (M-6) ataque: snapshot forjado de tipo bytes
    /// contra la clave no sobrescribe su contenido; modo forjado con
    /// setuid se enmascara; legitimo: bytes de cache si restaura.
    #[test]
    fn rollback_forjado_sobre_clave_rechazado() {
        let dir = temp_dir("forjado-clave");
        let clave = "ab".repeat(32);
        std::fs::write(dir.join(".tylluan-defense-key"), &clave).unwrap();
        std::fs::create_dir_all(dir.join(HEAL_DIR).join("forjado")).unwrap();
        std::fs::write(
            dir.join(HEAL_DIR).join("forjado").join("meta.json"),
            r#"{"sujeto":".tylluan-defense-key","tipo":"bytes"}"#,
        )
        .unwrap();
        std::fs::write(dir.join(HEAL_DIR).join("forjado").join("original.bin"), b"clave-del-atacante").unwrap();
        let back = heal_rollback(&dir, "forjado", 40);
        assert_eq!(back.estado, "error", "{back:?}");
        assert_eq!(std::fs::read_to_string(dir.join(".tylluan-defense-key")).unwrap(), clave);
        // Modo sobre cache (nunca lo crea la reparacion legitima): no.
        std::fs::create_dir_all(dir.join(HEAL_DIR).join("forjado2")).unwrap();
        std::fs::write(
            dir.join(HEAL_DIR).join("forjado2").join("meta.json"),
            r#"{"sujeto":"fingerprint_cache.json","tipo":"modo","modo_original":511}"#,
        )
        .unwrap();
        assert_eq!(heal_rollback(&dir, "forjado2", 41).estado, "error");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Modo forjado con setuid (0o4755=2541): queda 0o755.
            std::fs::create_dir_all(dir.join(HEAL_DIR).join("forjado3")).unwrap();
            std::fs::write(
                dir.join(HEAL_DIR).join("forjado3").join("meta.json"),
                r#"{"sujeto":".tylluan-defense-key","tipo":"modo","modo_original":2541}"#,
            )
            .unwrap();
            let back = heal_rollback(&dir, "forjado3", 42);
            assert_eq!(back.estado, "rollback", "{back:?}");
            let mode = std::fs::metadata(dir.join(".tylluan-defense-key"))
                .unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o755, "sin setuid forjado");
            assert_eq!(std::fs::read_to_string(dir.join(".tylluan-defense-key")).unwrap(), clave);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exportacion_invalida_se_aparta_y_regenera_firmada() {
        let dir = temp_dir("export");
        std::fs::write(export_path(&dir), b"{\"export\":{},\"firma_hmac_sha256\":\"00\"}").unwrap();
        let cfg = cfg_autocuracion("preguntar");
        let out = heal_apply(
            &dir, &dir.join("guild_audit.db"), Some(&cfg), &[5u8; 32],
            "exportacion-guardian-invalida", true, 30,
        );
        assert_eq!(out.estado, "reparado", "{out:?}");
        let bytes = std::fs::read(export_path(&dir)).unwrap();
        assert!(verify_export_bytes(&bytes, &watch_key(&[5u8; 32])).valida);
        // Evidencia apartada intacta + rollback exacto a lo invalido.
        let back = heal_rollback(&dir, &out.snapshot.unwrap(), 31);
        assert_eq!(back.estado, "rollback", "{back:?}");
        assert_eq!(
            std::fs::read(export_path(&dir)).unwrap(),
            b"{\"export\":{},\"firma_hmac_sha256\":\"00\"}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // B1-F1 (U-O5-HUECOS-TEST, T8079): heal_rollback rechaza un destino que
    // es un enlace simbolico; ninguna prueba lo ejercitaba, por eso la
    // mutacion "rollback acepta destino symlink" sobrevivia. En maquinas
    // sin privilegio de symlink el test no tiene efecto (salta con aviso);
    // en unix corre siempre.
    #[cfg(unix)]
    fn crear_symlink(origen: &std::path::Path, destino: &std::path::Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(origen, destino)
    }
    #[cfg(windows)]
    fn crear_symlink(origen: &std::path::Path, destino: &std::path::Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(origen, destino)
    }

    #[test]
    fn rollback_destino_symlink_rechazado() {
        let dir = temp_dir("symlink");
        let audit = dir.join("guild_audit.db");
        std::fs::write(dir.join(CACHE_FILE), b"{malformado").unwrap();
        let cfg = cfg_autocuracion("preguntar");
        let out = heal_apply(&dir, &audit, Some(&cfg), &[1u8; 32], "cache-huellas-malformada", true, 30);
        assert_eq!(out.estado, "reparado", "{out:?}");
        let snap = out.snapshot.expect("snapshot");
        std::fs::remove_file(dir.join(CACHE_FILE)).unwrap();
        let fuera = dir.join("fuera-del-perimetro.txt");
        std::fs::write(&fuera, b"datos fuera").unwrap();
        if let Err(e) = crear_symlink(&fuera, &dir.join(CACHE_FILE)) {
            // En unix no hace falta privilegio: si falla, es un fallo real.
            if cfg!(unix) {
                panic!("no se pudo crear el enlace simbolico: {e}");
            }
            eprintln!("symlink no creable en esta maquina ({e}); verificacion sin efecto aqui");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let back = heal_rollback(&dir, &snap, 31);
        assert_eq!(back.estado, "error", "{back:?}");
        assert!(back.plain.contains("enlace simbolico"), "{back:?}");
        assert!(is_symlink(&dir.join(CACHE_FILE)), "el enlace no debe tocarse");
        assert_eq!(std::fs::read(&fuera).unwrap(), b"datos fuera", "lo apuntado intacto");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
