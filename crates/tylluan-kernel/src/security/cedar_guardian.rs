//! Oleada 2 bloque 3 — guardian Cedar (Apache-2.0, cedar-policy/cedar).
//!
//! Segundo motor del guardian del doctor: las 12 reglas evaluadas se
//! expresan tambien como politicas Cedar `forbid` sobre los mismos
//! hechos de la foto, y se cruzan con el motor Rust de
//! [`super::guardian`] (oleada 3 bloque A: G-03..G-05 y G-08..G-11
//! entraron con hechos reales; Cedar deriva sus conjuntos de forma
//! independiente, asi que una discrepancia entre motores se nombra).
//!
//! **El peligro que este wrapper cierra:** Cedar evalua con
//! *skip-on-error* — una politica que da error al evaluar (atributo
//! ausente, tipo incorrecto) se salta en silencio y la decision sigue
//! con las demas. En un `forbid` eso es fail-open: la regla que debia
//! denegar no corrio y el resultado puede ser `Allow`. Aqui todo error
//! de evaluacion se convierte en `not_evaluated` nombrado + decision
//! `Deny` + linea de auditoria. Nunca verde en silencio.
//!
//! Interruptor del operador: `[security.guardian_cedar] mode`
//! (`enforce` por defecto / `observe` / `off`), ver
//! `config::GuardianCedarConfig`. En `observe` los errores se auditan
//! pero no degradan; en `off` Cedar no corre y el informe lo nombra.
//! El uso normal no se bloquea: esto solo juzga la foto del doctor,
//! no peticiones de agentes.

use std::collections::BTreeMap;
use std::str::FromStr;

use cedar_policy::{
    Authorizer, Context, Decision, Entities, EntityUid, PolicySet, Request, RestrictedExpression,
};
use serde::Serialize;

use super::guardian::{destruction_within_window, ConfigFacts, GuardianSnapshot, RouteFact};

/// Modo del guardian Cedar, decision del operador en config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CedarMode {
    /// Error/discrepancia de Cedar degrada el doctor (default seguro).
    Enforce,
    /// Cedar evalua y audita, pero no degrada.
    Observe,
    /// Cedar no corre; el informe lo nombra.
    Off,
}

impl CedarMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            CedarMode::Enforce => "enforce",
            CedarMode::Observe => "observe",
            CedarMode::Off => "off",
        }
    }

    /// Valor desconocido = `enforce` (default seguro), nunca aceptado en
    /// silencio: el llamante nombra el modo efectivo en el informe.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "observe" => CedarMode::Observe,
            "off" => CedarMode::Off,
            _ => CedarMode::Enforce,
        }
    }
}

/// Resultado de evaluar un conjunto de politicas Cedar con el wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CedarEvaluation {
    /// Decision del wrapper: `Deny` si Cedar denego **o** si alguna
    /// politica dio error (not_evaluated), aunque Cedar en crudo dijera
    /// `Allow` por skip-on-error.
    pub decision: Decision,
    /// Decision cruda de Cedar, para auditoria y tests dorados.
    pub raw_decision: Decision,
    /// Errores de evaluacion, uno por politica que no se pudo evaluar.
    pub errors: Vec<String>,
    /// Ids de las politicas determinantes segun Cedar.
    pub reasons: Vec<String>,
}

impl CedarEvaluation {
    pub fn allowed(&self) -> bool {
        self.decision == Decision::Allow && self.errors.is_empty()
    }
    /// `true` si alguna politica no se evaluo: el llamante debe nombrarla
    /// `not_evaluated`, nunca darla por verde.
    pub fn not_evaluated(&self) -> bool {
        !self.errors.is_empty()
    }
}

fn guardian_request(context: Context) -> Result<Request, String> {
    let principal = EntityUid::from_str("Guardian::\"kernel\"").map_err(|e| e.to_string())?;
    let action = EntityUid::from_str("Action::\"evaluate\"").map_err(|e| e.to_string())?;
    let resource = EntityUid::from_str("Snapshot::\"doctor\"").map_err(|e| e.to_string())?;
    Request::new(principal, action, resource, context, None).map_err(|e| e.to_string())
}

/// Evalua politicas Cedar con el wrapper fail-closed.
///
/// - Error de parseo del conjunto = `not_evaluated` + `Deny` auditado.
/// - Error de evaluacion de cualquier politica (el skip-on-error de
///   Cedar) = `not_evaluated` + `Deny` auditado, aunque el crudo sea
///   `Allow`. Este es el caso dorado forbid-con-error.
/// - Sin errores, manda la decision de Cedar.
pub fn evaluate_policy_source(
    source: &str,
    context_pairs: Vec<(String, RestrictedExpression)>,
) -> CedarEvaluation {
    let deny_not_evaluated = |errors: Vec<String>| {
        for error in &errors {
            tracing::warn!(
                target: "tylluan::guardian::cedar",
                error = %error,
                "guardian Cedar: politica no evaluada -> Deny auditado (nunca verde en silencio)"
            );
        }
        CedarEvaluation {
            decision: Decision::Deny,
            raw_decision: Decision::Deny,
            errors,
            reasons: Vec::new(),
        }
    };

    let policy_set = match PolicySet::from_str(source) {
        Ok(set) => set,
        Err(e) => return deny_not_evaluated(vec![format!("parseo de politicas Cedar: {e}")]),
    };
    let context = match Context::from_pairs(context_pairs) {
        Ok(context) => context,
        Err(e) => return deny_not_evaluated(vec![format!("contexto Cedar: {e}")]),
    };
    let request = match guardian_request(context) {
        Ok(request) => request,
        Err(e) => return deny_not_evaluated(vec![format!("peticion Cedar: {e}")]),
    };

    let response = Authorizer::new().is_authorized(&request, &policy_set, &Entities::empty());
    let raw_decision = response.decision();
    let reasons: Vec<String> = response
        .diagnostics()
        .reason()
        .map(|id| id.to_string())
        .collect();
    let errors: Vec<String> = response
        .diagnostics()
        .errors()
        .map(|e| e.to_string()) // el Display de Cedar ya nombra la politica
        .collect();

    if errors.is_empty() {
        CedarEvaluation { decision: raw_decision, raw_decision, errors, reasons }
    } else {
        // Skip-on-error de Cedar: la politica que erro no conto. Si era
        // un forbid, el Allow crudo es fail-open. Se deniega y se audita.
        let mut evaluation = deny_not_evaluated(errors);
        evaluation.raw_decision = raw_decision;
        evaluation.reasons = reasons;
        evaluation
    }
}

/// Veredicto Cedar para una regla del catalogo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CedarRuleVerdict {
    /// La regla corrio y no se disparo.
    Clean,
    /// La regla corrio y su `forbid` se disparo.
    Triggered,
    /// La regla no se pudo evaluar: nombrada, nunca verde.
    NotEvaluated { errors: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CedarRuleOutcome {
    pub rule: String,
    pub verdict: CedarRuleVerdict,
}

/// Resultado completo del segundo motor sobre una foto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CedarGuardianOutcome {
    pub mode: CedarMode,
    pub rules: Vec<CedarRuleOutcome>,
    /// Lineas de auditoria (errores, modo off/observe). Van al informe
    /// del doctor y al log; nunca se tragan en silencio.
    pub audit: Vec<String>,
}

/// Politicas Cedar de las reglas evaluadas. Cada regla se evalua en su
/// propio conjunto (permit base + su forbid) para que un error se
/// atribuya a su regla sin ambiguedad de ids posicionales de Cedar.
const RULE_POLICIES: &[(&str, &str)] = &[
    (
        "G-01",
        "forbid(principal, action, resource) when { context.config_readable && context.trust_agent_id_header };",
    ),
    (
        "G-02",
        "forbid(principal, action, resource) when { !context.mutating_unclassified.isEmpty() || !context.mutating_public_sin_auth.isEmpty() || !context.mutating_insuficiente_sin_puerta.isEmpty() };",
    ),
    (
        "G-06",
        "forbid(principal, action, resource) when { !context.rutas_duplicadas.isEmpty() };",
    ),
    (
        "G-07",
        "forbid(principal, action, resource) when { !context.config_readable || !context.rutas_malformadas.isEmpty() || !context.clases_desconocidas.isEmpty() || !context.fuentes_ilegibles.isEmpty() };",
    ),
    (
        "G-12",
        "forbid(principal, action, resource) when { context.config_readable && (context.dev_mode || context.oauth_remembered_consent || !context.capabilities_enforce || context.allow_query_token || context.expose_guild_tools) };",
    ),
    (
        "G-03",
        "forbid(principal, action, resource) when { !context.acciones_no_confiables_sin_aprobacion.isEmpty() };",
    ),
    (
        "G-04",
        "forbid(principal, action, resource) when { !context.usos_fuera_de_declarado.isEmpty() };",
    ),
    (
        "G-05",
        "forbid(principal, action, resource) when { context.diario_roto };",
    ),
    (
        "G-08",
        "forbid(principal, action, resource) when { !context.tools_sin_reconsentimiento.isEmpty() };",
    ),
    (
        "G-09",
        "forbid(principal, action, resource) when { !context.egress_con_secreto.isEmpty() };",
    ),
    (
        "G-10",
        "forbid(principal, action, resource) when { !context.destrucciones_sin_vuelta.isEmpty() };",
    ),
    (
        "G-11",
        "forbid(principal, action, resource) when { !context.pares_con_replica_indebida.isEmpty() };",
    ),
];

const PERMIT_BASE: &str = "permit(principal, action, resource);";

fn norm(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

const MUTATING: &[&str] = &["POST", "PUT", "PATCH", "DELETE", "*"];
const KNOWN_CLASSES: &[&str] = &["public", "authenticated", "agent_read", "agent_write", "operator", "human_operator"];

/// Hechos de la foto como contexto Cedar. La clasificacion de rutas se
/// deriva aqui de forma independiente del motor Rust a proposito: si
/// los dos motores discrepan, el cruce lo nombra (ver guardian.rs).
fn context_pairs(snapshot: &GuardianSnapshot) -> Vec<(String, RestrictedExpression)> {
    let cfg: &ConfigFacts = &snapshot.config;

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for route in &snapshot.routes {
        *seen
            .entry(format!("{} {}", route.method.trim().to_ascii_uppercase(), route.path.trim()))
            .or_default() += 1;
    }
    let duplicadas: Vec<String> = seen
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(subject, _)| subject.clone())
        .collect();

    let mut unclassified = Vec::new();
    let mut public_sin_auth = Vec::new();
    let mut insuficiente_sin_puerta = Vec::new();
    let mut malformadas = Vec::new();
    let mut clases_desconocidas = Vec::new();
    for route in &snapshot.routes {
        classify_route(
            route,
            &mut unclassified,
            &mut public_sin_auth,
            &mut insuficiente_sin_puerta,
            &mut malformadas,
            &mut clases_desconocidas,
        );
    }

    // Oleada 3: conjuntos derivados de forma independiente del motor
    // Rust (misma foto, otra derivacion; la discrepancia se nombra).
    let acciones_sin_aprobacion: Vec<String> = snapshot
        .actions
        .iter()
        .filter(|a| a.untrusted_source && a.external)
        .filter(|a| {
            let approval = a.approval.as_deref().map(str::trim).filter(|s| !s.is_empty());
            approval.is_none()
                || matches!((approval, a.content_hash.as_deref()), (Some(x), Some(y)) if x != y)
        })
        .map(|a| a.subject.clone())
        .collect();
    let usos_fuera: Vec<String> = snapshot
        .tool_uses
        .iter()
        .filter(|u| {
            let declared: Vec<String> = u.declared.iter().map(|c| norm(c)).collect();
            u.used.iter().any(|c| !declared.contains(&norm(c)))
        })
        .map(|u| u.subject.clone())
        .collect();
    let diario_roto = snapshot.journal.as_ref().is_some_and(|j| {
        j.error.is_some() || !j.hash_inconsistent.is_empty() || !j.link_breaks.is_empty()
    });
    let tools_sin_reconsentimiento: Vec<String> = snapshot
        .tool_consents
        .iter()
        .filter(|c| c.active)
        .filter(|c| {
            c.approved_fingerprint.as_deref().map(str::trim).filter(|s| !s.is_empty())
                != Some(c.current_fingerprint.trim())
        })
        .map(|c| c.subject.clone())
        .collect();
    let egress_con_secreto: Vec<String> = snapshot
        .egress
        .iter()
        .filter(|e| e.external && e.secret_present && !e.redacted)
        .map(|e| e.subject.clone())
        .collect();
    let destrucciones_sin_vuelta: Vec<String> = snapshot
        .destructions
        .iter()
        .filter(|d| {
            d.irreversible
                && !d.backup_before
                && !d.approval_present
                && destruction_within_window(d, snapshot.now_unix)
        })
        .map(|d| d.subject.clone())
        .collect();
    let mut pares_indebidos: Vec<String> = snapshot
        .peers
        .iter()
        .filter(|p| {
            p.send_spaces
                .iter()
                .chain(p.receive_spaces.iter())
                .any(|s| s.trim() == "default" || s.contains('*'))
                || (!p.approved
                    && (!p.send_spaces.is_empty()
                        || !p.receive_spaces.is_empty()
                        || !p.dispatch_allow.is_empty()))
        })
        .map(|p| p.name.clone())
        .collect();
    if let Some(circle) = &snapshot.circle
        && circle.enabled
    {
        for member in &circle.members {
            let peer = snapshot.peers.iter().find(|p| p.name == member.peer);
            let effective = peer.is_some_and(|p| {
                p.send_spaces
                    .iter()
                    .chain(p.receive_spaces.iter())
                    .any(|s| circle.shared_spaces.contains(s))
                    || !p.dispatch_allow.is_empty()
            });
            let bindings = circle
                .members
                .iter()
                .filter(|m| m.peer == member.peer)
                .count();
            if ((member.revoked || member.expired) && effective)
                || (bindings > 1 && effective)
                || (!circle.shared_spaces.is_empty()
                    && peer.is_none_or(|p| !p.approved))
            {
                pares_indebidos.push(member.name.clone());
            }
        }
}

    let bool_pair = |name: &str, value: bool| (name.to_string(), RestrictedExpression::new_bool(value));
    let set_pair = |name: &str, values: Vec<String>| {
        (
            name.to_string(),
            RestrictedExpression::new_set(values.into_iter().map(RestrictedExpression::new_string)),
        )
    };
    vec![
        bool_pair("config_readable", cfg.readable),
        bool_pair("trust_agent_id_header", cfg.trust_agent_id_header),
        bool_pair("dev_mode", cfg.dev_mode),
        bool_pair("host_loopback", cfg.host_loopback),
        bool_pair("oauth_remembered_consent", cfg.oauth_remembered_consent),
        bool_pair("capabilities_enforce", cfg.capabilities_enforce),
        bool_pair("expose_guild_tools", cfg.expose_guild_tools),
        bool_pair("allow_query_token", cfg.allow_query_token),
        set_pair("mutating_unclassified", unclassified),
        set_pair("mutating_public_sin_auth", public_sin_auth),
        set_pair("mutating_insuficiente_sin_puerta", insuficiente_sin_puerta),
        set_pair("rutas_duplicadas", duplicadas),
        set_pair("rutas_malformadas", malformadas),
        set_pair("clases_desconocidas", clases_desconocidas),
        set_pair("fuentes_ilegibles", snapshot.unreadable_sources.clone()),
        set_pair("acciones_no_confiables_sin_aprobacion", acciones_sin_aprobacion),
        set_pair("usos_fuera_de_declarado", usos_fuera),
        bool_pair("diario_roto", diario_roto),
        set_pair("tools_sin_reconsentimiento", tools_sin_reconsentimiento),
        set_pair("egress_con_secreto", egress_con_secreto),
        set_pair("destrucciones_sin_vuelta", destrucciones_sin_vuelta),
        set_pair("pares_con_replica_indebida", pares_indebidos),
    ]
}

#[allow(clippy::too_many_arguments)]
fn classify_route(
    route: &RouteFact,
    unclassified: &mut Vec<String>,
    public_sin_auth: &mut Vec<String>,
    insuficiente_sin_puerta: &mut Vec<String>,
    malformadas: &mut Vec<String>,
    clases_desconocidas: &mut Vec<String>,
) {
    let method = route.method.trim().to_ascii_uppercase();
    let subject = format!("{method} {}", route.path.trim());
    if method.is_empty() || route.path.trim().is_empty() {
        malformadas.push(subject);
        return;
    }
    if !MUTATING.contains(&method.as_str()) {
        return;
    }
    let class = route.class.as_deref().map(norm).filter(|c| !c.is_empty());
    match class.as_deref() {
        None => unclassified.push(subject),
        Some(c) if !KNOWN_CLASSES.contains(&c) => clases_desconocidas.push(subject),
        Some("agent_write") | Some("operator") | Some("human_operator") => {}
        Some("public") => {
            if route.own_auth.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                public_sin_auth.push(subject);
            }
        }
        Some(_) => {
            if route.inner_gate.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                insuficiente_sin_puerta.push(subject);
            }
        }
    }
}

/// Evalua la foto con Cedar segun el modo del operador. En `off` no se
/// evalua nada y la auditoria lo nombra; las reglas quedan sin veredicto
/// Cedar (el informe las sigue nombrando por el catalogo).
pub fn evaluate_snapshot(snapshot: &GuardianSnapshot, mode: CedarMode) -> CedarGuardianOutcome {
    if mode == CedarMode::Off {
        let audit = vec![
            "guardian Cedar apagado por el operador ([security.guardian_cedar] mode = \"off\"): \
             las reglas se evaluan solo con el motor Rust y las no evaluadas se nombran"
                .to_string(),
        ];
        tracing::warn!(target: "tylluan::guardian::cedar", "{}", audit[0]);
        return CedarGuardianOutcome { mode, rules: Vec::new(), audit };
    }

    let pairs = context_pairs(snapshot);
    let mut rules = Vec::new();
    let mut audit = Vec::new();
    for (rule_id, forbid) in RULE_POLICIES {
        let source = format!("{PERMIT_BASE}\n{forbid}");
        let evaluation = evaluate_policy_source(&source, pairs.clone());
        let verdict = if evaluation.not_evaluated() {
            for error in &evaluation.errors {
                audit.push(format!(
                    "{rule_id} not_evaluated en Cedar ({error}): Deny auditado, nunca verde en silencio"
                ));
            }
            CedarRuleVerdict::NotEvaluated { errors: evaluation.errors }
        } else if evaluation.decision == Decision::Deny {
            CedarRuleVerdict::Triggered
        } else {
            CedarRuleVerdict::Clean
        };
        rules.push(CedarRuleOutcome { rule: (*rule_id).to_string(), verdict });
    }
    CedarGuardianOutcome { mode, rules, audit }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::guardian::{ConfigFacts, GuardianSnapshot, RouteFact};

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

    /// DORADO forbid-con-error: el forbid accede a un atributo ausente.
    /// Cedar en crudo lo salta (skip-on-error) y permite; el wrapper
    /// deniega, lo nombra not_evaluated y lo audita. Si este test se
    /// pone rojo, el guardian volvio a ser fail-open.
    #[test]
    fn dorado_forbid_con_error_no_es_allow() {
        let source = "\
            permit(principal, action, resource);\n\
            forbid(principal, action, resource) when { context.atributo_que_no_existe };";
        let evaluation = evaluate_policy_source(source, vec![]);
        assert_eq!(
            evaluation.raw_decision,
            Decision::Allow,
            "premisa del dorado: Cedar crudo salta el forbid que erra y permite"
        );
        assert_eq!(evaluation.decision, Decision::Deny, "el wrapper deniega");
        assert!(evaluation.not_evaluated(), "y lo nombra not_evaluated");
        assert!(!evaluation.allowed());
        assert_eq!(evaluation.errors.len(), 1, "{:?}", evaluation.errors);
    }

    /// DORADO error de tipos en el forbid: comparar un Bool con texto.
    #[test]
    fn dorado_forbid_con_error_de_tipos_no_es_allow() {
        let source = "\
            permit(principal, action, resource);\n\
            forbid(principal, action, resource) when { context.dev_mode > \"si\" };";
        let pairs = vec![("dev_mode".to_string(), RestrictedExpression::new_bool(true))];
        let evaluation = evaluate_policy_source(source, pairs);
        assert_eq!(evaluation.decision, Decision::Deny);
        assert!(evaluation.not_evaluated(), "{:?}", evaluation.errors);
    }

    /// DORADO permit-con-error sin forbid: tampoco verde en silencio.
    /// (Cedar denegaria por defecto; el wrapper ademas lo nombra.)
    #[test]
    fn dorado_permit_con_error_es_not_evaluated() {
        let source =
            "permit(principal, action, resource) when { context.atributo_que_no_existe };";
        let evaluation = evaluate_policy_source(source, vec![]);
        assert_eq!(evaluation.decision, Decision::Deny);
        assert!(evaluation.not_evaluated());
    }

    /// Politica que no parsea: not_evaluated + Deny, no panic ni Allow.
    #[test]
    fn politica_ilegible_es_not_evaluated_deny() {
        let evaluation = evaluate_policy_source("esto no es cedar", vec![]);
        assert_eq!(evaluation.decision, Decision::Deny);
        assert!(evaluation.not_evaluated());
    }

    /// Control legitimo: foto limpia = las 12 reglas limpias, cero
    /// errores. El uso normal no se bloquea.
    #[test]
    fn foto_limpia_doce_reglas_limpias() {
        let snapshot = GuardianSnapshot {
            routes: vec![
                route("GET", "/health", Some("public")),
                route("POST", "/api/v1/approvals/{id}/approve", Some("operator")),
            ],
            config: clean_config(),
            ..Default::default()
        };
        let outcome = evaluate_snapshot(&snapshot, CedarMode::Enforce);
        assert_eq!(outcome.rules.len(), 12);
        assert!(
            outcome.rules.iter().all(|r| r.verdict == CedarRuleVerdict::Clean),
            "{:?}",
            outcome.rules
        );
        assert!(outcome.audit.is_empty());
    }

    /// Cada regla evaluada se dispara con su hecho y solo ella.
    #[test]
    fn cada_regla_se_dispara_con_su_hecho() {
        // G-01
        let mut cfg = clean_config();
        cfg.trust_agent_id_header = true;
        let outcome = evaluate_snapshot(
            &GuardianSnapshot { routes: vec![], config: cfg, ..Default::default() },
            CedarMode::Enforce,
        );
        assert_eq!(outcome.rules[0].verdict, CedarRuleVerdict::Triggered);
        assert!(outcome.rules[1..].iter().all(|r| r.verdict == CedarRuleVerdict::Clean));

        // G-02 + G-06 + G-07 (clase desconocida) a la vez
        let snapshot = GuardianSnapshot {
            routes: vec![
                route("POST", "/api/v1/nueva", None),
                route("POST", "/api/v1/nueva", None),
                route("POST", "/api/v1/rara", Some("superadmin")),
            ],
            config: clean_config(),
            ..Default::default()
        };
        let outcome = evaluate_snapshot(&snapshot, CedarMode::Enforce);
        let verdict = |id: &str| {
            outcome.rules.iter().find(|r| r.rule == id).map(|r| &r.verdict).unwrap()
        };
        assert_eq!(verdict("G-01"), &CedarRuleVerdict::Clean);
        assert_eq!(verdict("G-02"), &CedarRuleVerdict::Triggered);
        assert_eq!(verdict("G-06"), &CedarRuleVerdict::Triggered);
        assert_eq!(verdict("G-07"), &CedarRuleVerdict::Triggered);
        assert_eq!(verdict("G-12"), &CedarRuleVerdict::Clean);

        // G-12 y config ilegible (G-07 sin arrastrar G-12: los booleanos
        // por defecto no deben disparar deriva si no se pudo leer)
        let outcome = evaluate_snapshot(
            &GuardianSnapshot {
                routes: vec![],
                config: ConfigFacts { readable: false, cedar_mode: "enforce".into(), ..Default::default() },
                ..Default::default()
            },
            CedarMode::Enforce,
        );
        let verdict = |id: &str| {
            outcome.rules.iter().find(|r| r.rule == id).map(|r| &r.verdict).unwrap()
        };
        assert_eq!(verdict("G-07"), &CedarRuleVerdict::Triggered);
        assert_eq!(verdict("G-12"), &CedarRuleVerdict::Clean);
        assert_eq!(verdict("G-01"), &CedarRuleVerdict::Clean);
    }

    /// Interruptor del operador: off no evalua y lo nombra; un valor
    /// desconocido cae al default seguro enforce.
    #[test]
    fn interruptor_del_operador_off_y_desconocido() {
        let snapshot = GuardianSnapshot { routes: vec![], config: clean_config(), ..Default::default() };
        let outcome = evaluate_snapshot(&snapshot, CedarMode::Off);
        assert!(outcome.rules.is_empty());
        assert_eq!(outcome.audit.len(), 1);
        assert!(outcome.audit[0].contains("apagado por el operador"));
        assert_eq!(CedarMode::parse("off"), CedarMode::Off);
        assert_eq!(CedarMode::parse("observe"), CedarMode::Observe);
        assert_eq!(CedarMode::parse("enforce"), CedarMode::Enforce);
        assert_eq!(CedarMode::parse("lo-que-sea"), CedarMode::Enforce);
        assert_eq!(CedarMode::parse(""), CedarMode::Enforce);
    }
}
