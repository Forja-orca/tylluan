//! 2bis.2: las tres herramientas de solo lectura para agentes. La clase
//! (reader+, sin invitados) la exige `decide()` antes de llegar aquí.

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject};
use serde_json::{Value, json};

use super::VaultStore;
use crate::registry::proxy::error_result;

pub async fn handle(name: &str, arguments: Option<JsonObject>) -> Result<CallToolResult, McpError> {
    let store = match super::global() {
        Ok(store) => store,
        Err(e) => return Ok(error_result(&format!("Bóveda no disponible: {e}"))),
    };
    if let Ok(stale) = store.stale_folders() {
        store.spawn_scan(stale, false);
    }
    let name = name.to_string();
    let args = arguments.unwrap_or_default();
    let answer = tokio::task::spawn_blocking(move || run(&store, &name, &args)).await;
    Ok(match answer {
        Ok(Ok(value)) => CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&value).unwrap_or_default(),
        )]),
        Ok(Err(e)) => error_result(&e.to_string()),
        Err(e) => error_result(&format!("Bóveda: {e}")),
    })
}

/// `vault_search <texto>`, `vault_list <carpeta>`, `vault_read <carpeta> <ruta>`.
/// Los argumentos explícitos mandan.
pub fn args_from_intent(name: &str, rest: &str, args: &mut JsonObject) {
    if rest.is_empty() {
        return;
    }
    let mut set = |key: &str, value: &str| {
        args.entry(key.to_string()).or_insert_with(|| Value::String(value.to_string()));
    };
    match name {
        "vault_search" => set("query", rest),
        "vault_list" => set("folder", rest),
        _ => {
            if let Some((folder, path)) = rest.split_once(char::is_whitespace) {
                set("folder", folder);
                set("path", path.trim());
            }
        }
    }
}

fn number(args: &JsonObject, key: &str, default: usize) -> usize {
    args.get(key).and_then(Value::as_u64).map_or(default, |n| n as usize)
}

fn text<'a>(args: &'a JsonObject, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `folder` admite el id o el nombre de la carpeta.
fn folder_arg(store: &VaultStore, args: &JsonObject) -> anyhow::Result<Option<i64>> {
    let Some(value) = args.get("folder") else {
        return Ok(None);
    };
    let folders = store.folders()?;
    let wanted = value.as_i64().or_else(|| value.as_str().and_then(|s| s.parse().ok()));
    let found = match wanted {
        Some(id) => folders.iter().find(|f| f.id == id),
        None => folders.iter().find(|f| Some(f.name.as_str()) == value.as_str()),
    };
    found
        .map(|f| Some(f.id))
        .ok_or_else(|| anyhow::anyhow!("no existe la carpeta {value}: llama a vault_list sin argumentos"))
}

pub(super) fn run(store: &VaultStore, name: &str, args: &JsonObject) -> anyhow::Result<Value> {
    let folder = folder_arg(store, args)?;
    match name {
        "vault_list" => match folder {
            // Sin carpeta: las que hay. La ruta del equipo no se enseña.
            None => Ok(json!({ "folders": store.folders()?.into_iter().map(|f| json!({
                "folder": f.id, "name": f.name, "files": f.files, "scanning": f.scanning,
            })).collect::<Vec<_>>() })),
            Some(id) => Ok(json!({ "files": store.list(
                id, text(args, "prefix"), number(args, "limit", 200), number(args, "offset", 0),
            )? })),
        },
        "vault_search" => {
            let query = text(args, "query");
            anyhow::ensure!(!query.trim().is_empty(), "falta query");
            Ok(json!({ "hits": store.search(query, folder, number(args, "limit", 10))? }))
        }
        "vault_read" => {
            let id = folder.ok_or_else(|| anyhow::anyhow!("falta folder"))?;
            Ok(json!(store.read(
                id, text(args, "path"), number(args, "start_line", 1), number(args, "max_lines", 500),
            )?))
        }
        other => anyhow::bail!("herramienta de bóveda desconocida: {other}"),
    }
}
