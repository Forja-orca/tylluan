//! `GET /api/v1/approvals` — mitad de lectura del contrato v2 «juicios pendientes».
//!
//! Une los **dos** almacenes que hoy existen por separado: grants
//! (`security::grants::list_pending`, peticiones vivas) y planes
//! (`security::grants::list_plans`, trabajo pendiente de aprobación). Sin esta
//! unión, la mitad de lo que espera criterio es invisible (un plan pendiente real
//! en producción no aparecía en ningún sitio).
//!
//! Solo lectura: no aprueba, no rechaza, no pone en duda. Las acciones llegan en
//! la segunda tanda del contrato.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use std::sync::Arc;

use crate::transport::http::auth::{current_auth_kind, current_bound_agent_id, operator_gate_allows};
use crate::transport::http::HttpState;

/// Quien mira la lista de juicios pendientes: identidad y clases de
/// la credencial autenticada, nunca del payload. Agrupado para que
/// `unify_approvals` no reciba ocho argumentos sueltos (clippy) y
/// para que cada booleano lleve su nombre en el sitio de llamada.
pub(crate) struct ApprovalViewer<'a> {
    pub requester: &'a str,
    pub operator: bool,
    pub requester_principal: Option<&'a str>,
    pub peer_writer: bool,
    pub human_operator: bool,
    pub minor_enabled: bool,
}

/// Marca cada entrada con `kind`, `can_*` y el estado, **en el servidor**.
///
/// Puro: el cliente no decide permisos y el test no necesita HTTP.
pub(crate) fn unify_approvals(
    grants: Vec<serde_json::Value>,
    plans: Vec<serde_json::Value>,
    viewer: ApprovalViewer<'_>,
) -> Vec<serde_json::Value> {
    let ApprovalViewer {
        requester,
        operator,
        requester_principal,
        peer_writer,
        human_operator,
        minor_enabled,
    } = viewer;
    // A-10: sin clase operador solo se ven los juicios propios (por
    // credencial o binding). Antes reader veía grants y planes ajenos
    // con su intent. `author_principal` se usa para filtrar y no sale.
    let is_mine = |item: &serde_json::Value| -> bool {
        if operator {
            return true;
        }
        if let Some(owner) = item.get("author_principal").and_then(|v| v.as_str())
            && !owner.is_empty()
        {
            return Some(owner) == requester_principal;
        }
        let autor = item.get("agent_id").and_then(|v| v.as_str()).unwrap_or("");
        !requester.is_empty() && autor == requester
    };
    let mut out: Vec<serde_json::Value> = Vec::new();
    for mut item in grants {
        if !is_mine(&item) {
            continue;
        }
        if let Some(obj) = item.as_object_mut() {
            obj.remove("author_principal");
            // 1.3: valores del efecto solo para quien puede aprobar
            // (el operador); el hash si viaja para ligar la aprobacion.
            if !operator {
                obj.remove("args_preview");
            }
            obj.insert("kind".into(), serde_json::json!("grant"));
            obj.insert("state".into(), serde_json::json!("pending"));
            // K-01 + A-1: un grant solo lo aprueba el operador REAL
            // humano (panel/maestro); stdio/dev-bypass no.
            obj.insert("can_approve".into(), serde_json::json!(human_operator));
            obj.insert("can_hold".into(), serde_json::json!(false));
            obj.insert("can_withdraw".into(), serde_json::json!(false));
        }
        out.push(item);
    }
    for mut item in plans {
        if !is_mine(&item) {
            continue;
        }
        let autor = item.get("agent_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let tool = item.get("tool_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let retirado_por_su_autor = !requester.is_empty() && autor == requester;
        // K-02: par solo writer+ y riesgo bajo conocido.
        let low_risk = crate::registry::tools::TOOL_METADATA
            .get(tool.as_str())
            .is_some_and(|m| m.risk_level == crate::registry::tools::RiskLevel::Low);
        // A-1: en modo menor solo aprueba el operador real humano;
        // fuera, clase operador o par writer+ de riesgo bajo no autor.
        let can_approve = if minor_enabled {
            human_operator
        } else {
            operator
                || (peer_writer && low_risk && puede_aprobar(&autor, requester, false))
        };
        if let Some(obj) = item.as_object_mut() {
            obj.remove("author_principal");
            // K-03: los valores (redactados) solo los ve quien puede
            // aprobar; el autor ya sabe lo que pidio, un tercero no.
            if !can_approve {
                obj.remove("args_preview");
            }
            obj.insert("kind".into(), serde_json::json!("plan"));
            obj.entry("state".to_string()).or_insert(serde_json::json!("pending"));
            obj.insert("can_approve".into(), serde_json::json!(can_approve));
            obj.insert("can_hold".into(), serde_json::json!(operator || peer_writer));
            obj.insert("can_withdraw".into(), serde_json::json!(retirado_por_su_autor));
        }
        out.push(item);
    }
    out
}

/// D-13: nadie aprueba su propio plan salvo el operador.
fn puede_aprobar(autor: &str, requester: &str, operator: bool) -> bool {
    if operator {
        return true;
    }
    let anonimo = |quien: &str| quien.is_empty() || quien == "anonymous";
    !(autor == requester || (anonimo(autor) && anonimo(requester)))
}

#[derive(serde::Deserialize, Default)]
pub struct ApproveRequest {
    /// `this_time` (por defecto) | `this_session` | `always_for_guild`.
    #[serde(default)]
    pub grant_level: Option<String>,
    /// Motivo para la auditoría (opcional al aprobar).
    #[serde(default)]
    pub reason: String,
    /// 1.3/K-03: hash de contenido que el aprobador vio en la lista.
    /// OBLIGATORIO al aprobar (plan o grant): sin el, 400 y nada se
    /// resuelve. Sigue Option en el tipo para dar un error en llano
    /// en vez de un 422 de deserializacion.
    #[serde(default)]
    pub expected_hash: Option<String>,
}

/// `POST /api/v1/approvals/{id}/approve`.
///
/// **Delega en `approve_action`** a propósito: ahí viven la guarda D-13
/// (autoaprobación), la ejecución del plan almacenado y la auditoría con
/// `human_intervention`. Duplicar ese camino aquí crearía dos formas de aprobar que
/// mañana discrepan.
pub async fn approve_handler(
    State(state): State<Arc<HttpState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<ApproveRequest>,
) -> impl IntoResponse {
    let Some(server_arc) = state.server.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "kernel server not initialized" })),
        )
            .into_response();
    };
    // 1.3: hash obligatorio en la puerta REST tambien (defensa en
    // profundidad: approve_action lo exige igual por MCP/intent).
    let Some(expected_hash) = req.expected_hash.as_deref()
        .map(str::trim).filter(|h| !h.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "hash_required",
                "id": id,
                "hint": "revisa el efecto en GET /api/v1/approvals y aprueba con expected_hash = su content_hash",
            })),
        )
            .into_response();
    };
    let expected_hash = expected_hash.to_string();
    let mut args = serde_json::Map::new();
    args.insert("requestId".to_string(), serde_json::json!(id));
    args.insert("approved".to_string(), serde_json::json!(true));
    args.insert(
        "grant_level".to_string(),
        serde_json::json!(req.grant_level.clone().unwrap_or_else(|| "this_time".to_string())),
    );
    if let Some(who) = current_bound_agent_id().filter(|w| !w.is_empty()) {
        args.insert("agent_id".to_string(), serde_json::json!(who));
    }
    if !req.reason.trim().is_empty() {
        args.insert("reason".to_string(), serde_json::json!(req.reason.trim()));
    }
    args.insert("expected_hash".to_string(), serde_json::json!(expected_hash));

    let server = server_arc.read().await;
    let result = server.handle_kernel_tool("approve_action", Some(args)).await;
    let text = match result {
        Ok(res) => {
            let cuerpo = res
                .content
                .iter()
                .filter_map(|c| c.as_text())
                .map(|t| t.text.clone())
                .collect::<Vec<_>>()
                .join("
");
            if res.is_error == Some(true) {
                // `self_approval` es 403, no 400: es una regla, no una petición mal formada.
                let status = if cuerpo.contains("self_approval") {
                    StatusCode::FORBIDDEN
                } else if cuerpo.contains("not found") || cuerpo.contains("not_found") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                };
                return (status, Json(serde_json::json!({ "error": cuerpo }))).into_response();
            }
            cuerpo
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("{e}") })),
            )
                .into_response();
        }
    };
    let payload: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "result": text }));
    Json(serde_json::json!({ "status": "approved", "id": id, "result": payload })).into_response()
}

#[derive(serde::Deserialize, Default)]
pub struct JudgementRequest {
    /// Motivo de la decisión. **Obligatorio en `hold`**: un «no me convence» sin
    /// motivo no sirve para volver a mirarlo.
    #[serde(default)]
    pub reason: String,
}

/// Auditoría de una decisión HTTP de juicio.
///
/// `approve` delega en `approve_action` (que ya audita); las otras tres no pasaban
/// por ahí y **no dejaban rastro** (T4361/T4391). `human_intervention` es el mismo
/// criterio que en la tool: solo credencial de clase operador cuenta como humano.
fn auditar_juicio(
    accion: &str,
    guild: &str,
    tool: &str,
    quien: &str,
    detalle: &str,
    operator: bool,
) {
    crate::transport::server::handler_do::audit::audit_or_warn(
        &format!("approvals:{accion}"),
        guild,
        tool,
        quien,
        true,
        detalle,
        0,
        operator,
    );
}

/// `POST /api/v1/approvals/{id}/reject` — descarta sin ejecutar.
pub async fn reject_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<JudgementRequest>,
) -> impl IntoResponse {
    // P1 (H-20261116): el rechazo por REST tampoco comprobaba autoría: cualquiera
    // con credencial descartaba el plan o el grant de otro. Misma compuerta que el
    // camino MCP: autor o clase operador.
    let principal = crate::transport::http::auth::Principal::capture();
    let quien = principal.bound_agent_id.clone().unwrap_or_default();
    let operator = principal.is_operator();
    if quien.is_empty() && principal.principal_key.is_none() && !operator {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "unauthenticated",
                "detail": "rechazar exige identidad: no hay credencial ligada a esta petición",
                "id": id,
            })),
        )
            .into_response();
    }
    let outcome = crate::security::grants::reject_checked_principal(&id, &quien, principal.principal_key.as_deref(), operator).await;
    let (guild, tool, kind) = match &outcome {
        crate::security::grants::JudgementOutcome::Removed { guild, tool, .. } => (
            guild.clone(),
            tool.clone(),
            if guild.is_empty() { "grant" } else { "plan" },
        ),
        crate::security::grants::JudgementOutcome::NotFound => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not_found", "id": id })),
            )
                .into_response();
        }
        crate::security::grants::JudgementOutcome::NotOwner { owner } => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "not_author",
                    "id": id,
                    "author": owner,
                    "requester": quien,
                    "detail": "solo su autor (o el token del operador) puede rechazarlo; para el autor existe withdraw",
                })),
            )
                .into_response();
        }
    };
    auditar_juicio(
        "reject",
        &guild,
        &tool,
        &quien,
        &format!("rechazado: {}", req.reason.trim()),
        operator,
    );
    tracing::info!("approvals: '{id}' rechazado por HTTP — {}", req.reason.trim());
    Json(serde_json::json!({
        "status": "rejected",
        "kind": kind,
        "reason": req.reason.trim(),
    }))
    .into_response()
}

/// `POST /api/v1/approvals/{id}/hold` — deja el plan **en duda**, sin consumirlo.
///
/// Jose 2026-11-15: dudar es una decisión, no un error. `reason` obligatorio.
pub async fn hold_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<JudgementRequest>,
) -> impl IntoResponse {
    let reason = req.reason.trim().to_string();
    if reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "hold_requires_reason",
                "detail": "escribe qué falta para poder juzgar esta acción",
                "id": id,
            })),
        )
            .into_response();
    }
    {
        let principal = crate::transport::http::auth::Principal::capture();
        let acl = crate::transport::http::auth::principal::load_acl().await;
        if !crate::transport::http::auth::MinClass::AgentWrite.allows(&principal, &acl) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "access_denied", "id": id })),
            )
                .into_response();
        }
    }
    if crate::security::grants::hold_plan(&id, &reason).await {
        let quien = current_bound_agent_id().unwrap_or_default();
        let (guild, tool, autoria) = match crate::security::grants::get_plan(&id).await {
            Some(p) => (p.guild, p.tool, p.agent_id),
            None => ("plan".to_string(), "plan".to_string(), String::new()),
        };
        auditar_juicio(
            "hold",
            &guild,
            &tool,
            &quien,
            &format!("en duda (autor: {autoria}): {reason}"),
            operator_gate_allows(current_auth_kind()),
        );
        return Json(serde_json::json!({
            "status": "held",
            "id": id,
            "reason": reason,
            "note": "el plan sigue pendiente: no se ha ejecutado ni rechazado",
        }))
        .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "not_found", "id": id })),
    )
        .into_response()
}

/// `POST /api/v1/approvals/{id}/withdraw` — el autor retira su propio plan.
pub async fn withdraw_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<JudgementRequest>,
) -> impl IntoResponse {
    let Some(plan) = crate::security::grants::get_plan(&id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not_found", "id": id })),
        )
            .into_response();
    };
    // T4361: sin identidad NO se retira nada. Antes `!quien.is_empty() && …` hacía
    // que una petición sin identidad se saltara la comprobación de autor.
    let principal = crate::transport::http::auth::Principal::capture();
    let quien_opt = principal
        .bound_agent_id
        .clone()
        .filter(|w| !w.trim().is_empty());
    let is_author = plan.agent_id == quien_opt.as_deref().unwrap_or("")
        || (plan.author_principal.is_some()
            && plan.author_principal == principal.principal_key);
    let quien = quien_opt.unwrap_or_else(|| principal.canonical_agent_id());
    if principal.principal_key.is_none() && !principal.is_operator() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "unauthenticated",
                "detail": "retirar un plan exige identidad: no hay credencial ligada a esta petición",
                "id": id,
            })),
        )
            .into_response();
    };
    if !is_author {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "not_author",
                "id": id,
                "author": plan.agent_id,
                "requester": quien,
                "detail": "solo el autor retira su propio plan; para el resto existe hold o reject",
            })),
        )
            .into_response();
    }
    if crate::security::grants::withdraw_plan(&id).await {
        auditar_juicio(
            "withdraw",
            &plan.guild,
            &plan.tool,
            &quien,
            &format!("retirado por su autor: {}", req.reason.trim()),
            operator_gate_allows(current_auth_kind()),
        );
        return Json(serde_json::json!({
            "status": "withdrawn",
            "id": id,
            "reason": req.reason.trim(),
        }))
        .into_response();
    }
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({ "error": "already_resolved", "id": id })),
    )
        .into_response()
}

/// `GET /api/v1/approvals`
pub async fn list_approvals_handler(State(_state): State<Arc<HttpState>>) -> impl IntoResponse {
    let principal = crate::transport::http::auth::Principal::capture();
    let requester = principal.bound_agent_id.clone().unwrap_or_default();
    let operator = principal.is_operator();
    let acl = crate::transport::http::auth::principal::load_acl().await;
    let peer_writer = crate::transport::http::auth::MinClass::AgentWrite.allows(&principal, &acl);
    let grants = crate::security::grants::list_pending().await;
    let plans = crate::security::grants::list_plans().await;
    let approvals = unify_approvals(
        grants,
        plans,
        ApprovalViewer {
            requester: &requester,
            operator,
            requester_principal: principal.principal_key.as_deref(),
            peer_writer,
            human_operator: principal.is_human_operator(),
            minor_enabled: crate::security::minor_mode::enabled(),
        },
    );
    Json(serde_json::json!({
        "approvals": approvals,
        "count": approvals.len(),
        "judgement": crate::security::grants::judgement_counters(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(agent: &str) -> serde_json::Value {
        serde_json::json!({"id": "g1", "guild": "fs", "tool_name": "write", "agent_id": agent})
    }

    fn viewer<'a>(
        requester: &'a str,
        operator: bool,
        peer_writer: bool,
        human_operator: bool,
        minor_enabled: bool,
    ) -> ApprovalViewer<'a> {
        ApprovalViewer {
            requester,
            operator,
            requester_principal: None,
            peer_writer,
            human_operator,
            minor_enabled,
        }
    }

    fn plan(agent: &str) -> serde_json::Value {
        serde_json::json!({"id": "p1", "guild": "bash", "tool_name": "run", "agent_id": agent, "state": "pending"})
    }

    /// Los dos almacenes salen en la misma lista, cada uno con su `kind`.
    #[test]
    fn une_grants_y_planes_con_su_kind() {
        let out = unify_approvals(vec![grant("a")], vec![plan("a")], viewer("b", true, false, true, false));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["kind"], "grant");
        assert_eq!(out[1]["kind"], "plan");
        // hold solo existe para planes: un grant no anuncia una accion que fallaria.
        assert_eq!(out[0]["can_hold"], false);
        assert_eq!(out[1]["can_hold"], true);
    }

    /// D-13 en la respuesta: el autor de un plan no puede aprobarlo…
    #[test]
    fn el_autor_no_puede_aprobar_su_plan() {
        let out = unify_approvals(vec![], vec![plan("deep")], viewer("deep", false, true, false, false));
        assert_eq!(out[0]["can_approve"], false);
        // …pero sí puede ponerlo en duda y retirarlo.
        assert_eq!(out[0]["can_hold"], true);
        assert_eq!(out[0]["can_withdraw"], true);
    }

    /// …ni un agente anónimo sobre otro anónimo (misma regla que aprobar).
    #[test]
    fn anonimo_sobre_anonimo_tampoco() {
        let out = unify_approvals(vec![], vec![plan("anonymous")], viewer("anonymous", false, true, false, false));
        assert_eq!(out[0]["can_approve"], false);
    }

    /// El operador sí puede aprobar lo suyo.
    #[test]
    fn el_operador_puede_aprobar_lo_suyo() {
        let out = unify_approvals(vec![], vec![plan("deep")], viewer("deep", true, false, true, false));
        assert_eq!(out[0]["can_approve"], true);
    }

    /// A-1: stdio/dev (operator=true, human=false) no ve can_approve
    /// en grants ni en planes con modo menor; el humano sí.
    #[test]
    fn a1_stdio_no_puede_aprobar_en_modo_menor_ni_grants() {
        let out = unify_approvals(vec![grant("a")], vec![plan("a")], viewer("b", true, true, false, true));
        assert_eq!(out[0]["can_approve"], false, "grant: stdio/dev no concede");
        assert_eq!(out[1]["can_approve"], false, "plan en modo menor: solo humano");
        let out = unify_approvals(vec![grant("a")], vec![plan("a")], viewer("b", true, false, true, true));
        assert_eq!(out[0]["can_approve"], true);
        assert_eq!(out[1]["can_approve"], true);
    }

    /// `withdraw` es solo para el autor (un tercero ve false).
    #[test]
    fn withdraw_solo_para_el_autor() {
        let out = unify_approvals(vec![], vec![plan("deep")], viewer("buffy", true, false, true, false));
        assert_eq!(out[0]["can_withdraw"], false);
        assert_eq!(out[0]["can_approve"], true, "un plan ajeno sí se puede aprobar");
    }
}
