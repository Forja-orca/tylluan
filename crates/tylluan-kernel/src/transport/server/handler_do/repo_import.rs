//! U03 fase MCP: `tylluan_do` con intent "importa el repo <url>" crea la MISMA
//! misión en cuarentena que `POST /api/v1/repo-import` (mismo core, mismo id
//! determinista, misma auditoría). Sin tool nueva (CONTRACT-01 se queda en 6)
//! y sin guild: intercepción determinista en `handle_tylluan_do` ANTES del
//! matcher, sobre el intent original (inmune al enriquecimiento IQE).
//!
//! Fase 1 sigue siendo inerte: el core valida la URL y persiste el nodo
//! type='repo_import'; no clona, no descarga, no ejecuta nada del repo.

use rmcp::{ErrorData as McpError, model::*};

use crate::transport::server::TylluanServer;
use crate::transport::server::utils::extract_url_from_intent;

/// Verbos que activan el intent de importación (minúsculas, anclados al inicio).
const IMPORT_VERBS: [&str; 5] = ["importa", "importar", "añade", "agrega", "mete"];

/// Devuelve la URL si el intent es inequívocamente "importa (el) repo(sitorio) <url>".
/// "clona el repo X" NO matchea a propósito: clonar es fase posterior con
/// aprobación humana (ADR-033); en fase 1 solo se crea la misión.
pub fn extract_repo_import_intent(intent: &str) -> Option<String> {
    let low = intent.trim().to_ascii_lowercase();
    for verb in IMPORT_VERBS {
        if let Some(rest) = low.strip_prefix(verb) {
            let rest = rest.trim_start();
            let rest = rest.strip_prefix("el ").map(str::trim_start).unwrap_or(rest);
            let rest = rest
                .strip_prefix("repositorio ")
                .or_else(|| rest.strip_prefix("repo "))
                .map(str::trim_start)
                .unwrap_or(rest);
            return extract_url_from_intent(rest)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
        }
    }
    None
}

/// Maneja el intent de importación; `None` si el intent no es de importación
/// (el llamante sigue con el routing normal).
pub async fn handle_repo_import_intent(
    server: &TylluanServer,
    intent: &str,
    agent_id: &Option<String>,
) -> Option<Result<CallToolResult, McpError>> {
    let url = extract_repo_import_intent(intent)?;
    // A-04: crear misión de importación es clase operador, igual que
    // POST /api/v1/repo-import. Guest/writer por intent no la crea.
    let principal = crate::transport::http::auth::Principal::capture();
    let acl = crate::transport::http::auth::principal::load_acl().await;
    if !crate::transport::http::auth::decide_with_minor(
        &crate::transport::http::auth::CanonicalRequest::new(
            principal,
            crate::transport::http::auth::Surface::do_prefix("repo_import", true),
            None,
        ),
        &acl,
        crate::transport::http::auth::MinorGate {
            enabled: crate::security::minor_mode::enabled(),
            ..crate::transport::http::auth::MinorGate::default()
        },
    )
    .allowed()
    {
        return Some(Ok(crate::registry::proxy::error_result(
            "ACCESS_DENIED: repo import requires operator class",
        )));
    }
    let aid = crate::transport::http::auth::current_bound_agent_id()
        .or_else(|| agent_id.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let (enabled, allowed_hosts) = match crate::config::TylluanConfig::load_cached() {
        Ok(c) => {
            let cfg = c.read().await;
            (cfg.repo_import.enabled, cfg.repo_import.allowed_hosts.clone())
        }
        Err(_) => (false, Vec::new()),
    };
    let origin = format!(
        "tylluan_do intent: {}",
        crate::logging::redacted("repo_import_intent", intent)
    );
    let result = crate::transport::http::api_v1::api_repo_import::create_repo_import_mission(
        &server.silva,
        enabled,
        &allowed_hosts,
        &url,
        &aid,
        &origin,
    )
    .await;
    let (ok, payload) = match result {
        Ok((status, mission)) => (
            true,
            serde_json::json!({ "ok": true, "created": status == 201, "mission": mission }),
        ),
        Err((_status, e)) => (false, serde_json::json!({ "ok": false, "error": e })),
    };
    Some(Ok({ let mut __r = CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        )]); __r.is_error = Some(!ok); __r }))
}

#[cfg(test)]
mod tests {
    use super::extract_repo_import_intent;

    #[test]
    fn import_phrases_extract_url() {
        for intent in [
            "importa el repo https://github.com/org/repo.git",
            "Importar repositorio https://gitlab.com/a/b",
            "añade el repo https://example.com/x.git",
            "agrega repo https://example.com/y",
        ] {
            let url = extract_repo_import_intent(intent).expect(intent);
            assert!(url.starts_with("https://"), "{intent} -> {url}");
        }
    }

    #[test]
    fn clone_and_plain_mentions_do_not_match() {
        // clonar es fase posterior (ADR-033): en fase 1 no crea misión
        assert!(extract_repo_import_intent("clona el repo https://github.com/o/r.git").is_none());
        assert!(extract_repo_import_intent("busca info en https://github.com/o/r").is_none());
        assert!(extract_repo_import_intent("importa los datos del csv").is_none());
        assert!(extract_repo_import_intent("hola").is_none());
    }
}