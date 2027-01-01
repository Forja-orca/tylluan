//! 2bis: rutas de la bóveda. Elegir carpetas es del operador; listar, buscar y
//! leer, de reader en adelante (clases en `ROUTE_CLASSES`).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::vault::{self, VaultStore};

/// Ejecuta una operación de la bóveda fuera del hilo asíncrono.
async fn with_store<T, F>(op: F) -> Result<(Arc<VaultStore>, T), Failure>
where
    T: Send + 'static,
    F: FnOnce(&VaultStore) -> anyhow::Result<T> + Send + 'static,
{
    let store = vault::global()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("bóveda no disponible: {e}")))?;
    let inner = store.clone();
    match tokio::task::spawn_blocking(move || op(&inner)).await {
        Ok(Ok(value)) => Ok((store, value)),
        Ok(Err(e)) => Err((StatusCode::BAD_REQUEST, e.to_string())),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

type Failure = (StatusCode, String);

fn refused((status, message): Failure) -> Response {
    failure(status, &message)
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn rescan_stale(store: &Arc<VaultStore>) {
    if let Ok(stale) = store.stale_folders() {
        store.spawn_scan(stale, false);
    }
}

pub async fn vault_folders_handler() -> Response {
    match with_store(|s| s.folders()).await {
        Ok((store, _)) => {
            rescan_stale(&store);
            match store.folders() {
                Ok(folders) => Json(json!({ "folders": folders })).into_response(),
                Err(e) => failure(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
pub struct AddFolder {
    path: String,
}

pub async fn vault_add_folder_handler(Json(body): Json<AddFolder>) -> Response {
    match with_store(move |s| s.add_folder(&body.path)).await {
        Ok((store, mut folder)) => {
            store.spawn_scan(vec![folder.id], false);
            folder.scanning = true;
            (StatusCode::CREATED, Json(json!({ "folder": folder }))).into_response()
        }
        Err(e) => refused(e),
    }
}

pub async fn vault_remove_folder_handler(Path(id): Path<i64>) -> Response {
    match with_store(move |s| s.remove_folder(id)).await {
        Ok((_, true)) => Json(json!({ "removed": id })).into_response(),
        Ok((_, false)) => failure(StatusCode::NOT_FOUND, "no existe esa carpeta"),
        Err(e) => refused(e),
    }
}

pub async fn vault_rescan_handler(Path(id): Path<i64>) -> Response {
    match with_store(move |s| Ok(s.folders()?.iter().any(|f| f.id == id))).await {
        Ok((store, true)) => {
            store.spawn_scan(vec![id], true);
            (StatusCode::ACCEPTED, Json(json!({ "scanning": id }))).into_response()
        }
        Ok((_, false)) => failure(StatusCode::NOT_FOUND, "no existe esa carpeta"),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
pub struct FilesQuery {
    folder: i64,
    #[serde(default)]
    prefix: String,
    limit: Option<usize>,
    offset: Option<usize>,
}

pub async fn vault_files_handler(Query(q): Query<FilesQuery>) -> Response {
    let op = move |s: &VaultStore| s.list(q.folder, &q.prefix, q.limit.unwrap_or(200), q.offset.unwrap_or(0));
    match with_store(op).await {
        Ok((store, files)) => {
            rescan_stale(&store);
            Json(json!({ "files": files })).into_response()
        }
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    folder: Option<i64>,
    limit: Option<usize>,
}

pub async fn vault_search_handler(Query(q): Query<SearchQuery>) -> Response {
    match with_store(move |s| s.search(&q.q, q.folder, q.limit.unwrap_or(10))).await {
        Ok((store, hits)) => {
            rescan_stale(&store);
            Json(json!({ "hits": hits })).into_response()
        }
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
pub struct ReadQuery {
    folder: i64,
    path: String,
    start_line: Option<usize>,
    max_lines: Option<usize>,
}

pub async fn vault_read_handler(Query(q): Query<ReadQuery>) -> Response {
    let op = move |s: &VaultStore| s.read(q.folder, &q.path, q.start_line.unwrap_or(1), q.max_lines.unwrap_or(500));
    match with_store(op).await {
        Ok((_, result)) => Json(result).into_response(),
        Err(e) => refused(e),
    }
}
