//! U67e (CLASE A, T5892) - repair command for MCP client configs that still
//! carry the bearer token inside a URL ("/sse?token=..."), as written by
//! older versions of `POST /api/v1/setup-hint/apply`.
//!
//! `tylluan-cli setup-hint repair [--client claude_desktop] [--confirm]`:
//!   1. Locates the client config (same paths as the kernel apply) and its `.bak`.
//!   2. Dry-run (default): reports which files contain `token=` in any string.
//!   3. With `--confirm`: rewrites each affected file redacting the token query
//!      parameter from every URL string. It NEVER deletes a file (operator
//!      decision, T5892) and never touches anything else in the JSON.
//!      Idempotent: a second run finds nothing left to redact.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Report for one scanned/repaired file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairReport {
    pub path: PathBuf,
    pub existed: bool,
    pub redactions: usize,
    pub written: bool,
}

/// Remove `?token=<v>` / `&token=<v>` from a URL string, keeping the rest of
/// the query intact. Returns the URL unchanged when it has no token param.
pub fn redact_token_in_url(url: &str) -> String {
    let Some(qpos) = url.find('?') else {
        return url.to_string();
    };
    let (base, query) = url.split_at(qpos);
    let pairs: Vec<&str> = query[1..].split('&').filter(|p| !p.is_empty()).collect();
    let kept: Vec<&str> = pairs.iter().copied().filter(|p| !p.starts_with("token=")).collect();
    if kept.len() == pairs.len() {
        return url.to_string();
    }
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// Strip `token=...` query params from every string value in the JSON tree.
/// Returns the number of strings redacted.
pub fn redact_token_queries(value: &mut serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(s) => {
            let redacted = redact_token_in_url(s);
            if redacted != *s {
                *s = redacted;
                1
            } else {
                0
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().map(redact_token_queries).sum(),
        serde_json::Value::Object(map) => map.values_mut().map(redact_token_queries).sum(),
        _ => 0,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(PathBuf::from)
}

/// Same resolution as the kernel's setup_hint_apply_handler.
pub fn client_config_path(client: &str) -> Option<PathBuf> {
    match client {
        "claude_desktop" => {
            if cfg!(target_os = "windows") {
                std::env::var("APPDATA")
                    .ok()
                    .map(|a| PathBuf::from(a).join("Claude").join("claude_desktop_config.json"))
                    .or_else(|| home_dir().map(|h| h.join(".claude").join("claude_desktop_config.json")))
            } else {
                home_dir().map(|h| h.join(".claude").join("claude_desktop_config.json"))
            }
        }
        _ => None,
    }
}

/// Repair one file. Dry-run (confirm=false) only counts; confirm=true writes
/// the redacted JSON back. Missing file is a report, not an error.
pub fn repair_file(path: &Path, confirm: bool) -> Result<RepairReport> {
    if !path.exists() {
        return Ok(RepairReport {
            path: path.to_path_buf(),
            existed: false,
            redactions: 0,
            written: false,
        });
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("leyendo {}", path.display()))?;
    let mut json: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("{} no es JSON valido", path.display()))?;
    let redactions = redact_token_queries(&mut json);
    let written = if redactions > 0 && confirm {
        let out = serde_json::to_string_pretty(&json)?;
        std::fs::write(path, out).with_context(|| format!("escribiendo {}", path.display()))?;
        true
    } else {
        false
    };
    Ok(RepairReport {
        path: path.to_path_buf(),
        existed: true,
        redactions,
        written,
    })
}

/// Repair the config of `client` and its `.bak` (the .bak is never deleted).
pub fn repair_client(client: &str, confirm: bool) -> Result<Vec<RepairReport>> {
    let Some(config) = client_config_path(client) else {
        bail!("cliente no soportado para repair: '{client}' (soporta: claude_desktop)");
    };
    let mut reports = vec![repair_file(&config, confirm)?];
    let bak = config.with_extension("json.bak");
    if bak != config {
        reports.push(repair_file(&bak, confirm)?);
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_token_query_keeps_other_params() {
        assert_eq!(
            redact_token_in_url("http://h:47004/sse?token=ABC&foo=1"),
            "http://h:47004/sse?foo=1"
        );
        assert_eq!(
            redact_token_in_url("http://h:47004/sse?foo=1&token=ABC"),
            "http://h:47004/sse?foo=1"
        );
        assert_eq!(redact_token_in_url("http://h:47004/sse?token=ABC"), "http://h:47004/sse");
        assert_eq!(redact_token_in_url("http://h:47004/sse?foo=1"), "http://h:47004/sse?foo=1");
        assert_eq!(redact_token_in_url("http://h:47004/sse"), "http://h:47004/sse");
    }

    #[test]
    fn redacts_recursively_counts_and_is_idempotent() {
        let mut v = serde_json::json!({
            "mcpServers": {
                "tylluan": { "type": "sse", "url": "http://h/sse?token=SECRET" },
                "other": { "url": "http://h/sse" },
                "list": ["http://h/sse?token=S2&x=1"]
            }
        });
        assert_eq!(redact_token_queries(&mut v), 2);
        assert_eq!(v["mcpServers"]["tylluan"]["url"], "http://h/sse");
        assert_eq!(v["mcpServers"]["list"][0], "http://h/sse?x=1");
        assert_eq!(redact_token_queries(&mut v), 0);
    }

    #[test]
    fn repair_file_dry_run_does_not_write_confirm_writes() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("claude_desktop_config.json");
        std::fs::write(&f, r#"{"mcpServers":{"tylluan":{"type":"sse","url":"http://h/sse?token=TOK"}}}"#).unwrap();
        let r1 = repair_file(&f, false).unwrap();
        assert_eq!(r1.redactions, 1);
        assert!(!r1.written);
        assert!(std::fs::read_to_string(&f).unwrap().contains("token=TOK"));
        let r2 = repair_file(&f, true).unwrap();
        assert_eq!(r2.redactions, 1);
        assert!(r2.written);
        assert!(!std::fs::read_to_string(&f).unwrap().contains("TOK"));
        let r3 = repair_file(&f, true).unwrap();
        assert_eq!(r3.redactions, 0);
        assert!(!r3.written);
    }

    #[test]
    fn repair_file_missing_is_reported_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("nope.json");
        let r = repair_file(&f, true).unwrap();
        assert!(!r.existed);
        assert_eq!(r.redactions, 0);
    }
}

