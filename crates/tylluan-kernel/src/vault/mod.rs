//! 2bis: la bóveda del operador.
//!
//! El operador elige carpetas; los agentes las listan, buscan y leen sin poder
//! escribirlas. El índice vive en `<DATA_DIR>/vault.db`, aparte de la memoria:
//! añadir una carpeta no crea ni un nodo, y quitarla borra solo el índice.

pub mod extract;
pub mod secrets;
pub mod tool;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tylluan_common::text_tokenizer::{fts_index_text, fts_match_query, fts5_tokenize_arg};

pub use extract::{Extracted, Extractor, Kind, PythonExtractor};

const MAX_FILES_PER_FOLDER: usize = 50_000;
/// Caracteres que devuelve como mucho una lectura.
const MAX_READ_CHARS: usize = 200_000;
/// Antigüedad a partir de la cual una consulta pide volver a mirar el disco.
pub const STALE_AFTER_SECS: i64 = 60;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub added_at: String,
    pub last_scan: Option<String>,
    pub scanning: bool,
    pub files: i64,
    /// Indexados solo por nombre y fecha.
    pub name_only: i64,
    /// Secretos que se dejaron fuera en el último recorrido.
    pub excluded_secrets: i64,
    /// Aviso del último recorrido (carpeta ausente, tope de ficheros...).
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileEntry {
    pub folder_id: i64,
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub modified: i64,
    pub indexed: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Hit {
    pub folder_id: i64,
    pub path: String,
    pub kind: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ReadResult {
    pub folder_id: i64,
    pub path: String,
    pub kind: String,
    pub start_line: usize,
    pub total_lines: usize,
    pub text: String,
    pub truncated: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub indexed: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub excluded_secrets: usize,
}

pub struct VaultStore {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
    /// Un recorrido a la vez.
    scan_lock: Mutex<()>,
    scanning: Mutex<HashSet<i64>>,
}

/// El almacén del DATA_DIR efectivo (uno por directorio).
pub fn global() -> anyhow::Result<Arc<VaultStore>> {
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Arc<VaultStore>>>> = OnceLock::new();
    let dir = crate::config::data_dir();
    let mut stores = lock(STORES.get_or_init(Default::default));
    if let Some(store) = stores.get(&dir) {
        return Ok(store.clone());
    }
    let store = Arc::new(VaultStore::open(&dir)?);
    stores.insert(dir, store.clone());
    Ok(store)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl VaultStore {
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let conn = crate::config::open_db(&data_dir.join("vault.db"))?;
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS folders (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE,
                 added_at TEXT NOT NULL, last_scan TEXT,
                 excluded_secrets INTEGER NOT NULL DEFAULT 0, notice TEXT);
             CREATE TABLE IF NOT EXISTS files (
                 id INTEGER PRIMARY KEY, folder_id INTEGER NOT NULL, rel TEXT NOT NULL,
                 kind TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                 indexed INTEGER NOT NULL, note TEXT, extracted TEXT,
                 UNIQUE(folder_id, rel));
             CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(name, body, tokenize = \"{}\");",
            fts5_tokenize_arg().replace('"', "\"\"")
        ))?;
        let data_dir = std::fs::canonicalize(data_dir)?;
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir,
            scan_lock: Mutex::new(()),
            scanning: Mutex::new(HashSet::new()),
        })
    }

    // ── Carpetas ─────────────────────────────────────────────────────

    pub fn add_folder(&self, path: &str) -> anyhow::Result<Folder> {
        let requested = Path::new(path.trim());
        if !requested.is_absolute() {
            bail!("la ruta debe ser absoluta");
        }
        let real = std::fs::canonicalize(requested).map_err(|e| anyhow!("no se puede abrir la carpeta: {e}"))?;
        if !real.is_dir() {
            bail!("no es una carpeta");
        }
        if real.parent().is_none() {
            bail!("no se puede añadir una unidad o raíz entera; elige una carpeta");
        }
        if real.starts_with(&self.data_dir) {
            bail!("esa carpeta está dentro de los datos de Tylluan");
        }
        if real.components().any(|c| matches!(c, Component::Normal(n) if is_private_dir(&n.to_string_lossy()))) {
            bail!("esa carpeta guarda claves o credenciales");
        }
        let stored = real.to_str().ok_or_else(|| anyhow!("la ruta no es UTF-8"))?.to_string();
        {
            let conn = lock(&self.conn);
            conn.execute(
                "INSERT OR IGNORE INTO folders (path, added_at) VALUES (?1, ?2)",
                params![stored, chrono::Utc::now().to_rfc3339()],
            )?;
        }
        self.folders()?
            .into_iter()
            .find(|f| f.path == display_path(&stored))
            .ok_or_else(|| anyhow!("la carpeta no se guardó"))
    }

    /// Borra la carpeta de la bóveda y su índice. No toca el disco del operador.
    pub fn remove_folder(&self, id: i64) -> anyhow::Result<bool> {
        let mut conn = lock(&self.conn);
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM files_fts WHERE rowid IN (SELECT id FROM files WHERE folder_id = ?1)", [id])?;
        tx.execute("DELETE FROM files WHERE folder_id = ?1", [id])?;
        let removed = tx.execute("DELETE FROM folders WHERE id = ?1", [id])? > 0;
        tx.commit()?;
        Ok(removed)
    }

    pub fn folders(&self) -> anyhow::Result<Vec<Folder>> {
        let scanning = lock(&self.scanning).clone();
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT d.id, d.path, d.added_at, d.last_scan, d.excluded_secrets, d.notice,
                    COUNT(f.id), COALESCE(SUM(f.indexed = 0), 0)
             FROM folders d LEFT JOIN files f ON f.folder_id = d.id GROUP BY d.id ORDER BY d.id",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            let stored: String = r.get(1)?;
            let path = display_path(&stored);
            Ok(Folder {
                id,
                name: Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                path,
                added_at: r.get(2)?,
                last_scan: r.get(3)?,
                excluded_secrets: r.get(4)?,
                notice: r.get(5)?,
                files: r.get(6)?,
                name_only: r.get(7)?,
                scanning: scanning.contains(&id),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn root_of(&self, id: i64) -> anyhow::Result<PathBuf> {
        let path: Option<String> = lock(&self.conn)
            .query_row("SELECT path FROM folders WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        path.map(PathBuf::from).ok_or_else(|| anyhow!("no existe la carpeta {id}"))
    }

    // ── Recorrido ────────────────────────────────────────────────────

    /// Ids cuyo índice es más viejo que [`STALE_AFTER_SECS`].
    pub fn stale_folders(&self) -> anyhow::Result<Vec<i64>> {
        let limit = chrono::Utc::now() - chrono::Duration::seconds(STALE_AFTER_SECS);
        Ok(self
            .folders()?
            .into_iter()
            .filter(|f| !f.scanning)
            .filter(|f| {
                f.last_scan
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .is_none_or(|t| t < limit)
            })
            .map(|f| f.id)
            .collect())
    }

    /// Lanza el recorrido en un hilo de bloqueo, sin esperarlo.
    pub fn spawn_scan(self: &Arc<Self>, ids: Vec<i64>, retry_name_only: bool) {
        let ids: Vec<i64> = {
            let mut scanning = lock(&self.scanning);
            ids.into_iter().filter(|id| scanning.insert(*id)).collect()
        };
        if ids.is_empty() {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            let extractor = PythonExtractor::detect().await;
            let done = tokio::task::spawn_blocking(move || {
                for id in ids {
                    if let Err(e) = store.scan(id, &extractor, retry_name_only) {
                        tracing::warn!("bóveda: recorrido de la carpeta {id} fallido: {e}");
                    }
                }
            })
            .await;
            if let Err(e) = done {
                tracing::warn!("bóveda: el recorrido terminó mal: {e}");
            }
        });
    }

    /// Recorre una carpeta y pone el índice al día. Solo lee.
    pub fn scan(&self, id: i64, extractor: &dyn Extractor, retry_name_only: bool) -> anyhow::Result<ScanReport> {
        lock(&self.scanning).insert(id);
        let result = {
            let _one_at_a_time = lock(&self.scan_lock);
            self.scan_inner(id, extractor, retry_name_only)
        };
        lock(&self.scanning).remove(&id);
        result
    }

    fn scan_inner(&self, id: i64, extractor: &dyn Extractor, retry: bool) -> anyhow::Result<ScanReport> {
        let root = self.root_of(id)?;
        let mut report = ScanReport::default();
        if !same_place(&root) {
            // Disco desconectado o carpeta movida: se conserva el índice.
            self.finish_scan(id, &report, Some("la carpeta no está disponible"))?;
            return Ok(report);
        }
        let mut known: HashMap<String, (i64, i64, bool)> = {
            let conn = lock(&self.conn);
            let mut stmt = conn.prepare("SELECT rel, size, mtime, indexed FROM files WHERE folder_id = ?1")?;
            let rows = stmt.query_map([id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?;
            rows.collect::<Result<_, _>>()?
        };
        let data_dir = self.data_dir.clone();
        let walk = walkdir::WalkDir::new(&root).follow_links(false).into_iter().filter_entry(move |e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || (!secrets::is_excluded_dir(&e.file_name().to_string_lossy()) && e.path() != data_dir)
        });
        let mut seen = 0usize;
        let mut notice = None;
        let mut unreadable = 0usize;
        for entry in walk {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            // Ni enlaces simbólicos ni uniones: apuntan donde quieran.
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if secrets::is_secret_file(&name) {
                report.excluded_secrets += 1;
                continue;
            }
            let Some(rel) = entry.path().strip_prefix(&root).ok().and_then(slash_path) else {
                unreadable += 1;
                continue;
            };
            if seen >= MAX_FILES_PER_FOLDER {
                notice = Some(format!("tope de {MAX_FILES_PER_FOLDER} ficheros: hay más sin indexar"));
                break;
            }
            let Ok(meta) = entry.metadata() else {
                unreadable += 1;
                continue;
            };
            seen += 1;
            let (size, mtime) = (meta.len() as i64, mtime_of(&meta));
            if let Some((old_size, old_mtime, indexed)) = known.remove(&rel)
                && old_size == size
                && old_mtime == mtime
                && (indexed || !retry)
            {
                report.unchanged += 1;
                continue;
            }
            match self.index_file(id, entry.path(), &rel, size, mtime, extractor)? {
                FileOutcome::Indexed => report.indexed += 1,
                FileOutcome::Secret => report.excluded_secrets += 1,
                FileOutcome::FolderGone => return Ok(report),
            }
        }
        // Lo que ya no está en disco (o dejó de admitirse) sale del índice.
        // Si se cortó por el tope, lo no visitado no se puede dar por borrado.
        if seen < MAX_FILES_PER_FOLDER {
            for rel in known.keys() {
                self.forget_file(id, rel)?;
                report.removed += 1;
            }
        }
        if notice.is_none() && unreadable > 0 {
            notice = Some(format!("{unreadable} entradas no se pudieron leer"));
        }
        self.finish_scan(id, &report, notice.as_deref())?;
        Ok(report)
    }

    fn finish_scan(&self, id: i64, report: &ScanReport, notice: Option<&str>) -> anyhow::Result<()> {
        lock(&self.conn).execute(
            "UPDATE folders SET last_scan = ?2, excluded_secrets = ?3, notice = ?4 WHERE id = ?1",
            params![id, chrono::Utc::now().to_rfc3339(), report.excluded_secrets as i64, notice],
        )?;
        Ok(())
    }

    fn index_file(
        &self,
        folder_id: i64,
        path: &Path,
        rel: &str,
        size: i64,
        mtime: i64,
        extractor: &dyn Extractor,
    ) -> anyhow::Result<FileOutcome> {
        let kind = Kind::of(rel);
        let content = if kind.is_media() {
            extractor.media(path, kind)
        } else {
            match extract::read_text(path) {
                Ok(Some(text)) => Extracted::Text(text),
                Ok(None) => Extracted::NameOnly("fichero binario".into()),
                Err(e) => Extracted::NameOnly(format!("no se pudo leer: {e}")),
            }
        };
        let (body, note) = match content {
            Extracted::Text(text) if secrets::has_private_key(&text) => {
                self.forget_file(folder_id, rel)?;
                return Ok(FileOutcome::Secret);
            }
            Extracted::Text(text) => (Some(secrets::redact(&text)), None),
            Extracted::NameOnly(note) => (None, Some(note)),
        };
        let mut conn = lock(&self.conn);
        let tx = conn.transaction()?;
        // La carpeta pudo quitarse mientras se extraía.
        let alive = tx
            .query_row("SELECT 1 FROM folders WHERE id = ?1", [folder_id], |_| Ok(()))
            .optional()?
            .is_some();
        if !alive {
            return Ok(FileOutcome::FolderGone);
        }
        delete_row(&tx, folder_id, rel)?;
        let kept = body.as_deref().filter(|_| kind.is_media());
        tx.execute(
            "INSERT INTO files (folder_id, rel, kind, size, mtime, indexed, note, extracted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![folder_id, rel, kind.label(), size, mtime, body.is_some(), note, kept],
        )?;
        tx.execute(
            "INSERT INTO files_fts (rowid, name, body) VALUES (?1, ?2, ?3)",
            params![tx.last_insert_rowid(), fts_index_text(rel), fts_index_text(body.as_deref().unwrap_or(""))],
        )?;
        tx.commit()?;
        Ok(FileOutcome::Indexed)
    }

    fn forget_file(&self, folder_id: i64, rel: &str) -> anyhow::Result<()> {
        let mut conn = lock(&self.conn);
        let tx = conn.transaction()?;
        delete_row(&tx, folder_id, rel)?;
        tx.commit()?;
        Ok(())
    }

    // ── Consulta ─────────────────────────────────────────────────────

    pub fn list(&self, folder_id: i64, prefix: &str, limit: usize, offset: usize) -> anyhow::Result<Vec<FileEntry>> {
        self.root_of(folder_id)?;
        let conn = lock(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT rel, kind, size, mtime, indexed, note FROM files
             WHERE folder_id = ?1 AND substr(rel, 1, length(?2)) = ?2
             ORDER BY rel LIMIT ?3 OFFSET ?4",
        )?;
        let rows = stmt.query_map(
            params![folder_id, prefix, limit.clamp(1, 1000) as i64, offset as i64],
            |r| {
                Ok(FileEntry {
                    folder_id,
                    path: r.get(0)?,
                    kind: r.get(1)?,
                    size: r.get(2)?,
                    modified: r.get(3)?,
                    indexed: r.get(4)?,
                    note: r.get(5)?,
                })
            },
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn search(&self, query: &str, folder_id: Option<i64>, limit: usize) -> anyhow::Result<Vec<Hit>> {
        let expr = fts_match_query(query);
        if expr.is_empty() {
            return Ok(Vec::new());
        }
        let found: Vec<(i64, String, String)> = {
            let conn = lock(&self.conn);
            let mut stmt = conn.prepare(
                "SELECT f.folder_id, f.rel, f.kind FROM files_fts
                 JOIN files f ON f.id = files_fts.rowid
                 WHERE files_fts MATCH ?1 AND (?2 IS NULL OR f.folder_id = ?2)
                 ORDER BY bm25(files_fts, 4.0, 1.0) LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![expr, folder_id, limit.clamp(1, 100) as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let terms: Vec<&str> = expr.split(" OR ").map(|t| t.trim_matches('"')).collect();
        Ok(found
            .into_iter()
            .filter_map(|(folder_id, path, kind)| {
                // La puerta de lectura decide también lo que se enseña aquí.
                let text = self.content(folder_id, &path).ok()?.0;
                Some(Hit { folder_id, snippet: snippet(&text, &terms), path, kind })
            })
            .collect())
    }

    /// Lectura bajo demanda, por líneas (la primera es la 1).
    pub fn read(&self, folder_id: i64, rel: &str, start_line: usize, max_lines: usize) -> anyhow::Result<ReadResult> {
        let (content, note, clipped) = self.content(folder_id, rel)?;
        let start = start_line.max(1);
        let total_lines = content.lines().count();
        let wanted = max_lines.clamp(1, 5000);
        let joined = content.lines().skip(start - 1).take(wanted).collect::<Vec<_>>().join("\n");
        let text: String = joined.chars().take(MAX_READ_CHARS).collect();
        let truncated = clipped || text.len() < joined.len() || start - 1 + wanted < total_lines;
        Ok(ReadResult {
            folder_id,
            path: rel.to_string(),
            kind: Kind::of(rel).label().to_string(),
            start_line: start,
            total_lines,
            text,
            truncated,
            note,
        })
    }

    /// (texto ya tapado, aviso, recortado). Única puerta a un fichero.
    fn content(&self, folder_id: i64, rel: &str) -> anyhow::Result<(String, Option<String>, bool)> {
        let root = self.root_of(folder_id)?;
        let path = self.resolve(&root, rel)?;
        let kind = Kind::of(rel);
        if kind.is_media() {
            let meta = std::fs::metadata(&path)?;
            let row: Option<(i64, i64, Option<String>, Option<String>)> = lock(&self.conn)
                .query_row(
                    "SELECT size, mtime, extracted, note FROM files WHERE folder_id = ?1 AND rel = ?2",
                    params![folder_id, rel],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            return Ok(match row {
                Some((size, mtime, text, note)) if size == meta.len() as i64 && mtime == mtime_of(&meta) => {
                    (text.unwrap_or_default(), note, false)
                }
                _ => (String::new(), Some("el fichero cambió o no está indexado todavía".into()), false),
            });
        }
        match extract::read_text(&path)? {
            None => Ok((String::new(), Some("fichero binario".into()), false)),
            Some(text) if secrets::has_private_key(&text) => bail!("fichero con una clave privada: no se lee"),
            Some(text) => {
                let clipped = std::fs::metadata(&path)?.len() > extract::MAX_TEXT_BYTES;
                Ok((secrets::redact(&text), None, clipped))
            }
        }
    }

    /// Ruta real de `rel` dentro de `root`, o error. Ni `..`, ni enlaces que
    /// salgan de la carpeta, ni secretos.
    fn resolve(&self, root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
        let requested = Path::new(rel);
        let plain = !rel.is_empty()
            && !(cfg!(windows) && rel.contains(':'))
            && requested.components().all(|c| matches!(c, Component::Normal(_)));
        if !plain {
            bail!("ruta no válida: debe ser relativa a la carpeta");
        }
        if !same_place(root) {
            bail!("la carpeta no está disponible");
        }
        let real = std::fs::canonicalize(root.join(requested)).map_err(|_| anyhow!("no existe: {rel}"))?;
        let inside = real.strip_prefix(root).map_err(|_| anyhow!("la ruta sale de la carpeta"))?;
        if real.starts_with(&self.data_dir) || !allowed(inside) || !allowed(requested) || !real.is_file() {
            bail!("fichero no disponible en la bóveda");
        }
        Ok(real)
    }
}

enum FileOutcome {
    Indexed,
    Secret,
    FolderGone,
}

fn delete_row(conn: &Connection, folder_id: i64, rel: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM files_fts WHERE rowid IN (SELECT id FROM files WHERE folder_id = ?1 AND rel = ?2)",
        params![folder_id, rel],
    )?;
    conn.execute("DELETE FROM files WHERE folder_id = ?1 AND rel = ?2", params![folder_id, rel])?;
    Ok(())
}

/// Carpetas que guardan credenciales (no basta con saltarlas al recorrer:
/// tampoco se pueden añadir como raíz).
fn is_private_dir(name: &str) -> bool {
    [".ssh", ".aws", ".gnupg", ".azure", ".kube", ".docker", ".password-store", ".tylluan"]
        .iter()
        .any(|d| name.eq_ignore_ascii_case(d))
}

/// Ningún directorio excluido ni nombre de secreto en la ruta relativa.
fn allowed(rel: &Path) -> bool {
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let Some((file, dirs)) = parts.split_last() else {
        return false;
    };
    !secrets::is_secret_file(file) && !dirs.iter().any(|d| secrets::is_excluded_dir(d))
}

/// La raíz guardada era la ruta real; si ahora resuelve a otro sitio (la
/// cambiaron por un enlace) deja de valer.
fn same_place(root: &Path) -> bool {
    std::fs::canonicalize(root).is_ok_and(|real| real == root && real.is_dir())
}

fn display_path(stored: &str) -> String {
    match stored.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => stored.strip_prefix(r"\\?\").unwrap_or(stored).to_string(),
    }
}

fn slash_path(rel: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    parts.map(|p| p.join("/"))
}

fn mtime_of(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Primera línea que contiene algún término; si ninguna, la primera.
fn snippet(text: &str, terms: &[&str]) -> String {
    let line = text
        .lines()
        .find(|l| {
            let indexed = fts_index_text(l);
            indexed.split_whitespace().any(|w| terms.contains(&w))
        })
        .or_else(|| text.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("");
    line.trim().chars().take(240).collect()
}
