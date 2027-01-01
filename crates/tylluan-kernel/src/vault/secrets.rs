//! 2bis.5: lo que la bóveda ni indexa ni lee.
//!
//! La lista de nombres replica la de `guilds/core/_security.py` (hay prueba que
//! falla si allí aparece un nombre nuevo que aquí no esté) y añade las
//! convenciones habituales de claves y credenciales.

use std::sync::OnceLock;

/// Directorios que no se recorren: secretos y ruido de construcción.
const SKIP_DIRS: &[&str] = &[
    ".git", ".venv", "__pycache__", "node_modules", "target", ".pytest_cache", ".mypy_cache",
    ".ruff_cache", ".ssh", ".aws", ".gnupg", ".azure", ".kube", ".docker", ".tylluan",
    ".gemini", ".anthropic", ".claude", ".codex", ".password-store",
];

const SECRET_NAMES: &[&str] = &[
    "tylluan.db", "silva.db", "mailbox.db", "vault.db", ".env", ".envrc", ".tylluan-token",
    ".forja-token", ".tylluan-db-key", "tylluan-nexus.pid", "cargo.lock", "package-lock.json",
    "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", ".netrc", "_netrc", ".npmrc", ".pypirc",
    ".git-credentials", ".htpasswd", "credentials", "authorized_keys", "known_hosts",
    "kubeconfig", "tylluan.toml", "oauth_jwt_secret", ".tylluan-defense-key", "auth.json",
];

const SECRET_EXTENSIONS: &[&str] = &[
    "key", "pem", "p12", "pfx", "token", "secret", "keystore", "jks", "kdbx", "ppk", "asc",
    "gpg", "ovpn", "db", "sqlite", "sqlite3", "tfstate", "tfvars",
];

/// ¿Se salta este directorio entero?
pub fn is_excluded_dir(name: &str) -> bool {
    let n = normalize(name);
    SKIP_DIRS.contains(&n.as_str())
}

/// ¿Es un fichero de secretos por su nombre?
pub fn is_secret_file(name: &str) -> bool {
    let n = normalize(name);
    if SECRET_NAMES.contains(&n.as_str()) || n.starts_with(".env") || n.starts_with("id_") {
        return true;
    }
    // `algo.env`, `prod.env.local`
    if n.split('.').skip(1).any(|part| part == "env") {
        return true;
    }
    // La extension, o la anterior si es una copia: `server.key.bak`.
    let mut parts = n.split('.').skip(1).collect::<Vec<_>>();
    while parts.last().is_some_and(|p| ["bak", "old", "orig", "backup", "copy", "1"].contains(p)) {
        parts.pop();
    }
    if parts.last().is_some_and(|p| SECRET_EXTENSIONS.contains(p)) {
        return true;
    }
    // `secrets.yaml`, `credentials.json`: solo en formatos de datos, para no
    // ocultar el código que se llama así (`secrets.rs`).
    let (stem, ext) = n.rsplit_once('.').unwrap_or((n.as_str(), ""));
    // `.credentials.json`: el punto inicial no cambia lo que es.
    let stem = stem.trim_start_matches('.');
    let data = matches!(ext, "json" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "txt" | "xml" | "properties");
    data && ["secret", "secrets", "credential", "credentials", "service-account", "client_secret"]
        .iter()
        .any(|s| stem.starts_with(s))
}

/// Windows ignora mayúsculas y los puntos/espacios finales, y `nombre:flujo`
/// abre el mismo fichero: se compara sobre la forma normalizada.
fn normalize(name: &str) -> String {
    let base = name.split(':').next().unwrap_or(name);
    base.trim_end_matches([' ', '.']).to_lowercase()
}

/// Contenido que excluye el fichero entero: una clave privada.
pub fn has_private_key(text: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY( BLOCK)?-----").expect("regex fija")
    })
    .is_match(text)
}

/// Tapa credenciales sueltas dentro de ficheros que sí se sirven. A propósito
/// más estrecha que `logging::scrub`, que borraría rutas y hashes del código.
pub fn redact(text: &str) -> String {
    static RE: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let patterns = RE.get_or_init(|| {
        [
            r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{4,}",
            r"sk-[A-Za-z0-9_-]{16,}",
            r"AKIA[0-9A-Z]{16}",
            r"gh[pousr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"xox[abprs]-[A-Za-z0-9-]{10,}",
            r"hf_[A-Za-z0-9]{20,}",
            r"(?i)bearer\s+[A-Za-z0-9._+/=-]{16,}",
        ]
        .iter()
        .map(|p| regex::Regex::new(p).expect("regex fija"))
        .collect()
    });
    let mut out = crate::security::redaction::scrub_registered(text);
    for re in patterns {
        out = re.replace_all(&out, "\u{ab}secreto\u{bb}").into_owned();
    }
    static ASSIGN: OnceLock<regex::Regex> = OnceLock::new();
    let assign = ASSIGN.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b([a-z0-9_]*(?:password|passwd|secret|api_?key|token)["']?\s*[=:]\s*)(["']?)([A-Za-z0-9+/_.!@#$%^&*=-]{8,})"#,
        )
        .expect("regex fija")
    });
    // Sin comillas y sin cifras es casi siempre codigo (`token = current_token`).
    assign
        .replace_all(&out, |c: &regex::Captures<'_>| {
            if c[2].is_empty() && !c[3].bytes().any(|b| b.is_ascii_digit()) {
                c[0].to_string()
            } else {
                format!("{}{}\u{ab}secreto\u{bb}", &c[1], &c[2])
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_de_secretos() {
        for n in [
            ".env", ".ENV", ".env.local", "prod.env", ".env. ", ".env::$DATA", ".tylluan-token",
            "identity.key", "server.key.bak", "id_ecdsa", "secrets.yaml", "credentials.json",
            "almacen.sqlite3", ".npmrc",
        ] {
            assert!(is_secret_file(n), "{n} debe excluirse");
        }
        for n in ["main.rs", "secrets.rs", "auth.token.ts", "user.db.py", "environment.md", "keyboard.py", "notas.txt"] {
            assert!(!is_secret_file(n), "{n} no debe excluirse");
        }
    }

    #[test]
    fn cubre_la_lista_de_los_guilds() {
        let py = include_str!("../../../../guilds/core/_security.py");
        let block = py.split("SKIP_FILES = {").nth(1).and_then(|s| s.split("\n}").next()).expect("SKIP_FILES");
        let code: String = block.lines().map(|l| l.split('#').next().unwrap_or("")).collect();
        let names: Vec<&str> = code.split('"').skip(1).step_by(2).collect();
        assert!(names.len() >= 10, "parser: {names:?}");
        for n in names {
            assert!(is_secret_file(n), "'{n}' está en _security.py y no en la bóveda");
        }
    }

    #[test]
    fn redacta_credenciales_sin_romper_codigo() {
        let code = "let ruta = crates/tylluan_kernel/src/transport/server/handlers;";
        assert_eq!(redact(code), code);
        let asigna = "let token = current_token();";
        assert_eq!(redact(asigna), asigna);
        let sucio = "API_KEY=abcd1234efgh5678\nclave ghp_abcdefghijklmnopqrstuvwxyz012345";
        let limpio = redact(sucio);
        assert!(!limpio.contains("abcd1234efgh5678") && !limpio.contains("ghp_abcdef"), "{limpio}");
    }
}

#[cfg(test)]
mod propios_tests {
    use super::is_secret_file;

    #[test]
    fn secretos_propios_y_de_arneses_no_entran_en_la_boveda() {
        // Los mismos nombres que `tylluan-cli backup --with-secrets` trata como secretos.
        for n in ["oauth_jwt_secret", ".tylluan-defense-key", ".tylluan-db-key", ".credentials.json", "auth.json", "OAUTH_JWT_SECRET."] {
            assert!(is_secret_file(n), "{n} deberia estar excluido");
        }
        for n in ["auth.rs", "secrets.rs", "oauth.md"] {
            assert!(!is_secret_file(n), "{n} es codigo o texto normal");
        }
    }
}
