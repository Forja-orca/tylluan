//! The working copy: what goes into the machine, what came back, and applying
//! it to the original only on request (3t.2). The original is never mounted.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use super::SandboxError;

const MAX_COPY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 20_000;
const MAX_DIFF_BYTES: usize = 32 * 1024;

/// State, credentials, version control and host-only build output.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".claude",
    ".codex",
    ".tylluan",
    "gcloud",
    "target",
    "node_modules",
    ".venv",
];
const SKIP_NAMES: &[&str] = &[
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".tylluan-token",
    ".forja-token",
    "authorized_keys",
    "credentials",
    "credentials.json",
    ".credentials.json",
    "credentials.toml",
    "forja.toml",
    "secrets.toml",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    ".pgpass",
    ".tylluan-db-key",
    ".tylluan-defense-key",
];
const SKIP_PREFIXES: &[&str] = &[".env", "id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];
const SKIP_SUFFIXES: &[&str] = &[
    ".env",
    ".key",
    ".pem",
    ".p12",
    ".pfx",
    ".token",
    ".secret",
    ".db",
    ".sqlite",
    ".sqlite3",
    ".db-wal",
    ".db-shm",
    ".db-journal",
];

/// Name as the filesystem will open it: Windows ignores trailing dots and
/// spaces and treats `:stream` as the same file.
fn folded(name: &str) -> String {
    name.split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_lowercase()
}

pub fn is_protected_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&folded(name).as_str())
}

pub fn is_secret_file(name: &str) -> bool {
    let n = folded(name);
    SKIP_NAMES.contains(&n.as_str())
        || SKIP_PREFIXES.iter().any(|p| n.starts_with(p))
        || SKIP_SUFFIXES.iter().any(|s| n.ends_with(s))
        || ((n.ends_with(".toml") || n.contains(".toml.bak"))
            && ["tylluan", "agents", "forja"]
                .iter()
                .any(|p| n.starts_with(p)))
}

/// The GitHub CLI token file, only telling by its directory.
fn is_gh_hosts(path: &Path) -> bool {
    path.ends_with("gh/hosts.yml")
}

/// The folder a caller may hand to the sandbox.
/// `jail`: for a restricted caller, the only tree it may name.
pub fn resolve_source(
    folder: &str,
    data_dir: &Path,
    jail: Option<&Path>,
) -> Result<PathBuf, SandboxError> {
    let denied = |m: &str| SandboxError::Denied(format!("folder '{folder}' {m}"));
    if folder.starts_with("\\\\") || folder.starts_with("//") {
        return Err(denied("is a network or device path"));
    }
    let path = std::fs::canonicalize(folder).map_err(|_| denied("does not exist"))?;
    if !path.is_dir() {
        return Err(denied("is not a directory"));
    }
    if path.parent().is_none() {
        return Err(denied("is a filesystem root"));
    }
    if path.components().any(|c| {
        matches!(c, Component::Normal(n) if {
            let n = folded(&n.to_string_lossy());
            n != "target" && n != "node_modules" && SKIP_DIRS.contains(&n.as_str())
        })
    }) {
        return Err(denied("is inside a credentials or state directory"));
    }
    if let Ok(data) = std::fs::canonicalize(data_dir)
        && path.starts_with(&data)
    {
        return Err(denied("is Tylluan's own data"));
    }
    if let Some(jail) = jail {
        let jail = std::fs::canonicalize(jail).map_err(|_| denied("cannot be checked"))?;
        if !path.starts_with(&jail) {
            return Err(denied(
                "is outside the allowed root for a restricted caller",
            ));
        }
    }
    Ok(path)
}

fn hash_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher.finalize().into())
}

/// Relative path (with `/`) to content hash.
pub type Manifest = BTreeMap<String, [u8; 32]>;

#[derive(Debug, Default)]
pub struct Scan {
    pub files: Vec<(String, PathBuf)>,
    pub skipped: Vec<String>,
}

/// Regular files under `root`, minus links, protected directories, secrets and
/// Tylluan's data. Links are never followed: the guest can create them.
pub fn scan(root: &Path, data_dir: &Path) -> Result<Scan, SandboxError> {
    let data = std::fs::canonicalize(data_dir).ok();
    let mut out = Scan::default();
    let mut bytes = 0u64;
    let mut pending = vec![(root.to_path_buf(), String::new())];
    let failed = |e: std::io::Error| SandboxError::Failed(format!("reading the folder: {e}"));
    while let Some((dir, prefix)) = pending.pop() {
        for entry in std::fs::read_dir(&dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let path = entry.path();
            let kind = entry.file_type().map_err(failed)?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                out.skipped.push(format!("{prefix}<non UTF-8 name>"));
                continue;
            };
            let rel = format!("{prefix}{name}");
            if kind.is_symlink() {
                out.skipped.push(rel);
            } else if kind.is_dir() {
                if is_protected_dir(&name) || data.as_ref().is_some_and(|d| *d == path) {
                    out.skipped.push(format!("{rel}/"));
                } else {
                    pending.push((path, format!("{rel}/")));
                }
            } else if !kind.is_file() || is_secret_file(&name) || is_gh_hosts(&path) {
                out.skipped.push(rel);
            } else {
                bytes += entry.metadata().map_err(failed)?.len();
                if bytes > MAX_COPY_BYTES || out.files.len() >= MAX_FILES {
                    return Err(SandboxError::Denied(format!(
                        "folder is larger than {MAX_FILES} files or {} MiB",
                        MAX_COPY_BYTES / (1024 * 1024)
                    )));
                }
                out.files.push((rel, path));
            }
        }
    }
    out.files.sort();
    out.skipped.sort();
    Ok(out)
}

/// Copies `source` into the (already mounted) `work` directory.
pub fn copy_into(
    source: &Path,
    work: &Path,
    data_dir: &Path,
) -> Result<(Manifest, Vec<String>), SandboxError> {
    let scan = scan(source, data_dir)?;
    let mut manifest = Manifest::new();
    let failed = |e: std::io::Error| SandboxError::Failed(format!("copying the folder: {e}"));
    for (rel, path) in scan.files {
        let target = work.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        std::fs::copy(&path, &target).map_err(failed)?;
        manifest.insert(rel, hash_file(&target).map_err(failed)?);
    }
    Ok((manifest, scan.skipped))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Change {
    pub path: String,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Hash of the new content, so apply writes exactly what was reviewed.
    #[serde(skip)]
    pub new_hash: Option<[u8; 32]>,
}

fn text_of(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DIFF_BYTES as u64 {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

/// One hunk: the lines between the common head and the common tail.
pub fn line_diff(path: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (minus, plus) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let start = |len: usize| if len == 0 { head } else { head + 1 };
    let mut out = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
        start(minus.len()),
        minus.len(),
        start(plus.len()),
        plus.len()
    );
    for (sign, lines) in [('-', minus), ('+', plus)] {
        for line in lines {
            out.push(sign);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// What the machine left in `work`, compared with what went in.
pub fn changes(
    source: &Path,
    work: &Path,
    manifest: &Manifest,
    data_dir: &Path,
) -> Result<(Vec<Change>, Vec<String>), SandboxError> {
    let after = scan(work, data_dir)?;
    let failed = |e: std::io::Error| SandboxError::Failed(format!("reading the result: {e}"));
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut shown = 0usize;
    for (rel, path) in &after.files {
        seen.insert(rel.as_str());
        let hash = hash_file(path).map_err(failed)?;
        let kind = match manifest.get(rel) {
            Some(old) if *old == hash => continue,
            Some(_) => Kind::Modified,
            None => Kind::Added,
        };
        let old = match kind {
            Kind::Modified => text_of(&source.join(rel)),
            _ => Some(String::new()),
        };
        let diff = old
            .zip(text_of(path))
            .map(|(old, new)| line_diff(rel, &old, &new))
            .filter(|d| shown + d.len() <= MAX_DIFF_BYTES);
        shown += diff.as_ref().map_or(0, String::len);
        out.push(Change {
            path: rel.clone(),
            kind,
            diff,
            new_hash: Some(hash),
        });
    }
    for rel in manifest.keys().filter(|r| !seen.contains(r.as_str())) {
        out.push(Change {
            path: rel.clone(),
            kind: Kind::Deleted,
            diff: None,
            new_hash: None,
        });
    }
    Ok((out, after.skipped))
}

/// A change path must stay a plain relative path below the original folder,
/// through no link and into no protected place. Names are judged twice: as
/// written, and as the filesystem resolves them (NTFS also opens `.git` as
/// `GIT~1`). `source` and `data` must be canonical.
fn safe_target(source: &Path, rel: &str, data: Option<&Path>) -> Result<PathBuf, SandboxError> {
    let denied = || SandboxError::Denied(format!("'{rel}' is not a path that can be written"));
    let parts: Vec<&str> = rel.split('/').collect();
    let protected_name =
        |name: &str, last: bool| is_protected_dir(name) || (last && is_secret_file(name));
    let mut target = source.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        let plain = !part.is_empty()
            && *part != "."
            && *part != ".."
            && !part.contains(['\\', ':', '\0'])
            && !part.ends_with(['.', ' ']);
        let last = i + 1 == parts.len();
        if !plain || protected_name(part, last) || (last && is_gh_hosts(&target.join(part))) {
            return Err(denied());
        }
        target.push(part);
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() => return Err(denied()),
            Ok(_) => {
                let real = std::fs::canonicalize(&target).map_err(|_| denied())?;
                let name = real.file_name().map(|n| n.to_string_lossy().into_owned());
                if !real.starts_with(source)
                    || name.is_none_or(|n| protected_name(&n, last))
                    || data.is_some_and(|d| real.starts_with(d))
                {
                    return Err(denied());
                }
            }
            Err(_) => {}
        }
    }
    if data.is_some_and(|d| target.starts_with(d)) {
        return Err(denied());
    }
    Ok(target)
}

/// Writes the reviewed changes into the original folder. All checks run before
/// the first write, so a conflict leaves the folder untouched.
pub fn apply(
    source: &Path,
    work: &Path,
    manifest: &Manifest,
    changes: &[Change],
    data_dir: &Path,
) -> Result<usize, SandboxError> {
    let source = std::fs::canonicalize(source)
        .map_err(|_| SandboxError::Denied("the original folder is gone".into()))?;
    let data = std::fs::canonicalize(data_dir).ok();
    let mut plan = Vec::new();
    for change in changes {
        let target = safe_target(&source, &change.path, data.as_deref())?;
        let current = hash_file(&target).ok();
        let unchanged = match change.kind {
            Kind::Added => std::fs::symlink_metadata(&target).is_err(),
            _ => current.is_some() && current.as_ref() == manifest.get(&change.path),
        };
        if !unchanged {
            return Err(SandboxError::Denied(format!(
                "'{}' changed in the original since the copy; nothing was applied",
                change.path
            )));
        }
        let from = work.join(&change.path);
        if let Some(expected) = change.new_hash {
            let regular = std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_file());
            if !regular || hash_file(&from).ok() != Some(expected) {
                return Err(SandboxError::Denied(format!(
                    "'{}' changed after it was reviewed; nothing was applied",
                    change.path
                )));
            }
        }
        plan.push((change.kind, from, target));
    }
    let failed = |e: std::io::Error| SandboxError::Failed(format!("applying: {e}"));
    plan.sort_by_key(|(kind, ..)| *kind != Kind::Deleted);
    for (kind, from, target) in &plan {
        if *kind == Kind::Deleted {
            std::fs::remove_file(target).map_err(failed)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(failed)?;
            }
            std::fs::copy(from, target).map_err(failed)?;
        }
    }
    Ok(plan.len())
}
