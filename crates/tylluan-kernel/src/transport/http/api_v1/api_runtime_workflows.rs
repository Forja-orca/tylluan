//! E2.2 CRUD solo-humano del Runtime (cap. D s5.2/s14): perfiles,
//! puestos y workflows, validate en seco, export/import. Escribir es
//! del operador humano (panel o token maestro); dev-bypass, interno y
//! credenciales de agente reciben 403 operator_only aunque la ruta sea
//! clase Operador. Un puesto lo ocupa un agente completo con su arnes
//! por MCP/REST: Tylluan coordina y registra, no lo ejecuta.

use axum::{Json, extract::{Path, State}, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::config::WorkflowsConfig;
use crate::runtime_workflows::crud::{self, CrudError, PostWrite, WorkflowExport};
use crate::runtime_workflows::{ArchiveMode, ProfileDef, ValidationOptions, WorkflowDef,
    HARNESS_LIMIT_NOTE_EN, HARNESS_LIMIT_NOTE_ES, WORKFLOW_SWITCHES};
use crate::transport::http::auth::Principal;
use crate::transport::http::HttpState;

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_secs() as i64
}
fn cfg() -> WorkflowsConfig { crate::config::TylluanConfig::workflows_or_default() }
fn opts(c: &WorkflowsConfig) -> ValidationOptions {
    ValidationOptions { strict_separation_same_agent: c.strict_separation_same_agent,
        allow_bounded_cycles: c.allow_bounded_cycles,
        human_terminal_required: c.human_terminal_required,
        max_nodes: c.max_nodes, max_edges: c.max_edges }
}
fn err(status: StatusCode, code: &str, message: String) -> axum::response::Response {
    (status, Json(json!({"error": {"code": code, "message": message, "details": []}})))
        .into_response()
}
fn crud_err(e: CrudError) -> axum::response::Response {
    let status = match &e {
        CrudError::NotFound(_) => StatusCode::NOT_FOUND,
        CrudError::AlreadyExists(_) | CrudError::VersionConflict(_)
        | CrudError::InUse(_) | CrudError::BuiltinReadonly => StatusCode::CONFLICT,
        CrudError::Validation(_) => StatusCode::UNPROCESSABLE_ENTITY,
        CrudError::Invalid(_) => StatusCode::BAD_REQUEST,
        CrudError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let details = match &e {
        CrudError::Validation(r) => serde_json::to_value(&r.errors).unwrap_or_default(),
        CrudError::InUse(list) => json!(list),
        CrudError::VersionConflict(v) => json!([{"current_version": v}]),
        _ => json!([]),
    };
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        tracing::error!("runtime-workflows internal error: {e}");
    }
    (status, Json(json!({"error": {"code": e.code(), "message": e.to_string(),
        "details": details}}))).into_response()
}

/// Guarda solo-humano + interruptor enabled. Devuelve el actor o la
/// respuesta de error ya construida.
fn human_guard() -> Result<String, Box<axum::response::Response>> {
    let principal = Principal::capture();
    if !principal.is_human_operator() {
        return Err(Box::new(err(StatusCode::FORBIDDEN, "operator_only",
            "Solo el operador humano (panel o token maestro) puede hacer esto; un agente, el dev-bypass o el contexto interno no.".into())));
    }
    if !cfg().enabled {
        return Err(Box::new(err(StatusCode::SERVICE_UNAVAILABLE, "runtime_disabled",
            "El Runtime esta apagado por el interruptor del operador (workflows.enabled).".into())));
    }
    Ok(principal.operator_id())
}
fn enabled_guard() -> Result<(), Box<axum::response::Response>> {
    if cfg().enabled { Ok(()) } else {
        Err(Box::new(err(StatusCode::SERVICE_UNAVAILABLE, "runtime_disabled",
            "El Runtime esta apagado por el interruptor del operador (workflows.enabled).".into())))
    }
}

// ── Interruptores ───────────────────────────────────────────────────────

/// GET /runtime/config: interruptores con valor efectivo, defecto,
/// control en pantalla y limite honesto del arnes. Visible aun con
/// enabled=false para poder diagnosticar; cambiarlos es en Ajustes
/// (config/edit solo-humano para workflows.*).
pub async fn runtime_config_handler() -> axum::response::Response {
    let principal = Principal::capture();
    if !principal.is_human_operator() {
        return err(StatusCode::FORBIDDEN, "operator_only",
            "Solo el operador humano ve los interruptores del Runtime.".into());
    }
    let effective = serde_json::to_value(cfg()).unwrap_or_default();
    let switches: Vec<_> = WORKFLOW_SWITCHES.iter().map(|s| json!({
        "key": format!("workflows.{}", s.key), "label_es": s.label_es,
        "label_en": s.label_en, "value": effective[s.key],
        "default": serde_json::from_str::<serde_json::Value>(s.default_json).unwrap_or_default(),
        "screen_control": s.screen_control, "note_es": s.note_es,
        "origin": "tylluan.toml [workflows]",
    })).collect();
    (StatusCode::OK, Json(json!({
        "switches": switches,
        "harness_limit_es": HARNESS_LIMIT_NOTE_ES,
        "harness_limit_en": HARNESS_LIMIT_NOTE_EN,
    }))).into_response()
}

// ── Perfiles ────────────────────────────────────────────────────────────

fn redact_profile(mut rec: crud::ProfileRecord) -> crud::ProfileRecord {
    rec.def.prompt.clear();
    rec.def.norms.clear();
    rec
}
/// Perfiles que un agente puede ver: los de los puestos que ocupa su
/// card. Sin binding o sin card: ninguno (404, no se confirma existencia).
fn agent_profile_ids(state: &HttpState) -> Vec<String> {
    let principal = Principal::capture();
    let Some(bound) = principal.bound_agent_id.as_deref() else { return Vec::new() };
    let Ok(Some(card)) = state.agent_cards.card_for_agent(bound) else { return Vec::new() };
    state.agent_cards.list_posts().unwrap_or_default().into_iter()
        .filter(|p| p.card_id.as_deref() == Some(card.as_str()))
        .filter_map(|p| p.profile_id).collect()
}

pub async fn list_profiles_handler(State(state): State<Arc<HttpState>>) -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    let human = Principal::capture().is_human_operator();
    let allowed = if human { Vec::new() } else { agent_profile_ids(&state) };
    match state.agent_cards.with_runtime_conn(|conn| crud::list_profiles(conn)) {
        Ok(list) => {
            let items: Vec<_> = list.into_iter()
                .filter(|r| human || allowed.contains(&r.def.profile_id))
                .map(|r| if human { r } else { redact_profile(r) }).collect();
            (StatusCode::OK, Json(items)).into_response()
        }
        Err(e) => crud_err(e),
    }
}
pub async fn get_profile_handler(State(state): State<Arc<HttpState>>,
    Path(profile_id): Path<String>) -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    let human = Principal::capture().is_human_operator();
    if !human && !agent_profile_ids(&state).contains(&profile_id) {
        return err(StatusCode::NOT_FOUND, "not_found", "profile".into());
    }
    match state.agent_cards.with_runtime_conn(|conn| crud::get_profile(conn, &profile_id)) {
        Ok(Some(rec)) => (StatusCode::OK,
            Json(if human { rec } else { redact_profile(rec) })).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "not_found", "profile".into()),
        Err(e) => crud_err(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileCreateRequest {
    pub definition: ProfileDef,
    #[serde(default)] pub confirm_admin: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileUpdateRequest {
    pub definition: ProfileDef,
    pub expected_version: i64,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default)] pub confirm_admin: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneRequest { pub new_id: String }

pub async fn create_profile_handler(State(state): State<Arc<HttpState>>,
    Json(req): Json<ProfileCreateRequest>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::create_profile(conn, &req.definition, req.confirm_admin, &actor, now_unix())) {
        Ok(rec) => (StatusCode::CREATED, Json(rec)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn update_profile_handler(State(state): State<Arc<HttpState>>,
    Path(profile_id): Path<String>, Json(req): Json<ProfileUpdateRequest>)
    -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    if req.definition.profile_id != profile_id {
        return err(StatusCode::BAD_REQUEST, "invalid_field",
            "definition.profile_id no casa con la ruta".into());
    }
    match state.agent_cards.with_runtime_conn(|conn| crud::update_profile(
        conn, &req.definition, req.expected_version, req.enabled,
        req.confirm_admin, &actor, now_unix())) {
        Ok(rec) => (StatusCode::OK, Json(rec)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn clone_profile_handler(State(state): State<Arc<HttpState>>,
    Path(profile_id): Path<String>, Json(req): Json<CloneRequest>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::clone_profile(conn, &profile_id, &req.new_id, &actor, now_unix())) {
        Ok(rec) => (StatusCode::CREATED, Json(rec)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn delete_profile_handler(State(state): State<Arc<HttpState>>,
    Path(profile_id): Path<String>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::delete_profile(conn, &profile_id, &actor, now_unix())) {
        Ok(()) => (StatusCode::OK, Json(json!({"deleted": profile_id}))).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn profile_versions_handler(State(state): State<Arc<HttpState>>,
    Path(profile_id): Path<String>) -> axum::response::Response {
    if let Err(r) = human_guard() { return *r; }
    match state.agent_cards.with_runtime_conn(|conn| crud::profile_versions(conn, &profile_id)) {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => crud_err(e),
    }
}

// ── Puestos (crear/borrar; asignar vive en api_runtime_posts) ───────────

pub async fn create_post_handler(State(state): State<Arc<HttpState>>,
    Json(req): Json<PostWrite>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::create_post(conn, &req, &actor, now_unix())) {
        Ok(rec) => (StatusCode::CREATED, Json(rec)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn delete_post_handler(State(state): State<Arc<HttpState>>,
    Path(post_id): Path<String>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::delete_post(conn, &post_id, &actor, now_unix())) {
        Ok(()) => (StatusCode::OK, Json(json!({"deleted": post_id}))).into_response(),
        Err(e) => crud_err(e),
    }
}

// ── Workflows ───────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowCreateRequest { pub definition: WorkflowDef }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowUpdateRequest {
    pub definition: WorkflowDef,
    pub expected_draft_version: i64,
}

pub async fn list_workflows_handler(State(state): State<Arc<HttpState>>) -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    match state.agent_cards.with_runtime_conn(|conn| crud::list_workflows(conn)) {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn get_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>) -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    let c = cfg();
    let result = state.agent_cards.with_runtime_conn(|conn| {
        let rec = crud::get_workflow(conn, &workflow_id)?;
        match rec {
            Some(rec) => {
                let report = crud::validate_dry_run(conn, &rec.def, opts(&c))?;
                Ok(Some((rec, report)))
            }
            None => Ok(None),
        }
    });
    match result {
        Ok(Some((rec, report))) => (StatusCode::OK,
            Json(json!({"workflow": rec, "validation": report}))).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "not_found", "workflow".into()),
        Err(e) => crud_err(e),
    }
}
pub async fn create_workflow_handler(State(state): State<Arc<HttpState>>,
    Json(req): Json<WorkflowCreateRequest>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    let c = cfg();
    match state.agent_cards.with_runtime_conn(|conn|
        crud::create_workflow(conn, &req.definition, None, opts(&c), &actor, now_unix())) {
        Ok((rec, report)) => (StatusCode::CREATED,
            Json(json!({"workflow": rec, "validation": report}))).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn update_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>, Json(req): Json<WorkflowUpdateRequest>)
    -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    if req.definition.workflow_id != workflow_id {
        return err(StatusCode::BAD_REQUEST, "invalid_field",
            "definition.workflow_id no casa con la ruta".into());
    }
    let c = cfg();
    match state.agent_cards.with_runtime_conn(|conn| crud::update_workflow(
        conn, &req.definition, req.expected_draft_version, opts(&c), &actor, now_unix())) {
        Ok((rec, report)) => (StatusCode::OK,
            Json(json!({"workflow": rec, "validation": report}))).into_response(),
        Err(e) => crud_err(e),
    }
}
/// Validate en seco: agente reader+ u operador; no guarda nada. Un
/// agente puede probar su propuesta sin poder escribirla (D s14).
pub async fn validate_workflow_handler(State(state): State<Arc<HttpState>>,
    Json(req): Json<WorkflowCreateRequest>) -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    let c = cfg();
    match state.agent_cards.with_runtime_conn(|conn|
        crud::validate_dry_run(conn, &req.definition, opts(&c))) {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(e) => crud_err(e),
    }
}
macro_rules! workflow_action {
    ($name:ident, $call:expr) => {
        pub async fn $name(State(state): State<Arc<HttpState>>,
            Path(workflow_id): Path<String>) -> axum::response::Response {
            let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
            let c = cfg();
            let call: fn(&mut rusqlite::Connection, &str, &WorkflowsConfig, &str, i64)
                -> Result<crud::WorkflowRecord, CrudError> = $call;
            match state.agent_cards.with_runtime_conn(|conn|
                call(conn, &workflow_id, &c, &actor, now_unix())) {
                Ok(rec) => (StatusCode::OK, Json(rec)).into_response(),
                Err(e) => crud_err(e),
            }
        }
    };
}
workflow_action!(activate_workflow_handler,
    |conn, id, c, actor, now| crud::activate_workflow(conn, id, opts(c), actor, now));
workflow_action!(deactivate_workflow_handler,
    |conn, id, _c, actor, now| crud::deactivate_workflow(conn, id, actor, now));
/// Cuerpo de archivar (ronda6-11, decision de Jose via TL): sin cuerpo
/// o `{}` = `drain` (no acepta tareas nuevas, deja terminar las que
/// corren); `stop_now` solo si el operador humano lo pide explicitamente
/// con `{"mode":"stop_now"}`. Modo desconocido o campo extra: 400, no
/// se archiva a medias ni se adivina.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveWorkflowRequest {
    #[serde(default)] pub mode: ArchiveMode,
}
fn parse_archive_mode(body: &[u8]) -> Result<ArchiveMode, String> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(ArchiveMode::default());
    }
    // Adaptacion del TL (lote 98): CodeQL marcaba `serde_json::from_slice` sobre el
    // cuerpo como rust/unsafe-deserialization (falso positivo: struct de un campo, enum
    // de dos valores, deny_unknown_fields). `Json::from_bytes` es la funcion oficial de
    // axum para "cuerpo ya extraido como Bytes": misma deserializacion tipada y mismos
    // errores (400), sin tocar el contrato.
    Json::<ArchiveWorkflowRequest>::from_bytes(body)
        .map(|Json(req)| req.mode)
        .map_err(|e| format!("cuerpo de archivar invalido: {e}"))
}
/// Solo-humano primero: un agente no archiva ni en drain ni en
/// stop_now, y tampoco sondea el parseo. Separado del handler para
/// que la mutacion de quitar la guarda muera en test.
fn archive_actor_and_mode(body: &[u8])
    -> Result<(String, ArchiveMode), Box<axum::response::Response>> {
    let actor = human_guard()?;
    let mode = parse_archive_mode(body).map_err(|message| {
        Box::new(err(StatusCode::BAD_REQUEST, "invalid_field", message))
    })?;
    Ok((actor, mode))
}
pub async fn archive_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>, body: axum::body::Bytes)
    -> axum::response::Response {
    let (actor, mode) = match archive_actor_and_mode(&body) {
        Ok(v) => v, Err(r) => return *r,
    };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::archive_workflow(conn, &workflow_id, mode, &actor, now_unix())) {
        Ok(rec) => (StatusCode::OK, Json(rec)).into_response(),
        Err(e) => crud_err(e),
    }
}

pub async fn clone_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>, Json(req): Json<CloneRequest>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    let c = cfg();
    match state.agent_cards.with_runtime_conn(|conn|
        crud::clone_workflow(conn, &workflow_id, &req.new_id, opts(&c), &actor, now_unix())) {
        Ok((rec, report)) => (StatusCode::CREATED,
            Json(json!({"workflow": rec, "validation": report}))).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn delete_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    match state.agent_cards.with_runtime_conn(|conn|
        crud::delete_workflow(conn, &workflow_id, &actor, now_unix())) {
        Ok(()) => (StatusCode::OK, Json(json!({"deleted": workflow_id}))).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn export_workflow_handler(State(state): State<Arc<HttpState>>,
    Path(workflow_id): Path<String>) -> axum::response::Response {
    if let Err(r) = human_guard() { return *r; }
    match state.agent_cards.with_runtime_conn(|conn| crud::export_workflow(conn, &workflow_id)) {
        Ok(export) => (StatusCode::OK, Json(export)).into_response(),
        Err(e) => crud_err(e),
    }
}
pub async fn import_workflow_handler(State(state): State<Arc<HttpState>>,
    Json(req): Json<WorkflowExport>) -> axum::response::Response {
    let actor = match human_guard() { Ok(a) => a, Err(r) => return *r };
    let c = cfg();
    match state.agent_cards.with_runtime_conn(|conn|
        crud::import_workflow(conn, &req, opts(&c), &actor, now_unix())) {
        Ok((rec, report)) => (StatusCode::CREATED,
            Json(json!({"workflow": rec, "validation": report}))).into_response(),
        Err(e) => crud_err(e),
    }
}

// ── E3.1 entrega del perfil ─────────────────────────────────────────────

fn credential_tier(principal: &Principal) -> crate::runtime_workflows::RoleTier {
    use crate::runtime_workflows::RoleTier as Rt;
    use crate::transport::http::auth::RoleTier as At;
    let acl = crate::config::TylluanConfig::load_cached().ok()
        .and_then(|c| c.try_read().ok().map(|cfg| cfg.security.acl.clone()))
        .unwrap_or_default();
    match principal.tier(&acl) {
        At::Guest => Rt::Guest, At::Reader => Rt::Reader,
        At::Writer => Rt::Writer, At::Admin => Rt::Admin,
    }
}

/// Resuelve la entrega E3.1 en servidor: credencial -> binding -> card
/// -> puestos PROPIOS -> perfil vigente. Ningun dato del payload elige
/// puesto ni perfil (no hay parametro para pedir el /me ajeno).
/// Audita por hash sin prompt; si la auditoria falla, error (no se
/// entrega sin registro). Lo comparten REST /me y MCP initialize.
pub fn resolve_me_delivery(state: &HttpState, via: &str)
    -> Result<crate::runtime_workflows::delivery::MeDelivery, String> {
    use crate::runtime_workflows::delivery::{compose_me, record_delivery, OwnPost};
    let principal = Principal::capture();
    let c = cfg();
    if principal.is_human_operator() {
        return Ok(compose_me(true, &[], credential_tier(&principal),
            c.prompt_delivery, c.max_package_bytes));
    }
    let mut own: Vec<OwnPost> = Vec::new();
    if let Some(bound) = principal.bound_agent_id.as_deref()
        && let Ok(Some(card)) = state.agent_cards.card_for_agent(bound) {
            for post in state.agent_cards.list_posts().unwrap_or_default()
                .into_iter().filter(|p| p.card_id.as_deref() == Some(card.as_str())) {
                let profile = match &post.profile_id {
                    Some(pid) => state.agent_cards.with_runtime_conn(|conn|
                        crud::get_profile(conn, pid)).ok().flatten(),
                    None => None,
                };
                own.push(OwnPost { post_id: post.post_id, kind: post.kind,
                    label: post.label, enabled: post.enabled,
                    limit_always: post.limit_always, profile });
            }
    }
    let delivery = compose_me(false, &own, credential_tier(&principal),
        c.prompt_delivery, c.max_package_bytes);
    if !delivery.posts.is_empty() {
        let actor = principal.canonical_agent_id();
        state.agent_cards.with_runtime_conn(|conn| {
            record_delivery(conn, now_unix(), &actor, via, &delivery)
                .map_err(|e| crud::CrudError::Db(anyhow::Error::new(e)))
        }).map_err(|e| e.to_string())?;
    }
    Ok(delivery)
}

/// GET /api/v1/runtime/me: indice de puestos propios + paquete ofrecido
/// del unico puesto (o solo indice con varios). Sin cache compartida.
pub async fn runtime_me_handler(State(state): State<Arc<HttpState>>)
    -> axum::response::Response {
    if let Err(r) = enabled_guard() { return *r; }
    match resolve_me_delivery(&state, "rest") {
        Ok(delivery) => {
            // MUTACION-TARGET (ronda6-21): quitar el no-store pone rojo
            // runtime_me_cache_http::runtime_me_no_se_cachea.
            let mut resp = (StatusCode::OK, Json(delivery)).into_response();
            resp.headers_mut().insert(axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"));
            resp
        }
        Err(e) => {
            tracing::error!("runtime-me internal error: {e}");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error".into())
        }
    }
}

// Adaptacion del TL (lote 95, no viene del parche de Muse): la mutacion de
// quitar el guarda solo-humano de `human_guard` o de `runtime_config_handler`
// sobrevivia a todos los tests de la lib. Estos dos casos la matan.
// MUTACION-TARGET: `if false && !principal.is_human_operator()` en cualquiera
// de los dos guardas pone este test en rojo.
#[cfg(test)]
mod guarda_humano_tests {
    use super::*;
    use crate::transport::http::auth::{AclAuthKind, AclContext};

    fn principal(kind: AclAuthKind, bound: Option<&str>, ctx: AclContext) -> Principal {
        Principal {
            role: Some("admin".to_string()),
            auth_kind: Some(kind),
            bound_agent_id: bound.map(str::to_string),
            principal_key: Some("token:test".to_string()),
            context: Some(ctx),
        }
    }

    fn http_admin() -> AclContext {
        AclContext::HttpAuthenticated { role: "admin".to_string() }
    }

    #[tokio::test]
    async fn human_guard_rechaza_agente_y_dev_bypass_con_403() {
        let casos = [
            ("token maestro con agente asociado",
                principal(AclAuthKind::MasterToken, Some("revisor"), http_admin())),
            ("credencial de agente",
                principal(AclAuthKind::AgentToken, Some("revisor"), http_admin())),
            ("dev-bypass", principal(AclAuthKind::DevBypass, None, AclContext::DevBypass)),
        ];
        for (nombre, p) in casos {
            let r = p.scope(async { human_guard() }).await;
            let resp = *r.expect_err(nombre);
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{nombre}: debe ser 403 operator_only");
        }
    }

    #[tokio::test]
    async fn runtime_config_solo_lo_ve_el_humano() {
        let agente = principal(AclAuthKind::AgentToken, Some("revisor"), http_admin());
        let resp = agente.scope(runtime_config_handler()).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "un agente no ve los interruptores");
        let humano = principal(AclAuthKind::MasterToken, None, http_admin());
        let resp = humano.scope(runtime_config_handler()).await;
        assert_eq!(resp.status(), StatusCode::OK, "el operador humano si los ve");
    }

    // Ronda6-11: el defecto al archivar es drain y stop_now exige
    // pedirlo. MUTACION: cambiar el defecto a StopNow, aceptar un modo
    // desconocido o ignorar campos extra pone esto en rojo.
    #[test]
    fn r611_parse_archive_mode_defecto_drain_stop_now_explicito() {
        assert_eq!(parse_archive_mode(b"").unwrap(), ArchiveMode::Drain);
        assert_eq!(parse_archive_mode(b"  \n").unwrap(), ArchiveMode::Drain);
        assert_eq!(parse_archive_mode(b"{}").unwrap(), ArchiveMode::Drain);
        assert_eq!(parse_archive_mode(br#"{"mode":"drain"}"#).unwrap(), ArchiveMode::Drain);
        assert_eq!(parse_archive_mode(br#"{"mode":"stop_now"}"#).unwrap(), ArchiveMode::StopNow);
        assert!(parse_archive_mode(br#"{"mode":"parar"}"#).is_err(), "modo desconocido: 400");
        assert!(parse_archive_mode(br#"{"mode":"stop_now","extra":1}"#).is_err(),
            "campo extra: 400, no se adivina");
        assert!(parse_archive_mode(b"no-json").is_err());
        // Etiquetas en llano para la pantalla (E6): drain preseleccionado.
        assert!(ArchiveMode::Drain.label_es().contains("dejar terminar"));
        assert!(ArchiveMode::StopNow.label_es().contains("parar ya"));
    }

    // Ronda6-11: stop_now es solo-humano. MUTACION: quitar human_guard
    // de archive_actor_and_mode deja pasar al agente y pone esto rojo.
    #[tokio::test]
    async fn r611_stop_now_solo_humano() {
        let agente = principal(AclAuthKind::AgentToken, Some("revisor"), http_admin());
        let r = agente.scope(async {
            archive_actor_and_mode(br#"{"mode":"stop_now"}"#)
        }).await;
        assert_eq!(r.expect_err("agente no archiva").status(), StatusCode::FORBIDDEN);
        let dev = principal(AclAuthKind::DevBypass, None, AclContext::DevBypass);
        let r = dev.scope(async { archive_actor_and_mode(b"") }).await;
        assert_eq!(r.expect_err("dev-bypass no archiva").status(), StatusCode::FORBIDDEN);
        let humano = principal(AclAuthKind::MasterToken, None, http_admin());
        let (_actor, mode) = humano.scope(async {
            archive_actor_and_mode(br#"{"mode":"stop_now"}"#)
        }).await.expect("el operador humano si pide stop_now");
        assert_eq!(mode, ArchiveMode::StopNow);
        let humano = principal(AclAuthKind::MasterToken, None, http_admin());
        let (_actor, mode) = humano.scope(async { archive_actor_and_mode(b"") })
            .await.expect("sin cuerpo: drain");
        assert_eq!(mode, ArchiveMode::Drain);
    }
}
