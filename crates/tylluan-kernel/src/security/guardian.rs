//! 1.2 — Guardian determinista (sub-bloque cerrado: G-01/G-02/G-06/G-07/G-12
//! en el borde del doctor; el resto del catalogo queda nombrado como NO
//! evaluado, nunca como verde).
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
//! mensaje en llano. No borra nada y no se auto-cura: denegar en caliente
//! ya lo hacen `decide()` y la puerta de efectos (1.1/1.3); el vigia
//! firmado y la autocuracion acotada son el siguiente sub-bloque de 1.2.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Version del catalogo de reglas (datos versionados, no codigo suelto).
pub const GUARDIAN_CATALOG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GuardianRule {
    pub id: &'static str,
    pub severity: &'static str,
    pub plain: &'static str,
    pub auto_action: &'static str,
    pub escalate: bool,
    /// `true` solo si este sub-bloque la evalua de verdad sobre datos
    /// reales. Lo demas se reporta en `not_evaluated_rules`.
    pub evaluated: bool,
}

/// Catalogo G-01..G-12 completo. Evaluadas hoy: G-01 (opt-in de identidad
/// por cabecera), G-02 (clase de rutas mutantes), G-06 (duplicadas),
/// G-07 (foto malformada) y G-12 (deriva de config a insegura).
pub const GUARDIAN_CATALOG: &[GuardianRule] = &[
    GuardianRule { id: "G-01", severity: "alta", plain: "identidad o rol que no sale de la credencial", auto_action: "denegar el rol y revocar la sesion; no borrar nada", escalate: true, evaluated: true },
    GuardianRule { id: "G-02", severity: "critica", plain: "ruta que cambia estado sin clase de autorizacion suficiente", auto_action: "denegar la ruta hasta clasificarla; el resto sigue", escalate: true, evaluated: true },
    GuardianRule { id: "G-03", severity: "alta", plain: "memoria no confiable provocando una accion externa sin aprobacion ligada a hash", auto_action: "bloquear la accion y poner la memoria en cuarentena sin borrarla", escalate: true, evaluated: false },
    GuardianRule { id: "G-04", severity: "alta", plain: "herramienta usando capacidades fuera de las declaradas", auto_action: "bloquear la llamada y poner la herramienta en cuarentena", escalate: true, evaluated: false },
    GuardianRule { id: "G-05", severity: "critica", plain: "cadena del diario rota", auto_action: "congelar escrituras del diario y preservar copia; jamas reescribir historia", escalate: true, evaluated: false },
    GuardianRule { id: "G-06", severity: "alta", plain: "definiciones duplicadas que pueden esconder una mala tras una buena", auto_action: "congelar la duplicada y escalar; no borrar nada", escalate: true, evaluated: true },
    GuardianRule { id: "G-07", severity: "alta", plain: "estado malformado tratado como sospechoso, nunca como bueno", auto_action: "contener lo malformado como no confiable y escalar", escalate: true, evaluated: true },
    GuardianRule { id: "G-08", severity: "alta", plain: "herramienta que cambia sin re-consentimiento", auto_action: "cuarentena hasta re-aprobar con el cambio a la vista", escalate: true, evaluated: false },
    GuardianRule { id: "G-09", severity: "critica", plain: "secreto saliendo por egress", auto_action: "bloquear la salida y rotar lo expuesto si salio", escalate: true, evaluated: false },
    GuardianRule { id: "G-10", severity: "alta", plain: "destruccion de estado sin punto de vuelta atras y aprobacion", auto_action: "denegar el borrado y ofrecer archivar", escalate: true, evaluated: false },
    GuardianRule { id: "G-11", severity: "alta", plain: "par revocado recibiendo hechos nuevos o replica fuera de miembros", auto_action: "cortar la replica a ese par o espacio", escalate: true, evaluated: false },
    GuardianRule { id: "G-12", severity: "media", plain: "configuracion derivada a insegura en silencio", auto_action: "avisar agrupado y degradar la superficie afectada", escalate: true, evaluated: true },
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuardianSnapshot {
    pub routes: Vec<RouteFact>,
    pub config: ConfigFacts,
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
        plain,
    }
}

fn norm(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

const MUTATING: &[&str] = &["POST", "PUT", "PATCH", "DELETE", "*"];
const KNOWN_CLASSES: &[&str] = &["public", "authenticated", "agent_read", "agent_write", "operator"];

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
                format!("La ruta {subject} esta definida {count} veces; una podria esconder a la otra. Las trato como sospechosas hasta revisarlo."),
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
                format!("La ruta {subject} cambia estado y no declara quien puede usarla. Queda denegada hasta clasificarla."),
            )),
            Some(c) if !KNOWN_CLASSES.contains(&c) => findings.push(finding(
                "G-07", "alta", subject.clone(),
                format!("clase de autorizacion desconocida: {c:?}"),
                format!("La ruta {subject} declara una clase que no reconozco ({c}); la trato como sospechosa."),
            )),
            Some("agent_write") | Some("operator") => {}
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

    findings.sort_by(|a, b| (&a.rule, &a.subject, &a.detail).cmp(&(&b.rule, &b.subject, &b.detail)));
    findings.dedup();
    GuardianReport {
        catalog_version: GUARDIAN_CATALOG_VERSION,
        findings,
        evaluated_rules: GUARDIAN_CATALOG.iter().filter(|r| r.evaluated).map(|r| r.id.to_string()).collect(),
        not_evaluated_rules: GUARDIAN_CATALOG.iter().filter(|r| !r.evaluated).map(|r| r.id.to_string()).collect(),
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
                            "La regla {rule_id} del guardian no se pudo comprobar (error de evaluacion Cedar). La trato como no evaluada y deniego el verde hasta revisarlo; no la doy por buena en silencio."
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

/// Foto real del kernel: inventario `ROUTE_CLASSES` + config cargada.
/// Las rutas mutantes publicas o de clase baja declaran aqui su auth
/// propia / puerta interna CON NOMBRE; una ruta nueva de ese tipo sin su
/// linea aqui sale como hallazgo G-02 en el doctor y rompe el test de
/// cero falsos positivos, que es justo la revision que se busca.
pub fn kernel_snapshot(config: Option<&crate::config::TylluanConfig>) -> GuardianSnapshot {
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
            }.to_string()),
            own_auth: own_auth(method, path).map(str::to_string),
            inner_gate: inner_gate(method, path).map(str::to_string),
        })
        .collect();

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
    GuardianSnapshot { routes, config }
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
        };
        let report = evaluate(&snapshot);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.evaluated_rules, ["G-01", "G-02", "G-06", "G-07", "G-12"].map(str::to_string));
        assert_eq!(report.not_evaluated_rules.len(), 7, "lo no evaluado se nombra, no se vende verde");
    }

    /// Inventario real de rutas + config por defecto: 0 falsos positivos.
    /// Una ruta mutante nueva de clase baja sin puerta nombrada lo rompe.
    #[test]
    fn inventario_real_sin_hallazgos_con_config_segura() {
        let cfg = crate::config::TylluanConfig::default();
        let report = kernel_report(Some(&cfg));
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
        let a = evaluate(&GuardianSnapshot { routes, config: clean_config() });
        let b = evaluate(&GuardianSnapshot { routes: reversed, config: clean_config() });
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
            let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg });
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
        let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg });
        assert_eq!(report.cedar_mode, "enforce");
        // Off se nombra en la auditoria, no se traga.
        let mut cfg = clean_config();
        cfg.cedar_mode = "off".into();
        let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg });
        assert_eq!(report.cedar_mode, "off");
        assert!(report.cedar_audit.iter().any(|a| a.contains("apagado por el operador")));
        assert_eq!(report.not_evaluated_rules.len(), 7);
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
            let report = evaluate(&GuardianSnapshot { routes: vec![], config: cfg });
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
}
