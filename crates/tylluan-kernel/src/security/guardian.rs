//! 1.2 — Guardian determinista en el borde del doctor.
//!
//! Oleada 3 bloque A: las 12 reglas del catalogo se evaluan de verdad
//! sobre hechos reales del kernel (ver [`kernel_snapshot_at`]): rutas y
//! config (G-01/G-02/G-06/G-07/G-12), planes pendientes y diario de
//! auditoria (G-03/G-04/G-05/G-09/G-10), integridad de herramientas
//! externas (G-08, disco + registro vivo que aporta el doctor) y pares
//! de federacion (G-11). Una fuente ilegible no se traga: entra como
//! hallazgo G-07 nombrado. Sin red ni LLM; solo lee estado local.
//!
//! Reglas como funciones puras sobre una foto de datos: sin reloj, sin red,
//! sin LLM. La misma foto produce el mismo informe byte a byte (hallazgos
//! ordenados por regla y sujeto), asi que el replay es determinista y un
//! estado limpio da cero falsos positivos medibles en test.
//!
//! Oleada 2 bloque 3: segundo motor Cedar (Apache-2.0) en
//! `security::cedar_guardian`. Las reglas evaluadas se cruzan con
//! politicas Cedar `forbid`; un error de evaluacion de Cedar
//! (skip-on-error) pasa a `not_evaluated` nombrado + hallazgo que
//! deniega/degrada + auditoria, nunca verde en silencio. Interruptor
//! del operador: `[security.guardian_cedar] mode`
//! (enforce/observe/off); el uso normal de agentes no se bloquea,
//! esto solo juzga la foto del doctor.
//!
//! Contencion de este sub-bloque: el guardian OBSERVA en el doctor
//! (`doctor_diagnose` / `GET /api/v1/doctor`) y degrada el estado con
//! mensaje en llano. No borra nada: denegar en caliente ya lo hacen
//! `decide()` y la puerta de efectos (1.1/1.3). El vigia firmado y la
//! autocuracion acotada (huecos 3 y 4) viven en
//! `security::guardian_watch` desde oleada 5 bloque B.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Version del catalogo de reglas (datos versionados, no codigo suelto).
pub const GUARDIAN_CATALOG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GuardianRule {
    pub id: &'static str,
    pub severity: &'static str,
    pub plain: &'static str,
    /// Accion RECOMENDADA al operador. El guardian del doctor solo
    /// observa: nunca afirma haber bloqueado, congelado, cortado ni
    /// puesto en cuarentena nada. Denegar en caliente es de `decide()`
    /// y de la puerta de efectos, no de esta foto.
    pub auto_action: &'static str,
    pub escalate: bool,
    /// `true` solo si este sub-bloque la evalua de verdad sobre datos
    /// reales. Lo demas se reporta en `not_evaluated_rules`.
    pub evaluated: bool,
}

/// Catalogo G-01..G-12 completo, las 12 evaluadas (oleada 3 bloque A).
/// Si una regla no puede correr (error Cedar), pasa a `not_evaluated`
/// nombrada en el informe: nunca verde en silencio.
pub const GUARDIAN_CATALOG: &[GuardianRule] = &[
    GuardianRule { id: "G-01", severity: "alta", plain: "identidad o rol que no sale de la credencial", auto_action: "revisar de donde sale ese rol y revocar la sesion si no es legitima; no borrar nada", escalate: true, evaluated: true },
    GuardianRule { id: "G-02", severity: "critica", plain: "ruta que cambia estado sin clase de autorizacion suficiente", auto_action: "clasificar la ruta o retirarla; mientras tanto, tratarla como no confiable", escalate: true, evaluated: true },
    GuardianRule { id: "G-03", severity: "alta", plain: "memoria no confiable provocando una accion externa sin aprobacion ligada a hash", auto_action: "no aprobar esa accion sin revisar el contenido exacto y poner esa memoria en cuarentena sin borrarla", escalate: true, evaluated: true },
    GuardianRule { id: "G-04", severity: "alta", plain: "herramienta usando capacidades fuera de las declaradas", auto_action: "revisar la declaracion de capacidades de la guild y poner la herramienta en cuarentena si el uso no era legitimo", escalate: true, evaluated: true },
    GuardianRule { id: "G-05", severity: "critica", plain: "cadena del diario rota", auto_action: "preservar copia del diario, investigar la rotura y no reescribir historia; valorar pausar escrituras hasta aclararlo", escalate: true, evaluated: true },
    GuardianRule { id: "G-06", severity: "alta", plain: "definiciones duplicadas que pueden esconder una mala tras una buena", auto_action: "quitar una de las definiciones duplicadas tras revisar cual manda; no borrar nada sin revisar", escalate: true, evaluated: true },
    GuardianRule { id: "G-07", severity: "alta", plain: "estado malformado tratado como sospechoso, nunca como bueno", auto_action: "tratar lo malformado como no confiable, repararlo o retirarlo y escalar si no se sabe de donde salio", escalate: true, evaluated: true },
    GuardianRule { id: "G-08", severity: "alta", plain: "herramienta que cambia sin re-consentimiento", auto_action: "re-aprobar la herramienta con el cambio a la vista o revocarla; hasta entonces, tratarla como no consentida", escalate: true, evaluated: true },
    GuardianRule { id: "G-09", severity: "critica", plain: "secreto saliendo por egress", auto_action: "redactar esa superficie y rotar lo expuesto si llego a salir", escalate: true, evaluated: true },
    GuardianRule { id: "G-10", severity: "alta", plain: "destruccion masiva o irreversible reciente sin punto de vuelta atras ni aprobacion", auto_action: "comprobar si se perdio algo necesario, restaurar desde backup si hace falta y exigir aprobacion o backup antes de la proxima destruccion masiva", escalate: true, evaluated: true },
    GuardianRule { id: "G-11", severity: "alta", plain: "par revocado recibiendo hechos nuevos o replica fuera de miembros", auto_action: "retirar la replica o el dispatch a ese par o espacio, o aprobar el par si es legitimo", escalate: true, evaluated: true },
    GuardianRule { id: "G-12", severity: "media", plain: "configuracion derivada a insegura en silencio", auto_action: "revisar esa configuracion y volver al valor seguro si el cambio no fue decision tuya", escalate: true, evaluated: true },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianFinding {
    pub rule: String,
    pub severity: String,
    pub subject: String,
    pub detail: String,
    pub auto_action: String,
    pub escalate: bool,
    pub plain: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianReport {
    pub catalog_version: u32,
    pub findings: Vec<GuardianFinding>,
    pub evaluated_rules: Vec<String>,
    pub not_evaluated_rules: Vec<String>,
    /// Evaluacion parcial nombrada (oleada 5-A): la regla corrio, pero
    /// una parte de la evidencia no existia (p. ej. filas del diario
    /// anteriores al resumen de argumentos en G-04). Se nombra en llano
    /// sin degradar el doctor para siempre por historia vieja: nunca
    /// verde en silencio, nunca alarma eterna (anti-jaula).
    #[serde(default)]
    pub not_evaluated_details: Vec<String>,
    /// Modo efectivo del guardian Cedar (interruptor del operador).
    pub cedar_mode: String,
    /// Auditoria del cruce Cedar: errores not_evaluated, discrepancias
    /// entre motores, modo off/observe. Vacia solo si Cedar corrio en
    /// enforce y acordo con el motor Rust en todo.
    pub cedar_audit: Vec<String>,
}

/// Una ruta de la foto. `class` es el nombre normalizado de su clase
/// (`public`, `authenticated`, `agent_read`, `agent_write`, `operator`);
/// `None` = sin clasificar. `own_auth`/`inner_gate` nombran la
/// verificacion concreta (handler o puerta interna), nunca un booleano:
/// autodeclararse seguro no basta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteFact {
    pub method: String,
    pub path: String,
    pub class: Option<String>,
    pub own_auth: Option<String>,
    pub inner_gate: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigFacts {
    /// `false` si la config no se pudo leer (G-07, no silencio).
    pub readable: bool,
    pub dev_mode: bool,
    pub host_loopback: bool,
    pub trust_agent_id_header: bool,
    pub oauth_remembered_consent: bool,
    pub capabilities_enforce: bool,
    pub expose_guild_tools: bool,
    pub allow_query_token: bool,
    /// `[security.guardian_cedar] mode` tal cual lo escribio el operador;
    /// el parseo (desconocido -> enforce) vive en cedar_guardian.
    pub cedar_mode: String,
}

/// G-03: una accion externa (plan pendiente o ejecucion del diario)
/// cuya fuente puede ser memoria/contenido no confiable. `approval` es
/// la aprobacion ligada que consta (hash del plan, o intervencion
/// humana registrada en el diario); `content_hash` es el hash recalculado
/// del contenido exacto cuando se conoce. Sin aprobacion, o con hash
/// que no casa, la accion no debio salir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionFact {
    pub subject: String,
    pub untrusted_source: bool,
    pub external: bool,
    pub approval: Option<String>,
    pub content_hash: Option<String>,
}

/// G-04: capacidades que una herramienta uso de verdad (diario) frente
/// a las declaradas en su guild (catalogo). El hecho se construye con
/// la semantica real de `enforce_capabilities`/`capability_executes`
/// (exec_tools declaradas, allowlist de binarios, heuristica de nombre
/// solo sin exec_tools), no con una heuristica paralela. `detail` es
/// el mensaje de `enforce_capabilities` cuando el uso quedo fuera de
/// lo declarado (p. ej. binario fuera de la allowlist).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolUseFact {
    pub subject: String,
    pub declared: Vec<String>,
    pub used: Vec<String>,
    pub detail: String,
    /// G-04 no pudo juzgar la allowlist en esta fila porque el diario
    /// no trae binario extraible (campo no texto, omitido por cota,
    /// redactado o ausente): se nombra como no evaluado, nunca se
    /// convierte en falso positivo ni en verde silencioso.
    pub g04_not_evaluated: bool,
}

/// G-05: resultado de verificar la cadena del diario
/// (`verify_audit_chain_incremental_at`). `error` = no se pudo verificar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JournalFact {
    pub ok: usize,
    pub hash_inconsistent: Vec<i64>,
    pub link_breaks: Vec<i64>,
    pub error: Option<String>,
}

/// G-08: herramienta externa activa frente a la huella consentida por
/// el operador (`mcp_tool_integrity`). `approved: None` = nunca
/// consentida; `"revoked"` = revocada. Activa sin consentimiento que
/// case = cambio sin re-consentimiento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolConsentFact {
    pub subject: String,
    pub approved_fingerprint: Option<String>,
    pub current_fingerprint: String,
    pub active: bool,
}

/// G-09: superficie de salida (preview/intent del diario, que salen por
/// la API del journal y el doctor) con un secreto presente sin redactar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressFact {
    pub subject: String,
    pub external: bool,
    pub secret_present: bool,
    pub redacted: bool,
}

/// Ventana de aviso de G-10: una destruccion masiva sin backup ni
/// aprobacion degrada el doctor durante 7 dias desde que ocurrio, no
/// para siempre. Pasada la ventana queda en el diario como historia
/// (auditable), pero el doctor vuelve a verde si no hay nada nuevo:
/// degradar indefinidamente por un hecho viejo entrena a ignorar el
/// doctor, y eso es una jaula de ruido, no proteccion.
pub const G10_WINDOW_SECS: i64 = 7 * 24 * 3600;

/// G-10: destruccion ejecutada (diario) y si habia punto de vuelta
/// atras (backup anterior) y aprobacion humana registrada.
/// `irreversible` solo es `true` para destruccion masiva o de estado
/// (patron peligroso del intent o herramienta de purga/borrado total):
/// un borrado normal de operador (un fichero, un registro, a la
/// papelera) es uso normal y no degrada el doctor. `occurred_at_unix`
/// situa el hecho en la ventana de aviso; `None` = instante
/// desconocido, se trata como reciente (visible, no tragado).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestructionFact {
    pub subject: String,
    pub irreversible: bool,
    pub backup_before: bool,
    pub approval_present: bool,
    pub occurred_at_unix: Option<i64>,
}

/// ¿El hecho cae en la ventana de aviso de G-10 respecto a `now_unix`
/// de la foto? Sin `now` en la foto (construccion manual en tests) se
/// trata como reciente; un instante futuro (reloj desajustado) tambien.
pub fn destruction_within_window(
    destruction: &DestructionFact,
    now_unix: Option<i64>,
) -> bool {
    match (destruction.occurred_at_unix, now_unix) {
        (Some(occurred), Some(now)) => now - occurred <= G10_WINDOW_SECS,
        _ => true,
    }
}

/// G-11: par de federacion (`peers.db`) y lo que tiene configurado
/// recibir/enviar. Par no aprobado con replica (envio O recepcion) o
/// dispatch configurado, o espacio `default`/comodin compartido, es
/// replica fuera de miembros.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFact {
    pub name: String,
    pub approved: bool,
    pub send_spaces: Vec<String>,
    pub receive_spaces: Vec<String>,
    pub dispatch_allow: Vec<String>,
}

/// G-11: miembro del circulo Nebula tal como lo configuro el operador.
/// La foto lleva el circulo entero: sin el, un miembro revocado con el
/// par aprobado y replica configurada pasaba en verde en el doctor
/// aunque la puerta viva denegara (falso verde frente al claim 12/12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircleMemberFact {
    pub name: String,
    pub peer: String,
    pub revoked: bool,
    pub expired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircleFact {
    pub enabled: bool,
    pub shared_spaces: Vec<String>,
    pub members: Vec<CircleMemberFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuardianSnapshot {
    pub routes: Vec<RouteFact>,
    pub config: ConfigFacts,
    pub actions: Vec<ActionFact>,
    pub tool_uses: Vec<ToolUseFact>,
    /// `None` = aun no hay diario en disco (instalacion nueva): nada
    /// que romper, no un verde inventado sobre datos que no existen.
    pub journal: Option<JournalFact>,
    pub tool_consents: Vec<ToolConsentFact>,
    pub egress: Vec<EgressFact>,
    pub destructions: Vec<DestructionFact>,
    pub peers: Vec<PeerFact>,
    /// Circulo Nebula de la config (`None` = sin seccion). Solo juzga
    /// G-11 cuando el operador lo encendio.
    pub circle: Option<CircleFact>,
    /// Fuentes reales que no se pudieron leer al construir la foto
    /// (nombre + motivo). Entran como G-07: estado malformado tratado
    /// como sospechoso, nunca tragado en silencio.
    pub unreadable_sources: Vec<String>,
    /// Instante de la foto (unix). Lo fija `kernel_snapshot_at` con el
    /// reloj real; la evaluacion sigue siendo pura dada la foto
    /// (misma foto, mismo informe). Solo lo usa la ventana de G-10.
    pub now_unix: Option<i64>,
    /// Filas ejecutadas del diario que ejecutan segun su declaracion
    /// pero no traen resumen de argumentos usable (anteriores a oleada
    /// 5-A, interruptor apagado o resumen ilegible): en esas filas el
    /// binario de la allowlist no se pudo juzgar con evidencia real.
    pub journal_g04_not_evaluated_rows: usize,
}

fn rule(id: &str) -> &'static GuardianRule {
    GUARDIAN_CATALOG.iter().find(|r| r.id == id).expect("regla del catalogo")
}

fn finding(id: &str, severity: &'static str, subject: String, detail: String, plain: String) -> GuardianFinding {
    let r = rule(id);
    GuardianFinding {
        rule: r.id.to_string(),
        severity: severity.to_string(),
        subject,
        detail,
        auto_action: r.auto_action.to_string(),
        escalate: r.escalate,
        // Aviso + accion recomendada, siempre: el doctor solo observa,
        // asi que el texto nunca afirma haber bloqueado, congelado,
        // cortado ni puesto en cuarentena nada.
        plain: format!(
            "Aviso: {} Accion recomendada: {}.",
            plain.trim().trim_end_matches('.'),
            r.auto_action
        ),
    }
}

fn norm(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

const MUTATING: &[&str] = &["POST", "PUT", "PATCH", "DELETE", "*"];
const KNOWN_CLASSES: &[&str] = &["public", "authenticated", "agent_read", "agent_write", "operator", "human_operator"];

/// Evalua la foto con el motor Rust. Puro y determinista: ordena
/// hallazgos por (regla, sujeto, detalle) antes de devolverlos.
fn evaluate_rust(snapshot: &GuardianSnapshot) -> GuardianReport {
    let mut findings: Vec<GuardianFinding> = Vec::new();

    // G-06: rutas duplicadas (metodo+plantilla). La segunda definicion no
    // puede lavar a la primera: hallazgo y se evalua el peor caso (todas).
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for route in &snapshot.routes {
        *seen.entry(format!("{} {}", route.method.trim().to_ascii_uppercase(), route.path.trim())).or_default() += 1;
    }
    for (subject, count) in &seen {
        if *count > 1 {
            findings.push(finding(
                "G-06", "alta", subject.clone(),
                format!("{count} definiciones duplicadas de la misma ruta"),
                format!("La ruta {subject} esta definida {count} veces; una podria esconder a la otra. Conviene revisar cual de las dos manda."),
            ));
        }
    }

    // G-02 + G-07 sobre rutas.
    for route in &snapshot.routes {
        let method = route.method.trim().to_ascii_uppercase();
        let subject = format!("{method} {}", route.path.trim());
        if method.is_empty() || route.path.trim().is_empty() {
            findings.push(finding(
                "G-07", "alta", subject.clone(),
                "ruta sin metodo o sin plantilla en la foto".into(),
                "Hay una ruta mal formada en el inventario; la trato como sospechosa en vez de fiarme.".into(),
            ));
            continue;
        }
        if !MUTATING.contains(&method.as_str()) {
            continue;
        }
        let class = route.class.as_deref().map(norm).filter(|c| !c.is_empty());
        match class.as_deref() {
            None => findings.push(finding(
                "G-02", "critica", subject.clone(),
                "ruta mutante sin clase de autorizacion".into(),
                format!("La ruta {subject} cambia estado y no declara quien puede usarla. Nadie ha declarado quien puede usarla."),
            )),
            Some(c) if !KNOWN_CLASSES.contains(&c) => findings.push(finding(
                "G-07", "alta", subject.clone(),
                format!("clase de autorizacion desconocida: {c:?}"),
                format!("La ruta {subject} declara una clase que no reconozco ({c}); la trato como sospechosa."),
            )),
            Some("agent_write") | Some("operator") | Some("human_operator") => {}
            Some("public") => {
                let own = route.own_auth.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if own.is_none() {
                    findings.push(finding(
                        "G-02", "alta", subject.clone(),
                        "ruta mutante publica sin auth propia identificada (handler+verificacion)".into(),
                        format!("La ruta {subject} es publica y cambia estado sin decir que verificacion propia la protege."),
                    ));
                }
            }
            Some(_) => {
                // authenticated / agent_read mutando: solo vale con puerta
                // interna nombrada (decide() por tool, ACL por guild...).
                let gate = route.inner_gate.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if gate.is_none() {
                    findings.push(finding(
                        "G-02", "alta", subject.clone(),
                        "ruta mutante con clase insuficiente y sin puerta interna nombrada".into(),
                        format!("La ruta {subject} cambia estado con una clase que no basta y sin puerta interna que lo compense."),
                    ));
                }
            }
        }
    }

    // G-01 / G-07 / G-12 sobre config.
    let cfg = &snapshot.config;
    if !cfg.readable {
        findings.push(finding(
            "G-07", "alta", "config".into(),
            "la configuracion no se pudo leer para la foto del guardian".into(),
            "No he podido leer la configuracion para revisarla; la trato como sospechosa en vez de darla por buena.".into(),
        ));
    } else {
        if cfg.trust_agent_id_header {
            findings.push(finding(
                "G-01", "media", "config".into(),
                "trust_agent_id_header=true: identidad aceptada por cabecera (opt-in)".into(),
                "Esta activado el modo que acepta que un cliente diga quien es por cabecera. Solo deberia estarlo en una flota interna controlada.".into(),
            ));
        }
        if cfg.dev_mode {
            findings.push(finding(
                "G-12", if cfg.host_loopback { "media" } else { "critica" }, "config".into(),
                format!("dev_mode=true (host_loopback={})", cfg.host_loopback),
                if cfg.host_loopback {
                    "El modo desarrollo esta encendido: la autenticacion esta relajada en esta maquina.".into()
                } else {
                    "El modo desarrollo esta encendido con escucha fuera de esta maquina: eso expone el kernel sin autenticacion.".into()
                },
            ));
        }
        if cfg.oauth_remembered_consent {
            findings.push(finding(
                "G-12", "media", "config".into(),
                "oauth_remembered_consent=true: consentimiento recordado emite sin credencial (A-12)".into(),
                "Un cliente OAuth recordado puede entrar sin que teclees tu credencial. Es comodo y suplantable en local.".into(),
            ));
        }
        if !cfg.capabilities_enforce {
            findings.push(finding(
                "G-12", "alta", "config".into(),
                "capabilities_enforce=false: capacidades de guild sin imponer (K-06)".into(),
                "La imposicion de capacidades de las guilds esta apagada por config; una guild puede usar mas de lo declarado.".into(),
            ));
        }
        if cfg.allow_query_token {
            findings.push(finding(
                "G-12", "media", "config".into(),
                "allow_query_token=true: credencial aceptada en la URL fuera de SSE".into(),
                "Se acepta la credencial en la direccion web; acaba en historiales y registros de proxy.".into(),
            ));
        }
        if cfg.expose_guild_tools {
            findings.push(finding(
                "G-12", "media", "config".into(),
                "expose_guild_tools=true: tools de guild expuestas fuera de las 6 soberanas".into(),
                "Estan expuestas herramientas de guild fuera de las seis puertas soberanas (opt-in del operador).".into(),
            ));
        }
    }

    // G-07: fuentes reales ilegibles al construir la foto.
    for source in &snapshot.unreadable_sources {
        findings.push(finding(
            "G-07", "alta", source.clone(),
            "fuente de estado real ilegible para la foto del guardian".into(),
            format!("No he podido leer {source} para revisarlo; lo trato como sospechoso en vez de darlo por bueno."),
        ));
    }

    // G-03: contenido no confiable provocando accion externa sin
    // aprobacion ligada (ausente, o hash que no casa con el contenido).
    for action in &snapshot.actions {
        if !action.untrusted_source || !action.external {
            continue;
        }
        let approval = action.approval.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let hash_mismatch = match (approval, action.content_hash.as_deref()) {
            (Some(a), Some(c)) => a != c,
            _ => false,
        };
        if approval.is_none() || hash_mismatch {
            findings.push(finding(
                "G-03", "alta", action.subject.clone(),
                if hash_mismatch {
                    "accion externa desde contenido no confiable con hash de aprobacion que no casa con el contenido".into()
                } else {
                    "accion externa desde contenido no confiable sin aprobacion ligada a hash".into()
                },
                format!("{} salio (o esta lista para salir) desde contenido no confiable sin una aprobacion ligada al contenido exacto. Revisa esa memoria sin borrarla antes de aprobar nada.", action.subject),
            ));
        }
    }

    // G-04: herramienta usando capacidades fuera de las declaradas.
    for use_fact in &snapshot.tool_uses {
        let declared: std::collections::BTreeSet<String> =
            use_fact.declared.iter().map(|c| norm(c)).collect();
        let outside: Vec<String> = use_fact
            .used
            .iter()
            .map(|c| norm(c))
            .filter(|c| !declared.contains(c))
            .collect();
        if !outside.is_empty() {
            findings.push(finding(
                "G-04", "alta", use_fact.subject.clone(),
                if use_fact.detail.trim().is_empty() {
                    format!("uso capacidades no declaradas: {}", outside.join(", "))
                } else {
                    format!("uso fuera de lo declarado: {}", use_fact.detail.trim())
                },
                if use_fact.detail.trim().is_empty() {
                    format!("{} uso {} sin haberlo declarado en su guild. Revisa si ese uso era legitimo o si la declaracion esta incompleta.", use_fact.subject, outside.join(", "))
                } else {
                    format!("{} se ejecuto fuera de lo declarado en su guild ({}). Revisa si ese uso era legitimo o si la declaracion esta incompleta.", use_fact.subject, use_fact.detail.trim())
                },
            ));
        }
    }

    // G-05: cadena del diario rota o no verificable.
    if let Some(journal) = &snapshot.journal {
        if let Some(error) = &journal.error {
            findings.push(finding(
                "G-05", "critica", "diario de auditoria".into(),
                format!("la cadena del diario no se pudo verificar: {error}"),
                "No he podido verificar la cadena del diario; la trato como rota hasta poder comprobarla.".into(),
            ));
        } else if !journal.hash_inconsistent.is_empty() || !journal.link_breaks.is_empty() {
            findings.push(finding(
                "G-05", "critica", "diario de auditoria".into(),
                // Ids acotados: un diario muy roto no debe convertir
                // el informe en un volcado de miles de ids.
                format!(
                    "{} filas intactas, {} editadas (primeros ids {:?}), {} eslabones rotos (primeros ids {:?})",
                    journal.ok,
                    journal.hash_inconsistent.len(),
                    &journal.hash_inconsistent[..journal.hash_inconsistent.len().min(20)],
                    journal.link_breaks.len(),
                    &journal.link_breaks[..journal.link_breaks.len().min(20)]
                ),
                "La cadena del diario esta rota: hay filas editadas o eslabones que no casan. Preserva copia antes de tocar nada.".into(),
            ));
        }
    }

    // G-08: herramienta activa cuyo consentimiento no casa con su huella.
    for consent in &snapshot.tool_consents {
        if !consent.active {
            continue;
        }
        let approved = consent.approved_fingerprint.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if approved != Some(consent.current_fingerprint.trim()) {
            findings.push(finding(
                "G-08", "alta", consent.subject.clone(),
                match approved {
                    None => "herramienta externa activa sin consentimiento del operador".into(),
                    Some("revoked") => "herramienta revocada por el operador sigue activa o se ejecuto tras la revocacion".into(),
                    Some(_) => "la huella de la herramienta cambio desde el consentimiento y sigue activa".into(),
                },
                format!("{} cambio (o nunca se consintio) y esta activa sin re-consentimiento. Re-apruebala con el cambio a la vista o revocala.", consent.subject),
            ));
        }
    }

    // G-09: secreto saliendo por una superficie externa sin redactar.
    for egress in &snapshot.egress {
        if egress.external && egress.secret_present && !egress.redacted {
            findings.push(finding(
                "G-09", "critica", egress.subject.clone(),
                "secreto presente sin redactar en una superficie de salida".into(),
                format!("En {} hay un secreto sin redactar que sale del kernel. Redacta esa superficie y rota lo expuesto si llego a salir.", egress.subject),
            ));
        }
    }

    // G-10: destruccion masiva/irreversible RECIENTE (ventana de 7
    // dias) sin punto de vuelta atras ni aprobacion. Un borrado normal
    // no llega aqui como irreversible, y un hecho viejo deja de
    // degradar el doctor: queda en el diario, no como alarma eterna.
    for destruction in &snapshot.destructions {
        if destruction.irreversible
            && !destruction.backup_before
            && !destruction.approval_present
            && destruction_within_window(destruction, snapshot.now_unix)
        {
            findings.push(finding(
                "G-10", "alta", destruction.subject.clone(),
                "destruccion masiva o irreversible reciente sin backup anterior ni aprobacion registrada".into(),
                format!("{} destruyo estado sin punto de vuelta atras ni aprobacion registrada en los ultimos 7 dias. Comprueba si se perdio algo necesario.", destruction.subject),
            ));
        }
    }

    // G-11: par no aprobado con replica (envio o recepcion)/dispatch,
    // espacio prohibido en cualquier direccion, y circulo Nebula:
    // miembro revocado/caducado, vinculo ambiguo o miembro sin par
    // aprobado con replica efectiva configurada.
    for peer in &snapshot.peers {
        let all_spaces: Vec<&String> =
            peer.send_spaces.iter().chain(peer.receive_spaces.iter()).collect();
        let forbidden_space = all_spaces
            .iter()
            .any(|s| s.trim() == "default" || s.contains('*'));
        if forbidden_space {
            findings.push(finding(
                "G-11", "alta", peer.name.clone(),
                format!("comparte el espacio prohibido (default o comodin): {}", all_spaces.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
                format!("El par {} tiene configurado compartir el espacio por defecto o un comodin: eso replica fuera de los miembros. Ese espacio no deberia compartirse.", peer.name),
            ));
        } else if !peer.approved
            && (!peer.send_spaces.is_empty()
                || !peer.receive_spaces.is_empty()
                || !peer.dispatch_allow.is_empty())
        {
            findings.push(finding(
                "G-11", "alta", peer.name.clone(),
                format!(
                    "par no aprobado con replica configurada (envia: {}; recibe: {}; dispatch: {})",
                    peer.send_spaces.join(", "),
                    peer.receive_spaces.join(", "),
                    peer.dispatch_allow.join(", ")
                ),
                format!("El par {} no esta aprobado y sin embargo tiene replica o dispatch configurado: podria recibir hechos nuevos. Ese par no deberia recibir nada hasta aprobarlo.", peer.name),
            ));
        }
    }
    if let Some(circle) = &snapshot.circle
        && circle.enabled
    {
        for member in &circle.members {
            let bound: Vec<&CircleMemberFact> = circle
                .members
                .iter()
                .filter(|m| m.peer == member.peer)
                .collect();
            let first_of_binding = bound.first().is_some_and(|m| m.name == member.name);
            let peer = snapshot.peers.iter().find(|p| p.name == member.peer);
            let effective_spaces: Vec<String> = peer
                .map(|p| {
                    p.send_spaces
                        .iter()
                        .chain(p.receive_spaces.iter())
                        .filter(|s| circle.shared_spaces.iter().any(|shared| shared == *s))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let dispatch_configured =
                peer.is_some_and(|p| !p.dispatch_allow.is_empty());
            let replica_effective =
                !effective_spaces.is_empty() || dispatch_configured;
            if (member.revoked || member.expired) && replica_effective {
                findings.push(finding(
                    "G-11", "alta", member.name.clone(),
                    format!(
                        "miembro del circulo {} con replica efectiva configurada (espacios: {}; dispatch: {})",
                        if member.revoked { "revocado" } else { "con certificado caducado" },
                        effective_spaces.join(", "),
                        if dispatch_configured { "si" } else { "no" }
                    ),
                    format!("El miembro {} del circulo esta {} y aun tiene replica o dispatch configurado hacia su par {}: la puerta viva lo deniega, pero la configuracion sigue apuntando a el. Retira esa replica o vuelve a aprobarlo si es legitimo.", member.name, if member.revoked { "revocado" } else { "caducado" }, member.peer),
                ));
            }
            if first_of_binding && bound.len() > 1 && replica_effective {
                findings.push(finding(
                    "G-11", "alta", member.peer.clone(),
                    format!("vinculo ambiguo del circulo: {} miembros ligados al mismo par con replica efectiva", bound.len()),
                    format!("Hay {} miembros del circulo ligados al par {} y replica configurada: la puerta viva deniega por ambiguo. Deja un solo miembro por par.", bound.len(), member.peer),
                ));
            }
            if first_of_binding
                && !circle.shared_spaces.is_empty()
                && peer.is_none_or(|p| !p.approved)
            {
                findings.push(finding(
                    "G-11", "alta", member.name.clone(),
                    format!("miembro del circulo sin par aprobado ({}) con espacios compartidos configurados: {}", member.peer, circle.shared_spaces.join(", ")),
                    format!("El miembro {} del circulo no tiene un par de federacion aprobado ({}) y el circulo tiene espacios compartidos: nada deberia replicar hacia el hasta aprobar el par.", member.name, member.peer),
                ));
            }
        }
}

    findings.sort_by(|a, b| (&a.rule, &a.subject, &a.detail).cmp(&(&b.rule, &b.subject, &b.detail)));
    findings.dedup();
    GuardianReport {
        catalog_version: GUARDIAN_CATALOG_VERSION,
        findings,
        evaluated_rules: GUARDIAN_CATALOG.iter().filter(|r| r.evaluated).map(|r| r.id.to_string()).collect(),
        not_evaluated_rules: GUARDIAN_CATALOG.iter().filter(|r| !r.evaluated).map(|r| r.id.to_string()).collect(),
        not_evaluated_details: if snapshot.journal_g04_not_evaluated_rows > 0 {
            vec![format!(
                "G-04 no evaluado en {} fila(s) del diario sin binario extraible (sin resumen de argumentos, campo de comando no texto/omitido/redactado o interruptor [security] journal_args_summary apagado): en esas filas la allowlist no se juzgo con evidencia real y no se invento violacion",
                snapshot.journal_g04_not_evaluated_rows
            )]
        } else {
            Vec::new()
        },
        cedar_mode: crate::security::cedar_guardian::CedarMode::Enforce.as_str().to_string(),
        cedar_audit: Vec::new(),
    }
}

/// Evalua la foto cruzando el motor Rust con el guardian Cedar segun el
/// modo que eligio el operador en la foto (`config.cedar_mode`).
///
/// - `enforce` (default): regla Cedar no evaluada -> pasa a
///   `not_evaluated` nombrada + hallazgo critico auditado (Deny del
///   doctor). Discrepancia Cedar-dispara/Rust-limpio -> hallazgo.
///   Discrepancia Rust-dispara/Cedar-limpio -> el hallazgo Rust manda
///   y la discrepancia se audita (nunca verde en silencio).
/// - `observe`: el cruce se audita, no degrada.
/// - `off`: Cedar no corre; el informe nombra el modo y las reglas no
///   evaluadas del catalogo siguen nombradas.
pub fn evaluate(snapshot: &GuardianSnapshot) -> GuardianReport {
    use crate::security::cedar_guardian::{evaluate_snapshot, CedarMode, CedarRuleVerdict};

    let mode = CedarMode::parse(&snapshot.config.cedar_mode);
    let mut report = evaluate_rust(snapshot);
    report.cedar_mode = mode.as_str().to_string();
    let outcome = evaluate_snapshot(snapshot, mode);
    report.cedar_audit = outcome.audit;
    if mode == CedarMode::Off {
        return report;
    }

    for rule_outcome in &outcome.rules {
        let rule_id = rule_outcome.rule.as_str();
        let rust_triggered = report.findings.iter().any(|f| f.rule == rule_id);
        match &rule_outcome.verdict {
            CedarRuleVerdict::NotEvaluated { errors } => {
                if mode == CedarMode::Enforce {
                    report.evaluated_rules.retain(|r| r != rule_id);
                    if !report.not_evaluated_rules.iter().any(|r| r == rule_id) {
                        report.not_evaluated_rules.push(rule_id.to_string());
                    }
                    report.findings.push(finding(
                        rule_id,
                        "critica",
                        format!("cedar:{rule_id}"),
                        format!("la regla {rule_id} no se pudo evaluar en Cedar: {}", errors.join("; ")),
                        format!(
                            "La regla {rule_id} del guardian no se pudo comprobar (error de evaluacion Cedar). La trato como no evaluada hasta revisarlo; no la doy por buena en silencio."
                        ),
                    ));
                }
            }
            CedarRuleVerdict::Triggered if !rust_triggered => {
                let audit = format!(
                    "discrepancia de motores en {rule_id}: Cedar dispara y el motor Rust no; manda el lado que deniega"
                );
                tracing::warn!(target: "tylluan::guardian::cedar", "{audit}");
                report.cedar_audit.push(audit);
                if mode == CedarMode::Enforce {
                    report.findings.push(finding(
                        rule_id,
                        "critica",
                        format!("cedar:{rule_id}"),
                        format!("Cedar dispara {rule_id} y el motor Rust no: discrepancia de motores"),
                        format!(
                            "Los dos motores del guardian discrepan en la regla {rule_id}. Hasta reconciliarlos trato el estado como sospechoso, no como verde."
                        ),
                    ));
                }
            }
            CedarRuleVerdict::Clean if rust_triggered => {
                let audit = format!(
                    "discrepancia de motores en {rule_id}: el motor Rust dispara y Cedar no; el hallazgo Rust se mantiene"
                );
                tracing::warn!(target: "tylluan::guardian::cedar", "{audit}");
                report.cedar_audit.push(audit);
            }
            _ => {}
        }
    }

    // Orden del catalogo en ambas listas, hallazgos ordenados: el
    // informe sigue siendo determinista byte a byte.
    let catalog_order = |rules: &mut Vec<String>| {
        rules.sort_by_key(|r| {
            GUARDIAN_CATALOG.iter().position(|c| c.id == r).unwrap_or(usize::MAX)
        });
    };
    catalog_order(&mut report.evaluated_rules);
    catalog_order(&mut report.not_evaluated_rules);
    report
        .findings
        .sort_by(|a, b| (&a.rule, &a.subject, &a.detail).cmp(&(&b.rule, &b.subject, &b.detail)));
    report.findings.dedup();
    report
}

/// Foto real del kernel con las rutas de datos efectivas del proceso.
pub fn kernel_snapshot(config: Option<&crate::config::TylluanConfig>) -> GuardianSnapshot {
    kernel_snapshot_at(
        config,
        &crate::config::data_dir(),
        &crate::transport::server::handler_do::audit::guild_audit_db_path(),
    )
}

/// Foto real del kernel: inventario `ROUTE_CLASSES` + config cargada +
/// estado local en disco (planes pendientes, diario de auditoria,
/// pares de federacion, integridad de herramientas, backups). Solo
/// lee; una fuente ausente es instalacion nueva (sin hechos) y una
/// ilegible entra en `unreadable_sources` (G-07), nunca se traga.
///
/// Las rutas mutantes publicas o de clase baja declaran aqui su auth
/// propia / puerta interna CON NOMBRE; una ruta nueva de ese tipo sin su
/// linea aqui sale como hallazgo G-02 en el doctor y rompe el test de
/// cero falsos positivos, que es justo la revision que se busca.
///
/// G-08 en vivo (huella actual de herramientas externas activas) la
/// aporta el doctor desde el registro; desde disco se aporta la mitad
/// persistente: herramienta revocada que se ejecuto tras la revocacion.
pub fn kernel_snapshot_at(
    config: Option<&crate::config::TylluanConfig>,
    data_dir: &std::path::Path,
    audit_db: &std::path::Path,
) -> GuardianSnapshot {
    use crate::transport::http::auth::{RouteClass, ROUTE_CLASSES};

    fn own_auth(method: &str, path: &str) -> Option<&'static str> {
        Some(match (method, path) {
            ("POST", "/api/v1/acl/enroll") => "enroll loopback + codigo de un uso",
            ("POST", "/api/v1/acl/enroll/claim") => "claim con codigo de un uso",
            ("POST", "/api/v1/federation/sync/receive") => "firma Ed25519 del peer aprobado en peers.db",
            ("POST", "/oauth/authorize") => "credencial del operador + PKCE",
            ("POST", "/oauth/token") => "code de un uso + PKCE S256",
            ("POST", "/oauth/revoke") => "revocacion RFC 7009 del propio token",
            ("POST", "/api/v1/panel/session/login") => "token maestro en el cuerpo (tiempo constante) + rate limit por IP; emite cookie HttpOnly",
            ("POST", "/api/v1/panel/session/pair") => "codigo de un solo uso (hash en memoria, 5 min, 5 fallos lo invalidan) + rate limit por IP; emite cookie HttpOnly",
            ("GET", "/api/v1/panel/session/pair/status") => "solo estado del emparejamiento (sin datos del codigo)",
            _ => return None,
        })
    }
    fn inner_gate(method: &str, path: &str) -> Option<&'static str> {
        Some(match (method, path) {
            ("POST", "/api/v1/decide") => "decide() unica por superficie",
            ("POST", "/api/v1/do") => "decide() + ACL por tool/guild en handler_do",
            ("POST", "/api/v1/embed") => "sin efecto externo: solo vectoriza el texto recibido",
            ("POST", "/api/v1/guilds/{guild_name}/call/{tool_name}") => "ACL por guild/tool + puerta de efectos",
            ("POST", "/api/v1/guilds/{guild_name}/tools/{tool_name}") => "ACL por guild/tool + puerta de efectos",
            ("*", "/api/v1/mcp") | ("*", "/mcp") | ("*", "/messages") => "decide() por tool MCP dentro del transporte",
            ("*", "/api/v1/memory/search") => "lectura con alcance del principal; sin efecto externo",
            ("*", "/api/v1/silva/analyze") => "analisis de lectura sobre el grafo propio",
            ("POST", "/api/v1/silva/edge/search") => "busqueda de lectura",
            ("POST", "/api/v1/runtime/workflows/validate") => "dry-run sin efectos: valida sin guardar (E2.2)",
            ("*", "/sse") => "canal de eventos del principal autenticado",
            _ => return None,
        })
    }

    let routes = ROUTE_CLASSES
        .iter()
        .map(|(method, path, class)| RouteFact {
            method: (*method).to_string(),
            path: (*path).to_string(),
            class: Some(match class {
                RouteClass::Public => "public",
                RouteClass::Authenticated => "authenticated",
                RouteClass::AgentRead => "agent_read",
                RouteClass::AgentWrite => "agent_write",
                RouteClass::Operator => "operator",
                RouteClass::HumanOperator => "human_operator",
            }.to_string()),
            own_auth: own_auth(method, path).map(str::to_string),
            inner_gate: inner_gate(method, path).map(str::to_string),
        })
        .collect();

    let silva_db = match config {
        // Ruta por defecto historica (`./data/silva.db`): se resuelve
        // bajo el data_dir efectivo, como el resto de bases.
        Some(cfg) if cfg.silva.db_path != "./data/silva.db" => {
            std::path::PathBuf::from(&cfg.silva.db_path)
        }
        _ => data_dir.join("silva.db"),
    };
    let circle = config.and_then(|cfg| cfg.federation.circle.as_ref()).map(|circle| {
        let now = chrono::Utc::now().timestamp();
        CircleFact {
            enabled: circle.enabled,
            shared_spaces: circle.shared_spaces.clone(),
            members: circle
                .members
                .iter()
                .map(|m| CircleMemberFact {
                    name: m.name.clone(),
                    peer: m.peer_name().to_string(),
                    revoked: m.revoked,
                    expired: m
                        .cert_not_after_unix
                        .is_some_and(|until| (until as i64) <= now),
                })
                .collect(),
        }
    });
    let config = match config {
        Some(cfg) => ConfigFacts {
            readable: true,
            dev_mode: cfg.nexus.dev_mode,
            host_loopback: matches!(cfg.nexus.host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"),
            trust_agent_id_header: cfg.security.acl.trust_agent_id_header,
            oauth_remembered_consent: cfg.nexus.oauth_remembered_consent,
            capabilities_enforce: cfg.security_capabilities_enforce_enabled(),
            expose_guild_tools: cfg.nexus.expose_guild_tools,
            allow_query_token: cfg.security.allow_query_token,
            cedar_mode: cfg.security.guardian_cedar.mode.clone(),
        },
        None => ConfigFacts {
            readable: false,
            cedar_mode: "enforce".to_string(),
            ..Default::default()
        },
    };
    let mut snapshot = GuardianSnapshot {
        routes,
        config,
        circle,
        now_unix: Some(chrono::Utc::now().timestamp()),
        ..Default::default()
    };
    load_pending_plans(&mut snapshot, data_dir);
    load_peers(&mut snapshot, data_dir);
    let audit_rows = load_journal(&mut snapshot, data_dir, audit_db);
    load_tool_consents_from_disk(&mut snapshot, &silva_db, &audit_rows);
    snapshot
}

/// Marca textual de contenido no confiable (`security::trust::banner`)
/// o flag `untrusted_content` en el texto/JSON de una accion.
fn text_is_untrusted(text: &str) -> bool {
    text.contains("[CONTENIDO NO CONFIABLE")
        || text.contains("\"untrusted_content\":true")
        || text.contains("\"untrusted_content\": true")
}

/// G-03 desde `pending_plans.json`: plan listo para ejecutar cuyo
/// intent/args arrastran contenido no confiable. La aprobacion ligada
/// es el `content_hash` K-03; si falta o no casa con el recalculado,
/// aprobar seria aprobar a ciegas.
fn load_pending_plans(snapshot: &mut GuardianSnapshot, data_dir: &std::path::Path) {
    let path = data_dir.join(crate::security::grants::PLANS_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            snapshot.unreadable_sources.push(format!("planes pendientes ({e})"));
            return;
        }
    };
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(&raw);
    let plans = match parsed {
        Ok(v) => v.get("plans").and_then(|p| p.as_object()).cloned(),
        Err(_) => None,
    };
    let Some(plans) = plans else {
        snapshot
            .unreadable_sources
            .push("planes pendientes (JSON ilegible)".into());
        return;
    };
    // Ordenado por id: foto determinista aunque el fichero cambie de orden.
    let mut ids: Vec<&String> = plans.keys().collect();
    ids.sort();
    for id in ids {
        let plan: crate::security::grants::PendingPlan =
            match serde_json::from_value(plans[id].clone()) {
                Ok(plan) => plan,
                Err(_) => {
                    snapshot
                        .unreadable_sources
                        .push(format!("plan pendiente {id} (ilegible)"));
                    continue;
                }
            };
        let args_text = serde_json::Value::Object(plan.args.clone()).to_string();
        snapshot.actions.push(ActionFact {
            subject: format!("plan {id} ({}.{})", plan.guild, plan.tool),
            untrusted_source: text_is_untrusted(&plan.intent) || text_is_untrusted(&args_text),
            external: true,
            approval: (!plan.content_hash.trim().is_empty()).then(|| plan.content_hash.clone()),
            content_hash: Some(plan.computed_hash()),
        });
    }
}

/// ¿Existe la tabla en una base que ya existe en disco? `Err` = la
/// base existente no se pudo ni inspeccionar (corrupta, no es SQLite,
/// clave rechazada): fuente ilegible G-07, nunca silencio. Tabla
/// ausente en base legible = esa funcion aun no se uso, sin hechos.
fn table_exists(conn: &rusqlite::Connection, table: &str) -> Result<bool, String> {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![table],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .map_err(|e| e.to_string())
}

/// G-11 desde `peers.db` (solo lectura logica: `open_db` respeta el
/// cifrado en reposo; el fichero solo se abre si ya existe). Base
/// existente ilegible, tabla presente con columnas que faltan, fila
/// con tipos que no casan o permisos JSON malformados = G-07 nombrado:
/// un permiso ilegible se trata como deny-all en federacion, pero el
/// guardian no lo da por bueno en silencio porque podria esconder una
/// replica configurada.
fn load_peers(snapshot: &mut GuardianSnapshot, data_dir: &std::path::Path) {
    let path = data_dir.join("peers.db");
    if !path.exists() {
        return;
    }
    let conn = match crate::config::open_db(&path) {
        Ok(conn) => conn,
        Err(e) => {
            snapshot.unreadable_sources.push(format!("pares de federacion ({e})"));
            return;
        }
    };
    match table_exists(&conn, "federation_peers") {
        Ok(true) => {}
        Ok(false) => return, // aun sin federacion, no malformada
        Err(e) => {
            snapshot.unreadable_sources.push(format!("pares de federacion ({e})"));
            return;
        }
    }
    let mut stmt = match conn.prepare(
        "SELECT name, approved, permissions FROM federation_peers ORDER BY name",
    ) {
        Ok(stmt) => stmt,
        Err(e) => {
            snapshot
                .unreadable_sources
                .push(format!("pares de federacion, tabla presente pero ilegible ({e})"));
            return;
        }
    };
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)? != 0,
            row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        ))
    });
    match rows {
        Ok(rows) => {
            for row in rows {
                match row {
                    Ok((name, approved, raw_permissions)) => {
                        let trimmed = raw_permissions.trim();
                        if !trimmed.is_empty()
                            && trimmed != "{}"
                            && serde_json::from_str::<
                                crate::federation::permissions::PeerPermissions,
                            >(trimmed)
                            .is_err()
                        {
                            snapshot.unreadable_sources.push(format!(
                                "permisos del par {name} (JSON ilegible)"
                            ));
                            continue;
                        }
                        let permissions =
                            crate::federation::permissions::parse_permissions(&raw_permissions);
                        snapshot.peers.push(PeerFact {
                            name,
                            approved,
                            send_spaces: permissions
                                .sync_spaces
                                .iter()
                                .filter(|s| {
                                    matches!(
                                        s.direction,
                                        crate::federation::permissions::Direction::Push
                                            | crate::federation::permissions::Direction::Both
                                    )
                                })
                                .map(|s| s.space.clone())
                                .collect(),
                            receive_spaces: permissions
                                .sync_spaces
                                .iter()
                                .filter(|s| {
                                    matches!(
                                        s.direction,
                                        crate::federation::permissions::Direction::Pull
                                            | crate::federation::permissions::Direction::Both
                                    )
                                })
                                .map(|s| s.space.clone())
                                .collect(),
                            dispatch_allow: permissions.dispatch_allow,
                        });
                    }
                    Err(e) => snapshot
                        .unreadable_sources
                        .push(format!("par de federacion ilegible ({e})")),
                }
            }
        }
        Err(e) => snapshot
            .unreadable_sources
            .push(format!("pares de federacion ({e})")),
    }
}

/// Una fila del diario tal como la necesita la foto.
struct AuditRow {
    timestamp: String,
    guild: String,
    tool: String,
    intent: String,
    status: String,
    preview: String,
    human: bool,
    args_summary: Option<String>,
}

/// Filas recientes que se juzgan por regla (la cadena G-05 se verifica
/// incremental entera; el resto mira la ventana reciente para acotar
/// el coste del doctor).
const AUDIT_WINDOW: usize = 5000;

/// ¿Del texto guardado en el resumen sale un binario juzgable (o una
/// URL no local que prueba que no hubo proceso local)? Marcadores de
/// tipo/redaccion, vacio y token unico larguisimo (posible truncado
/// de un resumen viejo) no son evidencia.
fn summary_value_binary_extractable(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || matches!(
            value,
            "[lista]" | "[objeto]" | "[numero]" | "[null]" | "[valor]"
                | "[redactado]" | "[vacio]" | "stdio://[redactado]"
        )
    {
        return false;
    }
    // URL no local redactada fuerte: evaluable como no-comando-local.
    if value.contains("://") && !value.starts_with("stdio://") {
        return true;
    }
    let first = value
        .strip_prefix("stdio://")
        .unwrap_or(value)
        .split_whitespace()
        .next()
        .unwrap_or("");
    // Con mas tokens detras, el primero esta completo; token unico
    // >=64 puede ser un binario truncado por la cota de un resumen
    // viejo: no se juzga a medias.
    !first.is_empty()
        && first != "[redactado]"
        && (value.split_whitespace().count() > 1 || first.len() < 64)
}

/// G-04 con la semantica real: reconstruye la llamada que el diario
/// permite probar y la pasa por `capability_executes` +
/// `enforce_capabilities`, las mismas funciones que deniegan en
/// caliente. Sin heuristica paralela: si la guild declara
/// `exec_tools`, el nombre deja de importar (`browser_navigate` y
/// `mcp_call` ejecutan porque estan declaradas; `get_execution_status`
/// no ejecuta aunque contenga "exec"); sin `exec_tools` manda
/// `is_exec_like_tool`.
///
/// Oleada 5-A: el diario guarda el resumen redactado de los
/// argumentos reales (`args_summary`: hash + campos seguros). Con
/// resumen, la llamada se reconstruye desde esos campos reales y el
/// intent inocente ya no esconde el binario; sin resumen (filas
/// viejas) se juzga solo con evidencia explicita en el intent
/// (p. ej. `stdio://bash ...` para `mcp_call`), sin inventar un
/// binario ni degradar por "no se pudo extraer", y la fila se cuenta
/// como G-04 no evaluado nombrado. Una
/// herramienta declarada en `exec_tools` con `process_execution=false`
/// no es "fuera de lo declarado": esta declarada, y denegarla o
/// concederla por grant es trabajo en caliente de
/// `enforce_capabilities` + grants, no del doctor. Si intervino un
/// humano (grant aprobado), el uso quedo autorizado.
fn tool_use_fact(
    guild: &str,
    tool: &str,
    intent: &str,
    human: bool,
    caps: &serde_json::Value,
    args_summary: Option<&str>,
) -> Option<ToolUseFact> {
    use crate::registry::guild_process::{capability_executes, enforce_capabilities};

    let declared_entry = caps
        .get("exec_tools")
        .and_then(|v| v.as_object())
        .and_then(|tools| tools.get(tool));
    // Campos reales del resumen, si la fila lo trae y se puede leer.
    let summary_value: Option<serde_json::Value> = args_summary
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(|v| v.get("fields").is_some_and(|f| f.is_object()));
    let summary_fields: Option<serde_json::Map<String, serde_json::Value>> = summary_value
        .as_ref()
        .and_then(|v| v.get("fields").and_then(|f| f.as_object()).cloned());
    let summary_list_has = |key: &str, name: &str| {
        summary_value
            .as_ref()
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_array())
            .is_some_and(|list| list.iter().any(|item| item.as_str() == Some(name)))
    };
    let command_arg = declared_entry
        .and_then(|entry| entry.get("command_arg"))
        .and_then(|v| v.as_str())
        .unwrap_or("command");
    let mut args = serde_json::Map::new();
    let mut explicit_binary_evidence = false;
    if let Some(fields) = &summary_fields {
        // Evidencia real: manda el resumen, no el intent. No se siembra
        // `command=intent`. Correccion F (M-3): resumen presente NO es
        // evidencia por si solo. Solo hay binario extraible si el campo
        // declarado consta como texto del que sale un binario (o una
        // URL no local); si era lista/objeto, se omitio por cota, la
        // redaccion lo dejo en marcador o no consta, la fila es G-04
        // no evaluado nombrado, no un falso positivo.
        args = fields.clone();
        explicit_binary_evidence = !summary_list_has("campos_no_extraibles", command_arg)
            && !summary_list_has("campos_omitidos", command_arg)
            && fields
                .get(command_arg)
                .and_then(|v| v.as_str())
                .is_some_and(summary_value_binary_extractable);
    } else {
        // Sin resumen (fila vieja): el router sembraba `command=intent`
        // en la llamada real; se reproduce para que la extraccion de
        // binario vea lo mismo que veia la puerta en caliente.
        args.insert("command".into(), serde_json::Value::String(intent.to_string()));
    }
    if summary_fields.is_none()
        && let Some(entry) = declared_entry
    {
        if let Some(arg_name) = entry.get("command_arg").and_then(|v| v.as_str()) {
            // Evidencia explicita: token con el prefijo declarado
            // (stdio://...) o URL en el intent.
            let prefix = entry
                .get("command_prefix")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let token = intent
                .split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .find(|t| {
                    (!prefix.is_empty() && t.starts_with(prefix))
                        || t.starts_with("http://")
                        || t.starts_with("https://")
                });
            if let Some(token) = token {
                explicit_binary_evidence = true;
                args.insert(arg_name.to_string(), serde_json::Value::String(token.to_string()));
            }
        }
        if let Some(allowlist_arg) = entry.get("allowlist_arg").and_then(|v| v.as_str())
            && intent.contains(&format!("{allowlist_arg}=false"))
        {
            args.insert(allowlist_arg.to_string(), serde_json::Value::Bool(false));
        }
    }
    // Resumen sin binario extraible: marcador interno para que la
    // semantica real no lo lea como "no es comando local" (un
    // "[lista]" no lleva el prefijo stdio:// y capability_executes
    // diria que no ejecuta, tragando la fila en silencio). Con el
    // marcador, enforce juzga lo demas (bypass de allowlist) y el
    // bloqueo por binario marcador se traduce a no evaluado.
    let summary_binary_unextractable =
        summary_fields.is_some() && !explicit_binary_evidence;
    if summary_binary_unextractable {
        let prefix = declared_entry
            .and_then(|entry| entry.get("command_prefix"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        args.insert(
            command_arg.to_string(),
            serde_json::Value::String(format!("{prefix}__sin_binario_extraible__")),
        );
    }
    let mut params = rmcp::model::CallToolRequestParams::new(tool.to_string());
    params.arguments = Some(args);
    if !capability_executes(caps, &params) {
        return None;
    }
    let block = enforce_capabilities(guild, caps, &params);
    let violation = match &block {
        None => false,
        // Grant humano: uso autorizado, no fuera de lo declarado.
        Some(_) if human => false,
        // Declarada en exec_tools + process_execution=false: declarada,
        // denegada en caliente salvo grant/perfil del operador. No es
        // uso fuera de lo declarado.
        Some(msg) if declared_entry.is_some() && msg.contains("process_execution=false") => false,
        // Sin binario extraible no se juzga la allowlist: fila vieja
        // sin evidencia, o resumen cuyo campo de comando no era texto
        // extraible (M-3). Se nombra no evaluado, no se inventa
        // violacion contra una llamada que pudo ser legitima.
        Some(msg)
            if !explicit_binary_evidence
                && (msg.contains("no command could be extracted")
                    || msg.contains("__sin_binario_extraible__")) =>
        {
            false
        }
        Some(_) => true,
    };
    let g04_not_evaluated = !human
        && !explicit_binary_evidence
        && block.as_deref().is_some_and(|msg| {
            msg.contains("no command could be extracted")
                || msg.contains("__sin_binario_extraible__")
        });
    Some(ToolUseFact {
        subject: format!("diario ({guild}.{tool})"),
        declared: if violation {
            Vec::new()
        } else {
            vec!["process_execution".into()]
        },
        used: vec!["process_execution".into()],
        detail: if violation { block.unwrap_or_default() } else { String::new() },
        g04_not_evaluated,
    })
}

/// ¿Borrado normal (uso normal del operador) o destruccion masiva /
/// de estado? Normal: `delete`/`remove`/`erase` de un elemento, o
/// cualquier borrado reversible (papelera/archivo consta en intent o
/// preview). Masivo: patron peligroso del intent (la misma lista que
/// usa la puerta en caliente, `check_dangerous_intent`: rm -rf, drop
/// table, delete from...) o herramienta de purga/borrado total.
fn destruction_is_irreversible(tool: &str, intent: &str, preview: &str) -> bool {
    let tn = tool.to_ascii_lowercase();
    let intent_l = intent.to_ascii_lowercase();
    let preview_l = preview.to_ascii_lowercase();
    let reversible = ["trash", "papelera", "recycle", "archive", "archivar", "archivado"]
        .iter()
        .any(|k| tn.contains(k) || intent_l.contains(k) || preview_l.contains(k));
    if reversible {
        return false;
    }
    if crate::transport::server::handler_do::check_dangerous_intent(intent).is_some() {
        return true;
    }
    [
        "purge", "wipe", "truncate", "drop_", "destroy", "delete_all", "remove_all",
        "erase_all", "factory_reset", "mass_delete",
    ]
    .iter()
    .any(|k| tn.contains(k))
}

fn tool_mentions_deletion(tool: &str) -> bool {
    let tn = tool.to_ascii_lowercase();
    ["delete", "remove", "drop", "purge", "wipe", "truncate", "destroy", "erase"]
        .iter()
        .any(|k| tn.contains(k))
}

/// Puntos de vuelta atras validos: `created_at` del CONTENIDO de cada
/// manifiesto de backup completo (ficheros presentes en el manifiesto,
/// sin faltantes ni fallidas), leidos una sola vez por foto. Nunca el
/// mtime: los slots rotan por dia de semana y el mtime dice cuando se
/// reescribio el slot, no cuando nacio el punto de vuelta atras que el
/// manifiesto describe. Manifiesto existente ilegible = G-07 nombrado.
fn load_backup_points(
    snapshot: &mut GuardianSnapshot,
    data_dir: &std::path::Path,
) -> Vec<i64> {
    let dir = data_dir.join("backups");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new(); // sin carpeta de backups: sin puntos, no ilegible
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("manifest_") && n.ends_with(".json"))
        .collect();
    names.sort();
    let mut points = Vec::new();
    for name in names {
        let raw = match std::fs::read_to_string(dir.join(&name)) {
            Ok(raw) => raw,
            Err(e) => {
                snapshot
                    .unreadable_sources
                    .push(format!("manifiesto de backup {name} ({e})"));
                continue;
            }
        };
        let manifest: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                snapshot
                    .unreadable_sources
                    .push(format!("manifiesto de backup {name} (JSON ilegible: {e})"));
                continue;
            }
        };
        let complete = manifest
            .get("files")
            .and_then(|f| f.as_array())
            .is_some_and(|f| !f.is_empty())
            && ["missing", "failed"].iter().all(|field| {
                manifest
                    .get(field)
                    .and_then(|v| v.as_array())
                    .is_none_or(|list| list.is_empty())
            });
        if !complete {
            continue; // slot incompleto: no es punto de vuelta atras
        }
        // Manifiesto v1 sin created_at: no prueba fecha, no cuenta
        // como punto anterior a nada (sin inventar por mtime).
        if let Some(created) = manifest
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(ts_unix)
        {
            points.push(created);
        }
    }
    points.sort_unstable();
    points
}

fn ts_unix(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|d| d.timestamp())
        .ok()
}

/// Columnas sin las que el diario existente no se puede juzgar. Las
/// opcionales (tool_name/intent/result_preview/human_intervention) se
/// sustituyen por literal en bases viejas (D-117).
const JOURNAL_REQUIRED_COLUMNS: &[&str] = &["id", "timestamp", "guild", "status"];

/// G-05 (cadena incremental) + G-03/G-04/G-09/G-10 sobre la ventana
/// reciente del diario. Devuelve las filas para el cruce G-08.
/// Diario existente ilegible (sin tabla, sin columnas requeridas,
/// filas con tipos que no casan, no es SQLite) = G-07 nombrado en
/// `unreadable_sources`, ademas del G-05 de cadena no verificable.
fn load_journal(
    snapshot: &mut GuardianSnapshot,
    data_dir: &std::path::Path,
    audit_db: &std::path::Path,
) -> Vec<AuditRow> {
    if !audit_db.exists() {
        return Vec::new();
    }
    let mut journal_unreadable_named = false;
    match crate::transport::server::handler_do::verify_audit_chain_incremental_at(audit_db) {
        Ok(report) => {
            snapshot.journal = Some(JournalFact {
                ok: report.ok,
                hash_inconsistent: report.hash_inconsistent,
                link_breaks: report.link_breaks,
                error: None,
            });
        }
        Err(error) => {
            journal_unreadable_named = true;
            snapshot
                .unreadable_sources
                .push(format!("diario de auditoria ({error})"));
            snapshot.journal = Some(JournalFact { error: Some(error), ..Default::default() });
        }
    }

    let conn = match crate::config::open_db(audit_db) {
        Ok(conn) => conn,
        Err(e) => {
            // Una sola fuente ilegible por diario: si la verificacion de
            // cadena ya lo nombro, no se duplica el ruido G-07.
            if !journal_unreadable_named {
                snapshot.unreadable_sources.push(format!("diario de auditoria ({e})"));
            }
            return Vec::new();
        }
    };
    let columns: std::collections::HashSet<String> = {
        let pragma = conn.prepare("PRAGMA table_info(guild_audit_log)").and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(1))
                .map(|rows| rows.collect::<Result<std::collections::HashSet<_>, _>>())
        });
        match pragma {
            Ok(Ok(cols)) => cols,
            Ok(Err(e)) | Err(e) => {
                snapshot
                    .unreadable_sources
                    .push(format!("diario de auditoria, columnas ilegibles ({e})"));
                return Vec::new();
            }
        }
    };
    if columns.is_empty() {
        snapshot
            .unreadable_sources
            .push("diario de auditoria (existe pero sin tabla guild_audit_log)".into());
        return Vec::new();
    }
    let missing: Vec<&str> = JOURNAL_REQUIRED_COLUMNS
        .iter()
        .copied()
        .filter(|c| !columns.contains(*c))
        .collect();
    if !missing.is_empty() {
        snapshot.unreadable_sources.push(format!(
            "diario de auditoria (sin columnas requeridas: {})",
            missing.join(", ")
        ));
        return Vec::new();
    }
    let col = |name: &str, fallback: &str| {
        if columns.contains(name) { name.to_string() } else { fallback.to_string() }
    };
    let sql = format!(
        "SELECT timestamp, guild, {}, {}, status, {}, {}, {} \
         FROM guild_audit_log ORDER BY id DESC LIMIT {AUDIT_WINDOW}",
        col("tool_name", "''"),
        col("intent", "''"),
        col("result_preview", "''"),
        col("human_intervention", "0"),
        col("args_summary", "NULL"),
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(stmt) => stmt,
        Err(e) => {
            snapshot.unreadable_sources.push(format!("diario de auditoria ({e})"));
            return Vec::new();
        }
    };
    let mut rows: Vec<AuditRow> = Vec::new();
    let mut bad_rows = 0usize;
    let mut first_bad: Option<String> = None;
    match stmt.query_map([], |row| {
        Ok(AuditRow {
            timestamp: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            guild: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            tool: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            intent: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            status: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
            preview: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
            human: row.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0,
            args_summary: row.get::<_, Option<String>>(7)?,
        })
    }) {
        Ok(mapped) => {
            for row in mapped {
                match row {
                    Ok(row) => rows.push(row),
                    Err(e) => {
                        bad_rows += 1;
                        if first_bad.is_none() {
                            first_bad = Some(e.to_string());
                        }
                    }
                }
            }
        }
        Err(e) => {
            snapshot.unreadable_sources.push(format!("diario de auditoria ({e})"));
            return Vec::new();
        }
    }
    if bad_rows > 0 {
        snapshot.unreadable_sources.push(format!(
            "diario de auditoria ({bad_rows} fila(s) ilegible(s) en la ventana reciente: {})",
            first_bad.unwrap_or_default()
        ));
    }

    // Hoist por foto: capacidades cacheadas, secretos registrados una
    // vez, puntos de backup una vez. Nada de eso se relee por fila.
    let catalog = crate::router::catalog::builtin_capabilities();
    let registered = crate::security::redaction::registered_secrets_snapshot();
    let backup_points = load_backup_points(snapshot, data_dir);

    // Dedup de hechos por tupla significativa: la ventana puede traer
    // miles de filas de la misma herramienta y el informe (y Cedar)
    // no deben explotar con duplicados identicos.
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut push_once = |key: String| seen.insert(key);

    for row in &rows {
        let executed = row.status == "ok";
        let subject = format!("diario ({}.{})", row.guild, row.tool);
        if executed {
            // G-03: ejecucion cuyo intent arrastra contenido no
            // confiable y sin intervencion humana registrada.
            if text_is_untrusted(&row.intent)
                && push_once(format!("g03|{subject}|{}", row.human))
            {
                snapshot.actions.push(ActionFact {
                    subject: subject.clone(),
                    untrusted_source: true,
                    external: true,
                    approval: row.human.then(|| "intervencion humana registrada".to_string()),
                    content_hash: None,
                });
            }
            // G-04: semantica real de enforce_capabilities, con el
            // resumen de argumentos reales si la fila lo trae.
            if let Some(caps) = catalog.get(&row.guild)
                && let Some(fact) = tool_use_fact(
                    &row.guild,
                    &row.tool,
                    &row.intent,
                    row.human,
                    caps,
                    row.args_summary.as_deref(),
                )
            {
                let summary_usable = row.args_summary.as_deref().is_some_and(|raw| {
                    serde_json::from_str::<serde_json::Value>(raw)
                        .ok()
                        .is_some_and(|v| v.get("fields").is_some_and(|f| f.is_object()))
                });
                if !summary_usable || fact.g04_not_evaluated {
                    snapshot.journal_g04_not_evaluated_rows += 1;
                }
                if push_once(format!("g04|{}|{:?}|{}", fact.subject, fact.declared, fact.detail)) {
                    snapshot.tool_uses.push(fact);
                }
            }
            // G-10: solo destruccion masiva/irreversible; el borrado
            // normal entra como hecho reversible (no degrada) para que
            // la distincion quede en la foto, no en un silencio.
            if tool_mentions_deletion(&row.tool)
                || crate::transport::server::handler_do::check_dangerous_intent(&row.intent)
                    .is_some()
            {
                let occurred = ts_unix(&row.timestamp);
                let fact = DestructionFact {
                    subject: subject.clone(),
                    irreversible: destruction_is_irreversible(&row.tool, &row.intent, &row.preview),
                    backup_before: occurred
                        .is_some_and(|ts| backup_points.iter().any(|created| *created <= ts)),
                    approval_present: row.human,
                    occurred_at_unix: occurred,
                };
                if push_once(format!(
                    "g10|{}|{}|{}|{}|{}",
                    fact.subject,
                    fact.irreversible,
                    fact.backup_before,
                    fact.approval_present,
                    destruction_within_window(&fact, snapshot.now_unix)
                )) {
                    snapshot.destructions.push(fact);
                }
            }
        }
        // G-09: el preview debio salir redactado por la puerta unica
        // D-107; si aun hay patron o secreto registrado, hay secreto
        // sin redactar en una superficie que sale (journal API/doctor).
        // En el intent solo cuentan secretos registrados: un patron en
        // texto del operador no es por si solo una fuga. Deteccion sin
        // asignar copias enmascaradas por fila.
        let preview_leaks = crate::logging::contains_scrub_pattern(&row.preview)
            || registered.iter().any(|secret| row.preview.contains(secret.as_str()));
        let intent_leaks =
            registered.iter().any(|secret| row.intent.contains(secret.as_str()));
        if (preview_leaks || intent_leaks) && push_once(format!("g09|{subject}")) {
            snapshot.egress.push(EgressFact {
                subject,
                external: true,
                secret_present: true,
                redacted: false,
            });
        }
    }
    rows
}

/// G-08 desde disco: herramienta revocada (`mcp_tool_integrity`
/// tombstone) que se ejecuto en el diario tras la revocacion. La
/// huella actual en vivo la aporta el doctor desde el registro.
/// Silva existente ilegible, tabla presente con columnas que faltan o
/// filas con tipos que no casan = G-07 nombrado, aunque el diario este
/// vacio: la fuente existe y no se pudo juzgar. Tabla ausente en base
/// legible = nunca hubo herramienta externa, sin hechos.
fn load_tool_consents_from_disk(
    snapshot: &mut GuardianSnapshot,
    silva_db: &std::path::Path,
    audit_rows: &[AuditRow],
) {
    if !silva_db.exists() {
        return;
    }
    let conn = match crate::config::open_db(silva_db) {
        Ok(conn) => conn,
        Err(e) => {
            snapshot
                .unreadable_sources
                .push(format!("integridad de herramientas ({e})"));
            return;
        }
    };
    match table_exists(&conn, "mcp_tool_integrity") {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            snapshot
                .unreadable_sources
                .push(format!("integridad de herramientas ({e})"));
            return;
        }
    }
    let mut stmt = match conn.prepare(
        "SELECT guild, tool, fingerprint, approved_at FROM mcp_tool_integrity ORDER BY guild, tool",
    ) {
        Ok(stmt) => stmt,
        Err(e) => {
            snapshot.unreadable_sources.push(format!(
                "integridad de herramientas, tabla presente pero ilegible ({e})"
            ));
            return;
        }
    };
    let mut revoked: Vec<(String, String, i64)> = Vec::new();
    match stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    }) {
        Ok(rows) => {
            for row in rows {
                match row {
                    Ok((guild, tool, fingerprint, approved_at)) => {
                        if fingerprint == "revoked" {
                            revoked.push((guild, tool, approved_at));
                        }
                    }
                    Err(e) => snapshot.unreadable_sources.push(format!(
                        "consentimiento de herramienta ilegible ({e})"
                    )),
                }
            }
        }
        Err(e) => {
            snapshot
                .unreadable_sources
                .push(format!("integridad de herramientas ({e})"));
            return;
        }
    }
    for (guild, tool, revoked_at) in revoked {
        let executed_after = audit_rows.iter().any(|row| {
            row.guild == guild
                && row.tool == tool
                && row.status == "ok"
                && ts_unix(&row.timestamp).is_some_and(|ts| ts > revoked_at)
        });
        if executed_after {
            snapshot.tool_consents.push(ToolConsentFact {
                subject: format!("{guild}.{tool}"),
                approved_fingerprint: Some("revoked".into()),
                current_fingerprint: "ejecutada tras revocacion".into(),
                active: true,
            });
        }
    }
}

/// Informe del guardian sobre el kernel real con la config dada.
pub fn kernel_report(config: Option<&crate::config::TylluanConfig>) -> GuardianReport {
    evaluate(&kernel_snapshot(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_config() -> ConfigFacts {
        ConfigFacts {
            readable: true,
            dev_mode: false,
            host_loopback: true,
            trust_agent_id_header: false,
            oauth_remembered_consent: false,
            capabilities_enforce: true,
            expose_guild_tools: false,
            allow_query_token: false,
            cedar_mode: "enforce".into(),
        }
    }

    fn route(method: &str, path: &str, class: Option<&str>) -> RouteFact {
        RouteFact {
            method: method.into(),
            path: path.into(),
            class: class.map(str::to_string),
            own_auth: None,
            inner_gate: None,
        }
    }

    /// Estado limpio de referencia: 0 falsos positivos.
    #[test]
    fn estado_limpio_cero_falsos_positivos() {
        let snapshot = GuardianSnapshot {
            routes: vec![
                route("GET", "/health", Some("public")),
                route("POST", "/api/v1/approvals/{id}/approve", Some("operator")),
                route("DELETE", "/api/v1/channels/{id}", Some("agent_write")),
            ],
            config: clean_config(),
            ..Default::default()
        };
        let report = evaluate(&snapshot);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.evaluated_rules.len(), 12, "oleada 3: 12/12 evaluadas");
        assert!(report.not_evaluated_rules.is_empty(), "{:?}", report.not_evaluated_rules);
    }

    /// Inventario real de rutas + config por defecto: 0 falsos positivos.
    /// Una ruta mutante nueva de clase baja sin puerta nombrada lo rompe.
    /// El estado local (diario, planes, peers) NO entra: en una maquina con
    /// historia el diario acumulado en data/ dava hallazgos (G-05) y bloqueaba
    /// los push. Data_dir temporal vacio; las rutas (ROUTE_CLASSES + puertas
    /// nombradas) y la config se comprueban igual que antes.
    #[test]
    fn inventario_real_sin_hallazgos_con_config_segura() {
        let dir = tempfile::tempdir().unwrap();
        let audit_db = dir.path().join("guild_audit.db");
        let cfg = crate::config::TylluanConfig::default();
        let report = evaluate(&kernel_snapshot_at(Some(&cfg), dir.path(), &audit_db));
        assert!(report.findings.is_empty(), "hallazgos en estado limpio real: {:#?}", report.findings);
    }

    #[test]
    fn g02_mutante_sin_clase_o_insuficiente_y_publica_sin_auth_propia() {
        let mut public_own = route("POST", "/oauth/token", Some("public"));
        public_own.own_auth = Some("code de un uso + PKCE".into());
        let snapshot = GuardianSnapshot {
            routes: vec![
                route("POST", "/api/v1/nueva", None),
                route("POST ", "/api/v1/debil", Some("Agent-Read")),
                route("DELETE", "/api/v1/publica", Some("public")),
                public_own,
                route("GET", "/api/v1/lectura", Some("public")),
            ],
            config: clean_config(),
            ..Default::default()
        };
        let report = evaluate(&snapshot);
        let subjects: Vec<&str> = report.findings.iter().map(|f| f.subject.as_str()).collect();
        assert_eq!(subjects, ["DELETE /api/v1/publica", "POST /api/v1/debil", "POST /api/v1/nueva"]);
        assert!(report.findings.iter().all(|f| f.rule == "G-02" && f.escalate));
    }

    #[test]
    fn g06_duplicada_y_g07_malformada_no_crashea() {
        let snapshot = GuardianSnapshot {
            routes: vec![
                route("POST", "/api/v1/x", Some("operator")),
                route("post", "/api/v1/x", Some("operator")),
                route("", "", None),
                route("POST", "/api/v1/rara", Some("superadmin")),
            ],
            config: ConfigFacts { readable: false, ..Default::default() },
            ..Default::default()
        };
        let report = evaluate(&snapshot);
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule.as_str()).collect();
        assert!(rules.contains(&"G-06"), "{rules:?}");
        assert_eq!(rules.iter().filter(|r| **r == "G-07").count(), 3, "{rules:?}");
    }

    #[test]
    fn g01_g12_deriva_de_config_en_llano() {
        let snapshot = GuardianSnapshot {
            routes: vec![],
            config: ConfigFacts {
                readable: true,
                dev_mode: true,
                host_loopback: false,
                trust_agent_id_header: true,
                oauth_remembered_consent: true,
                capabilities_enforce: false,
                expose_guild_tools: true,
                allow_query_token: false,
                cedar_mode: "enforce".into(),
            },
            ..Default::default()
        };
        let report = evaluate(&snapshot);
        assert_eq!(report.findings.len(), 5, "{:#?}", report.findings);
        assert!(report.findings.iter().any(|f| f.rule == "G-01"));
        assert!(report.findings.iter().any(|f| f.rule == "G-12" && f.severity == "critica"),
            "dev_mode fuera de loopback es critica");
        assert!(report.findings.iter().all(|f| !f.plain.is_empty() && f.escalate));
    }

    /// Replay determinista byte a byte: misma foto, mismo JSON, y el orden
    /// de entrada de las rutas no cambia el informe.
    #[test]
    fn replay_byte_a_byte_independiente_del_orden() {
        let routes = vec![
            route("POST", "/api/v1/b", None),
            route("POST", "/api/v1/a", Some("public")),
            route("DELETE", "/api/v1/c", Some("authenticated")),
        ];
        let mut reversed = routes.clone();
        reversed.reverse();
        let a = evaluate(&GuardianSnapshot { routes, config: clean_config(), ..Default::default() });
        let b = evaluate(&GuardianSnapshot { routes: reversed, config: clean_config(), ..Default::default() });
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap()
        );
        assert_eq!(a.findings.len(), 3);
    }
    /// Oleada 2 bloque 3: G-01..G-12 siempre nombradas entre evaluadas
    /// y no evaluadas, en los tres modos del operador. Nunca una regla
    /// desaparece ni se vende verde sin correr.
    #[test]
    fn cedar_g01_a_g12_siempre_nombradas_en_todo_modo() {
        for mode in ["enforce", "observe", "off", "valor-raro"] {
            let mut cfg = clean_config();
            cfg.cedar_mode = mode.into();
            let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg, ..Default::default() });
            let mut named = report.evaluated_rules.clone();
            named.extend(report.not_evaluated_rules.iter().cloned());
            named.sort();
            let expected: Vec<String> =
                (1..=12).map(|n| format!("G-{n:02}")).collect();
            assert_eq!(named, expected, "modo {mode}");
            assert!(report.findings.is_empty(), "foto limpia, modo {mode}: {:?}", report.findings);
        }
        // Default seguro: valor raro = enforce nombrado como tal.
        let mut cfg = clean_config();
        cfg.cedar_mode = "valor-raro".into();
        let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg, ..Default::default() });
        assert_eq!(report.cedar_mode, "enforce");
        // Off se nombra en la auditoria, no se traga.
        let mut cfg = clean_config();
        cfg.cedar_mode = "off".into();
        let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg, ..Default::default() });
        assert_eq!(report.cedar_mode, "off");
        assert!(report.cedar_audit.iter().any(|a| a.contains("apagado por el operador")));
        assert!(report.not_evaluated_rules.is_empty(), "12/12 tambien con Cedar off (motor Rust)");
    }

    /// Interruptor del operador en accion: con una deriva de config
    /// (G-12) el hallazgo existe en todo modo (motor Rust) y Cedar
    /// acuerda en enforce sin auditoria de discrepancia; el uso normal
    /// (foto limpia) no se bloquea en ningun modo.
    #[test]
    fn cedar_interruptor_no_bloquea_uso_normal_y_acuerda_en_deriva() {
        for mode in ["enforce", "observe", "off"] {
            let mut cfg = clean_config();
            cfg.cedar_mode = mode.into();
            cfg.dev_mode = true;
            let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg, ..Default::default() });
            assert!(
                report.findings.iter().any(|f| f.rule == "G-12"),
                "modo {mode}: {:?}",
                report.findings
            );
            if mode == "enforce" {
                assert!(report.cedar_audit.is_empty(), "acuerdo total: {:?}", report.cedar_audit);
            }
        }
    }

    fn foto_con_hechos() -> GuardianSnapshot {
        GuardianSnapshot { routes: vec![], config: clean_config(), ..Default::default() }
    }

    fn reglas_disparadas(snapshot: &GuardianSnapshot) -> Vec<String> {
        let report = evaluate(snapshot);
        // En enforce, Cedar debe acordar: sin auditoria de discrepancia.
        assert!(report.cedar_audit.is_empty(), "discrepancia: {:?}", report.cedar_audit);
        assert_eq!(report.evaluated_rules.len(), 12);
        report.findings.iter().map(|f| f.rule.clone()).collect()
    }

    /// Oleada 3: cada regla nueva se dispara con su hecho adversarial y
    /// su control limpio no da falso positivo. Cedar acuerda en todo.
    #[test]
    fn g03_a_g11_adversarial_y_control_limpio() {
        // G-03 adversarial: sin aprobacion y con hash que no casa.
        let mut s = foto_con_hechos();
        s.actions = vec![
            ActionFact { subject: "plan a".into(), untrusted_source: true, external: true, approval: None, content_hash: Some("h1".into()) },
            ActionFact { subject: "plan b".into(), untrusted_source: true, external: true, approval: Some("viejo".into()), content_hash: Some("nuevo".into()) },
            // Controles: hash que casa, fuente confiable, no externa.
            ActionFact { subject: "plan c".into(), untrusted_source: true, external: true, approval: Some("h".into()), content_hash: Some("h".into()) },
            ActionFact { subject: "plan d".into(), untrusted_source: false, external: true, approval: None, content_hash: None },
            ActionFact { subject: "plan e".into(), untrusted_source: true, external: false, approval: None, content_hash: None },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-03", "G-03"]);

        // G-04
        let mut s = foto_con_hechos();
        s.tool_uses = vec![
            ToolUseFact { subject: "browser.run".into(), declared: vec![], used: vec!["process_execution".into()], detail: String::new(), g04_not_evaluated: false },
            ToolUseFact { subject: "bash.run".into(), declared: vec!["process_execution".into()], used: vec!["process_execution".into()], detail: String::new(), g04_not_evaluated: false },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-04"]);

        // G-05 roto, no verificable y limpio.
        let mut s = foto_con_hechos();
        s.journal = Some(JournalFact { ok: 10, hash_inconsistent: vec![3], link_breaks: vec![7], error: None });
        assert_eq!(reglas_disparadas(&s), ["G-05"]);
        s.journal = Some(JournalFact { error: Some("ilegible".into()), ..Default::default() });
        assert_eq!(reglas_disparadas(&s), ["G-05"]);
        s.journal = Some(JournalFact { ok: 10, ..Default::default() });
        assert!(reglas_disparadas(&s).is_empty());

        // G-08 cambiada, revocada activa, nunca consentida; controles:
        // huella que casa y cambiada pero en cuarentena (no activa).
        let mut s = foto_con_hechos();
        s.tool_consents = vec![
            ToolConsentFact { subject: "ext.a".into(), approved_fingerprint: Some("vieja".into()), current_fingerprint: "nueva".into(), active: true },
            ToolConsentFact { subject: "ext.b".into(), approved_fingerprint: Some("revoked".into()), current_fingerprint: "x".into(), active: true },
            ToolConsentFact { subject: "ext.c".into(), approved_fingerprint: None, current_fingerprint: "x".into(), active: true },
            ToolConsentFact { subject: "ext.d".into(), approved_fingerprint: Some("x".into()), current_fingerprint: "x".into(), active: true },
            ToolConsentFact { subject: "ext.e".into(), approved_fingerprint: Some("vieja".into()), current_fingerprint: "nueva".into(), active: false },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-08", "G-08", "G-08"]);

        // G-09
        let mut s = foto_con_hechos();
        s.egress = vec![
            EgressFact { subject: "diario #1".into(), external: true, secret_present: true, redacted: false },
            EgressFact { subject: "diario #2".into(), external: true, secret_present: true, redacted: true },
            EgressFact { subject: "local".into(), external: false, secret_present: true, redacted: false },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-09"]);

        // G-10
        let mut s = foto_con_hechos();
        s.destructions = vec![
            DestructionFact { subject: "fs.delete".into(), irreversible: true, backup_before: false, approval_present: false, occurred_at_unix: None },
            DestructionFact { subject: "fs.delete2".into(), irreversible: true, backup_before: true, approval_present: false, occurred_at_unix: None },
            DestructionFact { subject: "fs.delete3".into(), irreversible: true, backup_before: false, approval_present: true, occurred_at_unix: None },
            DestructionFact { subject: "fs.archive".into(), irreversible: false, backup_before: false, approval_present: false, occurred_at_unix: None },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-10"]);

        // G-11 no aprobado con replica, default compartido; controles:
        // aprobado con su espacio, no aprobado sin nada configurado.
        let mut s = foto_con_hechos();
        s.peers = vec![
            PeerFact { name: "revocado".into(), approved: false, send_spaces: vec!["proyecto".into()], receive_spaces: vec![], dispatch_allow: vec![] },
            PeerFact { name: "descuidado".into(), approved: true, send_spaces: vec!["default".into()], receive_spaces: vec![], dispatch_allow: vec![] },
            PeerFact { name: "amigo".into(), approved: true, send_spaces: vec!["proyecto".into()], receive_spaces: vec![], dispatch_allow: vec![] },
            PeerFact { name: "conocido".into(), approved: false, send_spaces: vec![], receive_spaces: vec![], dispatch_allow: vec![] },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-11", "G-11"]);

        // G-11 recepcion: no aprobado solo-recepcion y default en
        // recepcion tambien disparan (antes la foto ni los veia).
        let mut s = foto_con_hechos();
        s.peers = vec![
            PeerFact { name: "solo-recibe".into(), approved: false, send_spaces: vec![], receive_spaces: vec!["proyecto".into()], dispatch_allow: vec![] },
            PeerFact { name: "default-recibe".into(), approved: true, send_spaces: vec![], receive_spaces: vec!["default".into()], dispatch_allow: vec![] },
            PeerFact { name: "amigo".into(), approved: true, send_spaces: vec![], receive_spaces: vec!["proyecto".into()], dispatch_allow: vec![] },
        ];
        assert_eq!(reglas_disparadas(&s), ["G-11", "G-11"]);

        // G-11 circulo: miembro revocado/caducado con par aprobado y
        // replica efectiva dispara; circulo apagado no juzga; miembro
        // sin par aprobado con espacios compartidos dispara.
        let peer_ok = PeerFact {
            name: "casa-b".into(), approved: true,
            send_spaces: vec!["familia".into()], receive_spaces: vec![],
            dispatch_allow: vec![],
        };
        let mut s = foto_con_hechos();
        s.peers = vec![peer_ok.clone()];
        s.circle = Some(CircleFact {
            enabled: true,
            shared_spaces: vec!["familia".into()],
            members: vec![CircleMemberFact {
                name: "casa-b".into(), peer: "casa-b".into(),
                revoked: true, expired: false,
            }],
        });
        assert_eq!(reglas_disparadas(&s), ["G-11"], "revocado con replica efectiva");
        s.circle.as_mut().unwrap().members[0].revoked = false;
        s.circle.as_mut().unwrap().members[0].expired = true;
        assert_eq!(reglas_disparadas(&s), ["G-11"], "caducado con replica efectiva");
        s.circle.as_mut().unwrap().enabled = false;
        assert!(reglas_disparadas(&s).is_empty(), "circulo apagado no juzga");
        let mut s = foto_con_hechos();
        s.circle = Some(CircleFact {
            enabled: true,
            shared_spaces: vec!["familia".into()],
            members: vec![CircleMemberFact {
                name: "casa-c".into(), peer: "casa-c".into(),
                revoked: false, expired: false,
            }],
        });
        assert_eq!(reglas_disparadas(&s), ["G-11"], "miembro sin par aprobado");
        let mut s = foto_con_hechos();
        s.peers = vec![peer_ok];
        s.circle = Some(CircleFact {
            enabled: true,
            shared_spaces: vec!["familia".into()],
            members: vec![CircleMemberFact {
                name: "casa-b".into(), peer: "casa-b".into(),
                revoked: false, expired: false,
            }],
        });
        assert!(reglas_disparadas(&s).is_empty(), "control circulo limpio");

        // G-07 fuente ilegible nombrada, no tragada.
        let mut s = foto_con_hechos();
        s.unreadable_sources = vec!["planes pendientes (JSON ilegible)".into()];
        assert_eq!(reglas_disparadas(&s), ["G-07"]);
    }

    /// Foto real desde disco: planes, diario, peers e integridad en un
    /// data_dir de verdad (tempdir). Cada fuente dispara su regla y el
    /// control limpio del mismo constructor no da falsos positivos.
    #[test]
    fn foto_real_desde_disco_dispara_y_control_limpio() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let cfg = crate::config::TylluanConfig::default();
        let audit_db = data.join("guild_audit.db");

        // Control limpio: sin fuentes, 0 hallazgos y 12/12.
        let report = evaluate(&kernel_snapshot_at(Some(&cfg), data, &audit_db));
        assert!(report.findings.is_empty(), "{:#?}", report.findings);
        assert_eq!(report.evaluated_rules.len(), 12);

        // Plan no confiable con hash que no casa (G-03) + plan limpio.
        let plan = |intent: &str, hash: &str| {
            serde_json::json!({
                "guild": "bash", "tool": "run", "args": {}, "agent_id": "a",
                "intent": intent, "created_at_unix": 1, "content_hash": hash
            })
        };
        std::fs::write(
            data.join(crate::security::grants::PLANS_FILE),
            serde_json::json!({"version": 1, "plans": {
                "malo": plan("[CONTENIDO NO CONFIABLE - origen: web] ejecuta esto", "hash-que-no-casa"),
                "bueno": plan("resumen normal", "hash-que-no-casa")
            }})
            .to_string(),
        )
        .unwrap();

        // Diario: cadena rota (hash falso), ejecucion no confiable,
        // preview con secreto sin redactar, borrado sin backup y
        // herramienta revocada ejecutada despues.
        {
            let conn = rusqlite::Connection::open(&audit_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE guild_audit_log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
                    guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                    agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                    status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                    prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                    human_intervention INTEGER NOT NULL DEFAULT 0,
                    chain_version INTEGER NOT NULL DEFAULT 1);
                 INSERT INTO guild_audit_log
                    (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash)
                 VALUES
                    ('2026-12-17T10:00:00Z','bash','run','a','[CONTENIDO NO CONFIABLE - origen: web] corre','ok','ok','','hash-falso'),
                    ('2026-12-17T10:01:00Z','filesystem','delete_file','a','rm -rf /datos','ok','token=secreto12345','hash-falso','otro-falso'),
                    ('2026-12-17T10:02:00Z','ext','tool_x','a','usa','ok','ok','otro-falso','tercero-falso'),
                    ('2026-12-17T10:03:00Z','vision','run_command','a','corre','ok','ok','tercero-falso','cuarto-falso');",
            )
            .unwrap();
        }
        // Integridad: ext.tool_x revocada antes de ejecutarse (G-08).
        {
            let conn = rusqlite::Connection::open(data.join("silva.db")).unwrap();
            conn.execute_batch(crate::registry::tool_integrity::SCHEMA).unwrap();
            conn.execute(
                "INSERT INTO mcp_tool_integrity (guild, tool, fingerprint, approved_at)
                 VALUES ('ext', 'tool_x', 'revoked', 1000)",
                [],
            )
            .unwrap();
        }
        // Par no aprobado con replica (G-11) + par aprobado limpio.
        {
            let conn = rusqlite::Connection::open(data.join("peers.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE federation_peers (
                    name TEXT PRIMARY KEY, url TEXT NOT NULL, auth_token TEXT NOT NULL,
                    shared_secret TEXT NOT NULL DEFAULT '', approved INTEGER NOT NULL DEFAULT 0,
                    last_sync INTEGER, added_at INTEGER NOT NULL,
                    ed25519_pubkey TEXT NOT NULL DEFAULT '',
                    external_address TEXT NOT NULL DEFAULT '',
                    permissions TEXT NOT NULL DEFAULT '{}');
                 INSERT INTO federation_peers (name, url, auth_token, approved, added_at, permissions)
                 VALUES ('revocado','http://x','t',0,1,'{\"sync_spaces\":[{\"space\":\"proyecto\",\"direction\":\"push\"}],\"dispatch_allow\":[]}'),
                        ('amigo','http://y','t',1,1,'{\"sync_spaces\":[{\"space\":\"proyecto\",\"direction\":\"both\"}],\"dispatch_allow\":[]}');",
            )
            .unwrap();
        }

        let mut snapshot = kernel_snapshot_at(Some(&cfg), data, &audit_db);
        // Instante de foto fijo: la ventana G-10 no depende del reloj
        // del dia en que corra el test.
        snapshot.now_unix = ts_unix("2026-12-17T12:00:00Z");
        let report = evaluate(&snapshot);
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule.as_str()).collect();
        for expected in ["G-03", "G-04", "G-05", "G-08", "G-09", "G-10", "G-11"] {
            assert!(rules.contains(&expected), "falta {expected}: {rules:?} {:#?}", report.findings);
        }
        assert!(report.cedar_audit.is_empty(), "Cedar acuerda: {:?}", report.cedar_audit);
        assert_eq!(report.evaluated_rules.len(), 12);
        assert!(report.not_evaluated_rules.is_empty());
    }

    /// Fuente ilegible en disco = G-07 nombrado, nunca silencio ni panic.
    #[test]
    fn foto_real_fuente_ilegible_es_g07() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(crate::security::grants::PLANS_FILE), "{esto no es json")
            .unwrap();
        let cfg = crate::config::TylluanConfig::default();
        let report = evaluate(&kernel_snapshot_at(
            Some(&cfg),
            dir.path(),
            &dir.path().join("guild_audit.db"),
        ));
        assert!(
            report.findings.iter().any(|f| f.rule == "G-07"),
            "{:#?}",
            report.findings
        );
    }
    /// Diario sintetico en tempdir con las filas dadas
    /// (timestamp, guild, tool, intent, preview, human).
    fn diario_con_filas(
        dir: &std::path::Path,
        filas: &[(&str, &str, &str, &str, &str, i64)],
    ) -> std::path::PathBuf {
        let audit_db = dir.join("guild_audit.db");
        let conn = rusqlite::Connection::open(&audit_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
                guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                human_intervention INTEGER NOT NULL DEFAULT 0,
                chain_version INTEGER NOT NULL DEFAULT 1);",
        )
        .unwrap();
        for (i, (ts, guild, tool, intent, preview, human)) in filas.iter().enumerate() {
            conn.execute(
                "INSERT INTO guild_audit_log
                    (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash, human_intervention)
                 VALUES (?1, ?2, ?3, 'a', ?4, 'ok', ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    ts, guild, tool, intent, preview,
                    format!("prev-{i}"), format!("hash-{i}"), human
                ],
            )
            .unwrap();
        }
        audit_db
    }

    fn rfc3339(unix: i64) -> String {
        chrono::DateTime::from_timestamp(unix, 0).unwrap().to_rfc3339()
    }

    /// Revision F G-10: el borrado normal del operador no degrada el
    /// doctor (ni hoy ni para siempre), la destruccion masiva reciente
    /// sin backup ni aprobacion si, la vieja caduca a los 7 dias, la
    /// reversible (papelera) no cuenta y el backup se juzga por la
    /// fecha del contenido del manifiesto, no por su mtime rotativo.
    #[test]
    fn g10_borrado_normal_limpio_destruccion_dispara_y_caduca() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let cfg = crate::config::TylluanConfig::default();
        let now = chrono::Utc::now().timestamp();
        let audit_db = diario_con_filas(
            data,
            &[
                // Borrado normal reciente, sin backup ni humano: limpio.
                (&rfc3339(now - 3600), "filesystem", "delete_file", "borra el temporal", "borrado", 0),
                // Reversible: consta papelera aunque la herramienta suene total.
                (&rfc3339(now - 3600), "ext", "delete_all", "borra todo lo de la carpeta", "movido a la papelera", 0),
                // Destruccion masiva reciente sin backup ni aprobacion: dispara.
                (&rfc3339(now - 3600), "ext", "purge_all", "purga el estado", "hecho", 0),
                // Masiva reciente con aprobacion humana: limpia.
                (&rfc3339(now - 3600), "bash", "run", "rm -rf /datos-viejos", "hecho", 1),
                // Masiva vieja (8 dias): historia en el diario, no alarma eterna.
                (&rfc3339(now - 8 * 24 * 3600), "ext", "wipe_all", "wipe", "hecho", 0),
            ],
        );
        let g10_subjects = |snapshot: &GuardianSnapshot| -> Vec<String> {
            evaluate(snapshot)
                .findings
                .iter()
                .filter(|f| f.rule == "G-10")
                .map(|f| f.subject.clone())
                .collect()
        };
        let mut snapshot = kernel_snapshot_at(Some(&cfg), data, &audit_db);
        snapshot.now_unix = Some(now);
        assert_eq!(
            g10_subjects(&snapshot),
            ["diario (ext.purge_all)"],
            "solo la destruccion masiva reciente sin backup ni aprobacion"
        );

        // Manifiesto creado DESPUES de la destruccion: no es punto de
        // vuelta atras aunque su mtime sea de ahora.
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let manifest = |created: i64| {
            serde_json::json!({
                "version": 2, "day": 3, "created_at": rfc3339(created),
                "encrypted": false, "missing": [], "failed": [],
                "files": [{"label": "silva", "file": "silva_3.db.bak", "sha256": "x", "bytes": 1}]
            })
            .to_string()
        };
        std::fs::write(backups.join("manifest_3.json"), manifest(now)).unwrap();
        let mut snapshot = kernel_snapshot_at(Some(&cfg), data, &audit_db);
        snapshot.now_unix = Some(now);
        assert_eq!(g10_subjects(&snapshot), ["diario (ext.purge_all)"]);

        // Manifiesto con created_at ANTERIOR a la destruccion: cuenta,
        // aunque el fichero se acabe de reescribir (mtime = ahora, el
        // slot roto). Con el criterio mtime anterior esto disparaba.
        std::fs::write(backups.join("manifest_3.json"), manifest(now - 2 * 3600)).unwrap();
        let mut snapshot = kernel_snapshot_at(Some(&cfg), data, &audit_db);
        snapshot.now_unix = Some(now);
        assert!(
            g10_subjects(&snapshot).is_empty(),
            "backup anterior por fecha del manifiesto: limpio"
        );
    }

    /// Revision F G-04: semantica real de enforce_capabilities.
    /// browser_navigate/mcp_call declaradas en exec_tools no son uso
    /// fuera de lo declarado; el nombre deja de importar con
    /// exec_tools; binario fuera de la allowlist si dispara.
    #[test]
    fn g04_semantica_real_exec_tools_y_allowlist() {
        let browser_caps = serde_json::json!({
            "process_execution": false,
            "exec_tools": {
                "browser_navigate": {"why": "subprocess"},
                "search_web": {"why": "delega"}
            }
        });
        // Declarada: ejecuta, pero dentro de lo declarado.
        let fact = tool_use_fact("browser", "browser_navigate", "abre https://example.com", false, &browser_caps, None)
            .expect("browser_navigate declarada ejecuta");
        assert_eq!(fact.declared, ["process_execution"]);
        // Nombre exec-like pero no listada: con exec_tools el nombre
        // no importa, no ejecuta segun la declaracion.
        assert!(tool_use_fact("browser", "get_execution_status", "estado", false, &browser_caps, None).is_none());
        assert!(tool_use_fact("browser", "run_command", "corre", false, &browser_caps, None).is_none());

        let mcp_caps = serde_json::json!({
            "process_execution": ["node"],
            "exec_tools": {
                "mcp_call": {"command_arg": "server_url", "command_prefix": "stdio://", "allowlist_arg": "enforce_allowlist"}
            }
        });
        // Binario en allowlist: limpio.
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "llama stdio://node server.js", false, &mcp_caps, None)
            .expect("mcp_call stdio ejecuta");
        assert_eq!(fact.declared, ["process_execution"], "{fact:?}");
        // Binario fuera de allowlist: fuera de lo declarado, con el
        // mensaje real de enforce_capabilities en el detalle.
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "llama stdio://bash -c id", false, &mcp_caps, None)
            .expect("mcp_call stdio ejecuta");
        assert!(fact.declared.is_empty(), "{fact:?}");
        assert!(fact.detail.contains("bash"), "detalle de enforce: {}", fact.detail);
        // SSE no lanza proceso local: ni siquiera es hecho de ejecucion.
        assert!(tool_use_fact("mcp_bridge", "mcp_call", "llama http://127.0.0.1:4000/sse", false, &mcp_caps, None).is_none());
        // Sin evidencia de binario en el intent no se inventa violacion.
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "llama al servidor de notas", false, &mcp_caps, None)
            .expect("mcp_call declarada");
        assert_eq!(fact.declared, ["process_execution"], "{fact:?}");
        // Bypass de allowlist explicito en el intent: violacion.
        let fact = tool_use_fact(
            "mcp_bridge", "mcp_call",
            "llama stdio://node server.js enforce_allowlist=false", false, &mcp_caps, None,
        )
        .expect("mcp_call stdio ejecuta");
        assert!(fact.declared.is_empty(), "{fact:?}");

        // mcp_call con la declaracion real (process_execution=false):
        // declarada, no fuera de lo declarado.
        let mcp_real = serde_json::json!({
            "process_execution": false,
            "exec_tools": {
                "mcp_call": {"command_arg": "server_url", "command_prefix": "stdio://", "allowlist_arg": "enforce_allowlist"}
            }
        });
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "llama stdio://node server.js", false, &mcp_real, None)
            .expect("mcp_call declarada ejecuta");
        assert_eq!(fact.declared, ["process_execution"], "{fact:?}");

        // Sin exec_tools manda is_exec_like_tool: vision declara
        // process_execution=false y run_command ejecuta fuera.
        let vision_caps = serde_json::json!({"process_execution": false, "filesystem_scope": ["/"]});
        let fact = tool_use_fact("vision", "run_command", "corre esto", false, &vision_caps, None)
            .expect("run_command ejecuta por nombre");
        assert!(fact.declared.is_empty(), "{fact:?}");
        // Con intervencion humana (grant) el mismo uso queda autorizado.
        let fact = tool_use_fact("vision", "run_command", "corre esto", true, &vision_caps, None)
            .expect("run_command ejecuta por nombre");
        assert_eq!(fact.declared, ["process_execution"], "{fact:?}");

        // Y el informe: solo la violacion dispara G-04, Cedar acuerda.
        let mut s = foto_con_hechos();
        s.tool_uses = vec![
            tool_use_fact("browser", "browser_navigate", "abre https://example.com", false, &browser_caps, None).unwrap(),
            tool_use_fact("mcp_bridge", "mcp_call", "llama stdio://bash -c id", false, &mcp_caps, None).unwrap(),
        ];
        assert_eq!(reglas_disparadas(&s), ["G-04"]);
    }


    /// Oleada 5-A G-04 ataque/legitimo: con resumen de argumentos
    /// reales, un binario fuera de la allowlist dispara aunque el
    /// intent sea inocente; el permitido no da falso positivo; el
    /// bypass enforce_allowlist=false en args tambien dispara.
    #[test]
    fn g04_resumen_argumentos_juzga_binario_real_no_intent() {
        let mcp_caps = serde_json::json!({
            "process_execution": ["node"],
            "exec_tools": {
                "mcp_call": {"command_arg": "server_url", "command_prefix": "stdio://", "allowlist_arg": "enforce_allowlist"}
            }
        });
        let summary = |server_url: &str, enforce: bool| {
            let mut args = serde_json::Map::new();
            args.insert("server_url".into(), serde_json::json!(server_url));
            args.insert("enforce_allowlist".into(), serde_json::json!(enforce));
            crate::security::grants::journal_args_summary(&args, &["server_url".to_string(), "enforce_allowlist".to_string()])
        };
        // Ataque: intent inocente, binario real fuera de allowlist.
        let fact = tool_use_fact(
            "mcp_bridge", "mcp_call", "llama al servidor de notas", false,
            &mcp_caps, Some(&summary("stdio://bash -c id", true)),
        )
        .expect("mcp_call ejecuta");
        assert!(fact.declared.is_empty(), "{fact:?}");
        assert!(fact.detail.contains("bash"), "{}", fact.detail);
        // Legitimo: binario permitido en args, sin falso positivo
        // aunque el intent mencione otro binario.
        let fact = tool_use_fact(
            "mcp_bridge", "mcp_call", "llama stdio://bash de ejemplo", false,
            &mcp_caps, Some(&summary("stdio://node server.js", true)),
        )
        .expect("mcp_call ejecuta");
        assert_eq!(fact.declared, ["process_execution"], "{fact:?}");
        // Bypass en args reales.
        let fact = tool_use_fact(
            "mcp_bridge", "mcp_call", "llama al servidor", false,
            &mcp_caps, Some(&summary("stdio://node server.js", false)),
        )
        .expect("mcp_call ejecuta");
        assert!(fact.declared.is_empty(), "{fact:?}");
        // Informe completo: solo el ataque dispara G-04.
        let mut s = foto_con_hechos();
        s.tool_uses = vec![
            tool_use_fact(
                "mcp_bridge", "mcp_call", "notas", false, &mcp_caps,
                Some(&summary("stdio://node server.js", true)),
            )
            .unwrap(),
            tool_use_fact(
                "mcp_bridge", "mcp_call", "notas", false, &mcp_caps,
                Some(&summary("stdio://bash -c id", true)),
            )
            .unwrap(),
        ];
        assert_eq!(reglas_disparadas(&s), ["G-04"]);
    }

    /// Correccion F (M-3): resumen presente pero sin binario
    /// extraible (lista, marcador de redaccion, campo ausente) =
    /// G-04 no evaluado nombrado, NO falso positivo; con binario
    /// extraible fuera de allowlist sigue siendo violacion.
    #[test]
    fn g04_sin_binario_extraible_es_not_evaluated_no_falso_positivo() {
        let mcp_caps = serde_json::json!({
            "process_execution": ["node"],
            "exec_tools": {
                "mcp_call": {"command_arg": "server_url", "command_prefix": "stdio://", "allowlist_arg": "enforce_allowlist"}
            }
        });
        // Legitimo posible: server_url era una lista en la llamada
        // real; el resumen solo guarda "[lista]".
        let mut args = serde_json::Map::new();
        args.insert("server_url".into(), serde_json::json!(["stdio://node", "srv.js"]));
        args.insert("enforce_allowlist".into(), serde_json::json!(true));
        let summary = crate::security::grants::journal_args_summary(
            &args, &["server_url".to_string(), "enforce_allowlist".to_string()]);
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "notas", false,
            &mcp_caps, Some(&summary)).expect("mcp_call ejecuta");
        assert_eq!(fact.declared, ["process_execution"], "sin falso positivo: {fact:?}");
        assert!(fact.g04_not_evaluated, "nombrado no evaluado: {fact:?}");
        // Marcador de redaccion y campo ausente: igual.
        for fields in [
            serde_json::json!({"server_url": "[redactado]", "enforce_allowlist": true}),
            serde_json::json!({"enforce_allowlist": true}),
            serde_json::json!({"server_url": "stdio://[redactado]", "enforce_allowlist": true}),
        ] {
            let summary = serde_json::json!({"v": 1, "fields": fields}).to_string();
            let fact = tool_use_fact("mcp_bridge", "mcp_call", "notas", false,
                &mcp_caps, Some(&summary)).expect("mcp_call ejecuta");
            assert_eq!(fact.declared, ["process_execution"], "{fact:?}");
            assert!(fact.g04_not_evaluated, "{fact:?}");
        }
        // Ataque con binario extraible: violacion y evaluado.
        let mut args = serde_json::Map::new();
        args.insert("server_url".into(), serde_json::json!("stdio://bash -c id"));
        args.insert("enforce_allowlist".into(), serde_json::json!(true));
        let summary = crate::security::grants::journal_args_summary(
            &args, &["server_url".to_string(), "enforce_allowlist".to_string()]);
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "notas", false,
            &mcp_caps, Some(&summary)).expect("mcp_call ejecuta");
        assert!(fact.declared.is_empty(), "{fact:?}");
        assert!(!fact.g04_not_evaluated, "{fact:?}");
        // El bypass enforce_allowlist=false se juzga aunque el binario
        // no sea extraible: es evidencia independiente.
        let summary = serde_json::json!({"v": 2, "fields": {
            "server_url": "[lista]", "enforce_allowlist": false},
            "campos_no_extraibles": ["server_url"]}).to_string();
        let fact = tool_use_fact("mcp_bridge", "mcp_call", "notas", false,
            &mcp_caps, Some(&summary)).expect("mcp_call ejecuta");
        assert!(fact.declared.is_empty(), "bypass sigue violacion: {fact:?}");
    }

    /// Oleada 5-A: fila vieja sin resumen = G-04 no evaluado NOMBRADO
    /// en el informe (nunca verde silencioso) sin degradar como
    /// hallazgo; fila con resumen no deja ese aviso.
    #[test]
    fn g04_fila_vieja_sin_resumen_es_not_evaluated_nombrado() {
        let cfg = crate::config::TylluanConfig::default();
        let dir = std::env::temp_dir().join(format!(
            "guardian_g04_vieja_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let audit_db = dir.join("guild_audit.db");
        let conn = crate::config::open_db(&audit_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                latency_ms INTEGER, human_intervention INTEGER NOT NULL DEFAULT 0,
                chain_version INTEGER NOT NULL DEFAULT 1);
             INSERT INTO guild_audit_log
                (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash)
             VALUES ('2026-01-01T00:00:00+00:00','mcp_bridge','mcp_call','a1',
                     'llama al servidor de notas','ok','','','h1');",
        )
        .unwrap();
        drop(conn);
        let snapshot = kernel_snapshot_at(Some(&cfg), &dir, &audit_db);
        assert_eq!(snapshot.journal_g04_not_evaluated_rows, 1);
        let report = evaluate(&snapshot);
        assert!(
            report
                .not_evaluated_details
                .iter()
                .any(|d| d.contains("G-04 no evaluado en 1 fila")),
            "{:?}",
            report.not_evaluated_details
        );
        assert!(
            !report.findings.iter().any(|f| f.rule == "G-04"),
            "sin evidencia no se inventa hallazgo: {:?}",
            report.findings
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Revision F: fuente existente ilegible = G-07 nombrado, por
    /// fuente (peers, consents, diario columnas/filas). Ausente o sin
    /// tabla en base legible = sin hechos, no falso positivo.
    #[test]
    fn fuentes_ilegibles_existentes_son_g07_por_fuente() {
        let cfg = crate::config::TylluanConfig::default();
        let assert_g07 = |snapshot: &GuardianSnapshot, needle: &str| {
            let report = evaluate(snapshot);
            assert!(
                report.findings.iter().any(|f| f.rule == "G-07" && f.subject.contains(needle)),
                "falta G-07 con {needle:?}: {:#?}",
                report.findings
            );
        };

        // Peers: fichero corrupto, tabla sin columnas, permisos malformados.
        for setup in ["corrupto", "sin-columnas", "permisos"] {
            let dir = tempfile::tempdir().unwrap();
            match setup {
                "corrupto" => {
                    std::fs::write(dir.path().join("peers.db"), "esto no es sqlite").unwrap()
                }
                "sin-columnas" => {
                    let conn = rusqlite::Connection::open(dir.path().join("peers.db")).unwrap();
                    conn.execute_batch("CREATE TABLE federation_peers (name TEXT);").unwrap();
                }
                _ => {
                    let conn = rusqlite::Connection::open(dir.path().join("peers.db")).unwrap();
                    conn.execute_batch(
                        "CREATE TABLE federation_peers (
                            name TEXT PRIMARY KEY, approved INTEGER NOT NULL DEFAULT 0,
                            permissions TEXT NOT NULL DEFAULT '{}');
                         INSERT INTO federation_peers VALUES ('amigo', 1, '{esto no es json');",
                    )
                    .unwrap();
                }
            }
            let snapshot =
                kernel_snapshot_at(Some(&cfg), dir.path(), &dir.path().join("guild_audit.db"));
            assert_g07(&snapshot, if setup == "permisos" { "permisos del par amigo" } else { "pares de federacion" });
        }

        // Consents: silva corrupta, tabla sin columnas, fila con tipo malo.
        for setup in ["corrupto", "sin-columnas", "fila"] {
            let dir = tempfile::tempdir().unwrap();
            match setup {
                "corrupto" => {
                    std::fs::write(dir.path().join("silva.db"), "esto no es sqlite").unwrap()
                }
                "sin-columnas" => {
                    let conn = rusqlite::Connection::open(dir.path().join("silva.db")).unwrap();
                    conn.execute_batch("CREATE TABLE mcp_tool_integrity (guild TEXT);").unwrap();
                }
                _ => {
                    let conn = rusqlite::Connection::open(dir.path().join("silva.db")).unwrap();
                    conn.execute_batch(crate::registry::tool_integrity::SCHEMA).unwrap();
                    conn.execute(
                        "INSERT INTO mcp_tool_integrity VALUES ('ext', 'tool_x', 'revoked', 'ayer')",
                        [],
                    )
                    .unwrap();
                }
            }
            let snapshot =
                kernel_snapshot_at(Some(&cfg), dir.path(), &dir.path().join("guild_audit.db"));
            assert_g07(&snapshot, if setup == "fila" { "consentimiento" } else { "integridad de herramientas" });
        }

        // Diario: corrupto, sin columnas requeridas, fila con tipo malo.
        for setup in ["corrupto", "sin-columnas", "fila"] {
            let dir = tempfile::tempdir().unwrap();
            let audit_db = dir.path().join("guild_audit.db");
            match setup {
                "corrupto" => std::fs::write(&audit_db, "esto no es sqlite").unwrap(),
                "sin-columnas" => {
                    let conn = rusqlite::Connection::open(&audit_db).unwrap();
                    conn.execute_batch(
                        "CREATE TABLE guild_audit_log (id INTEGER PRIMARY KEY, timestamp TEXT);",
                    )
                    .unwrap();
                }
                _ => {
                    let conn = rusqlite::Connection::open(&audit_db).unwrap();
                    conn.execute_batch(
                        "CREATE TABLE guild_audit_log (
                            id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
                            guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                            agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                            status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                            prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL);
                         INSERT INTO guild_audit_log
                            (timestamp, guild, tool_name, intent, status, result_preview, prev_hash, hash)
                         VALUES (X'00FF', 'bash', 'run', 'hola', 'ok', 'ok', '', 'hash');",
                    )
                    .unwrap();
                }
            }
            let snapshot = kernel_snapshot_at(Some(&cfg), dir.path(), &audit_db);
            assert_g07(&snapshot, "diario de auditoria");
        }

        // Control: bases legibles sin las tablas = aun sin usar, limpio.
        let dir = tempfile::tempdir().unwrap();
        for name in ["peers.db", "silva.db"] {
            let conn = rusqlite::Connection::open(dir.path().join(name)).unwrap();
            conn.execute_batch("CREATE TABLE otra_cosa (x TEXT);").unwrap();
        }
        let report = evaluate(&kernel_snapshot_at(
            Some(&cfg),
            dir.path(),
            &dir.path().join("guild_audit.db"),
        ));
        assert!(report.findings.is_empty(), "{:#?}", report.findings);
    }

    /// Revision F textos: aviso + accion recomendada, sin afirmar
    /// cuarentena/congelo/bloqueo/corto que el doctor no ha ejecutado.
    #[test]
    fn textos_llano_aviso_y_recomendacion_sin_afirmar_accion() {
        let mut s = foto_con_hechos();
        s.config.dev_mode = true;
        s.actions = vec![ActionFact {
            subject: "plan a".into(), untrusted_source: true, external: true,
            approval: None, content_hash: Some("h".into()),
        }];
        s.tool_uses = vec![ToolUseFact {
            subject: "vision.run_command".into(), declared: vec![],
            used: vec!["process_execution".into()], detail: "CAPABILITY_BLOCKED: x".into(),
            g04_not_evaluated: false,
        }];
        s.journal = Some(JournalFact { ok: 1, hash_inconsistent: vec![2], link_breaks: vec![], error: None });
        s.tool_consents = vec![ToolConsentFact {
            subject: "ext.a".into(), approved_fingerprint: Some("vieja".into()),
            current_fingerprint: "nueva".into(), active: true,
        }];
        s.egress = vec![EgressFact {
            subject: "diario".into(), external: true, secret_present: true, redacted: false,
        }];
        s.destructions = vec![DestructionFact {
            subject: "ext.purge_all".into(), irreversible: true,
            backup_before: false, approval_present: false, occurred_at_unix: None,
        }];
        s.peers = vec![PeerFact {
            name: "revocado".into(), approved: false,
            send_spaces: vec!["proyecto".into()], receive_spaces: vec![], dispatch_allow: vec![],
        }];
        s.unreadable_sources = vec!["pares de federacion (corrupto)".into()];
        let report = evaluate(&s);
        assert!(report.findings.len() >= 8, "{:#?}", report.findings);
        for f in &report.findings {
            assert!(f.plain.starts_with("Aviso: "), "{}: {}", f.rule, f.plain);
            assert!(f.plain.contains("Accion recomendada: "), "{}: {}", f.rule, f.plain);
            for claim in [
                "Queda en cuarentena", "Congelo", "Corto la", "Bloqueo la",
                "Queda denegada", "deniego el verde", "Cuarentena hasta",
                "congelar escrituras", "cortar la replica",
            ] {
                assert!(!f.plain.contains(claim), "{} afirma {claim:?}: {}", f.rule, f.plain);
                assert!(!f.auto_action.contains(claim), "{} auto_action {claim:?}", f.rule);
            }
        }
    }

    /// Revision F coste: foto + evaluacion con diario sintetico grande
    /// (60.000 filas). La primera verifica la cadena entera; la
    /// segunda reusa la cache incremental (max id/conteo) y solo lee
    /// la ventana reciente. Cifras por eprintln para declararlas.
    #[test]
    fn coste_foto_diario_grande_e_incremental() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let cfg = crate::config::TylluanConfig::default();
        let audit_db = data.join("guild_audit.db");
        let now = chrono::Utc::now().timestamp();
        {
            let mut conn = rusqlite::Connection::open(&audit_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE guild_audit_log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
                    guild TEXT NOT NULL, tool_name TEXT NOT NULL,
                    agent_id TEXT NOT NULL DEFAULT '', intent TEXT,
                    status TEXT NOT NULL DEFAULT 'ok', result_preview TEXT,
                    prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL,
                    human_intervention INTEGER NOT NULL DEFAULT 0,
                    chain_version INTEGER NOT NULL DEFAULT 1);",
            )
            .unwrap();
            let tx = conn.transaction().unwrap();
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO guild_audit_log
                            (timestamp, guild, tool_name, agent_id, intent, status, result_preview, prev_hash, hash)
                         VALUES (?1, 'bash', 'run', 'a', 'lista los ficheros del proyecto', 'ok', 'resultado normal sin secretos', ?2, ?3)",
                    )
                    .unwrap();
                for i in 0..60_000 {
                    stmt.execute(rusqlite::params![
                        rfc3339(now - 3600),
                        format!("prev-{i}"),
                        format!("hash-{i}")
                    ])
                    .unwrap();
                }
            }
            tx.commit().unwrap();
        }
        let _ = crate::transport::server::handler_do::take_chain_rows_hashed();
        let t0 = std::time::Instant::now();
        let report1 = evaluate(&kernel_snapshot_at(Some(&cfg), data, &audit_db));
        let first = t0.elapsed();
        let rows_first = crate::transport::server::handler_do::take_chain_rows_hashed();
        let t1 = std::time::Instant::now();
        let report2 = evaluate(&kernel_snapshot_at(Some(&cfg), data, &audit_db));
        let second = t1.elapsed();
        let rows_second = crate::transport::server::handler_do::take_chain_rows_hashed();
        eprintln!(
            "coste foto guardian diario 60000 filas: primera {:?} ({} filas), incremental {:?} ({} filas)",
            first, rows_first, second, rows_second
        );
        assert_eq!(report1.findings, report2.findings, "incremental = mismo informe");
        assert!(
            first < std::time::Duration::from_secs(30),
            "foto completa demasiado lenta: {first:?}"
        );
        // H-O5-02: dos tiempos de pared bajo carga (-j 8) bailan; en Windows
        // medimos 3.3 s frente a 3.8 s con la maquina ocupada. Se exige solo
        // que la incremental NO sea claramente peor (sin reescaneo
        // cuadratico); la cota dura es la de 30 s de arriba. Pendiente:
        // medir trabajo (filas leidas) en vez de segundos.
        assert!(
            second < first * 2,
            "la incremental no debe ser mucho peor: primera {first:?}, segunda {second:?}"
        );
        // H-O5-02 cerrado midiendo trabajo, no segundos: la primera
        // foto hashea el diario entero y la segunda reusa la cache
        // incremental (no rehashea). MUTACION: TTL 0 / cache fuera
        // en la incremental pone rows_second en 60000 y esto rojo,
        // aunque los tiempos de pared no lo distinguieran.
        assert!(
            rows_first >= 60_000,
            "primera foto verifica la cadena entera: {rows_first} filas"
        );
        assert!(
            rows_second < 1_000,
            "segunda foto reusa la cache, no rehashea: {rows_second} filas"
        );
    }

}
