//! Remove the contents of secret files from the result stored in tool events.
//!
//! The model still receives the full result.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::file::Kind;
use super::path;
use crate::turns::AuditResultProjector;

const REDACTED: &str = "[REDACTED]";

const SECRET_NAMES: &[&str] = &[
    ".env",
    ".envrc",
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".git-credentials",
    ".htpasswd",
    "credentials",
    "credentials.json",
    "credentials.toml",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];

const SECRET_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"];

pub(super) fn projector(root: Arc<PathBuf>, kind: Kind) -> Option<AuditResultProjector> {
    match kind {
        Kind::Read => Some(Arc::new(move |request, result| {
            redact_read(&root, request, result)
        })),
        Kind::Grep => Some(Arc::new(move |request, result| {
            redact_grep(&root, request, result)
        })),
        Kind::Shell => Some(Arc::new(move |request, result| {
            redact_shell(&root, request, result)
        })),
        Kind::List | Kind::Write | Kind::ApplyPatch | Kind::Delete => None,
    }
}

fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_NAMES.contains(&name.as_str())
        || name.starts_with(".env.")
        || name.ends_with(".env")
        || SECRET_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

fn names_secret(candidate: &Path) -> bool {
    candidate
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_secret_name)
}

/// True when `raw` or the file it resolves to has a secret file name.
/// A path that does not resolve is treated as secret.
fn is_secret_path(root: &Path, raw: &str) -> bool {
    if names_secret(Path::new(raw)) {
        return true;
    }
    match path::resolve(root, raw) {
        Ok(resolved) => names_secret(&resolved),
        Err(_) => true,
    }
}

fn redact_field(value: &mut Value, key: &str) {
    if let Some(field) = value.get_mut(key) {
        *field = Value::String(REDACTED.to_string());
    }
}

fn redact_read(root: &Path, request: &Value, result: &Value) -> Value {
    let mut logged = result.clone();
    let raw = request.get("path").and_then(Value::as_str).unwrap_or("");
    if logged.get("text").is_some() && is_secret_path(root, raw) {
        redact_field(&mut logged, "text");
    }
    logged
}

fn redact_grep(root: &Path, request: &Value, result: &Value) -> Value {
    let mut logged = result.clone();
    let Some(matches) = logged.get_mut("matches").and_then(Value::as_array_mut) else {
        return logged;
    };
    let start = request.get("path").and_then(Value::as_str).unwrap_or("");
    let all = !start.is_empty() && is_secret_path(root, start);
    let mut seen: HashMap<String, bool> = HashMap::new();
    for item in matches {
        let raw = item
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let secret = all
            || match seen.get(&raw) {
                Some(secret) => *secret,
                None => {
                    let secret = is_secret_path(root, &raw);
                    seen.insert(raw, secret);
                    secret
                }
            };
        if secret {
            redact_field(item, "text");
        }
    }
    logged
}

/// Words of a shell command that get a symlink lookup. Later words use the name only.
const MAX_SHELL_LOOKUPS: usize = 64;

fn command_names_secret(root: &Path, command: &str) -> bool {
    command
        .split(|ch: char| ch.is_whitespace() || "'\";|&<>()=`$:".contains(ch))
        .filter(|word| !word.is_empty())
        .enumerate()
        .any(|(index, word)| {
            names_secret(Path::new(word))
                || (index < MAX_SHELL_LOOKUPS
                    && path::resolve(root, word).is_ok_and(|resolved| names_secret(&resolved)))
        })
}

fn redact_shell(root: &Path, request: &Value, result: &Value) -> Value {
    let mut logged = result.clone();
    let command = request.get("command").and_then(Value::as_str).unwrap_or("");
    if command_names_secret(root, command) {
        redact_field(&mut logged, "stdout");
        redact_field(&mut logged, "stderr");
    }
    logged
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::{REDACTED, is_secret_name, redact_grep, redact_read, redact_shell};

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("harn-audit-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("dir: {error:?}"));
            Self(dir)
        }

        fn write(&self, name: &str) {
            std::fs::write(self.0.join(name), "body")
                .unwrap_or_else(|error| panic!("write: {error:?}"));
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn secret_names_cover_env_key_and_credential_files() {
        for name in [
            ".env",
            ".env.local",
            ".ENV",
            ".envrc",
            "prod.env",
            "id_ed25519",
            "tls.key",
            "cert.pem",
            ".npmrc",
        ] {
            assert!(is_secret_name(name), "{name}");
        }
        for name in ["environment.md", "main.rs", "id_ed25519.pub", "keys.rs"] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn read_of_a_secret_file_is_redacted() {
        let dir = Dir::new("read");
        dir.write(".env");
        dir.write("notes.md");
        let result = json!({"ok": true, "text": "body", "start": 1, "lines": 1});
        let logged = redact_read(dir.path(), &json!({"path": ".env"}), &result);
        assert_eq!(
            logged,
            json!({"ok": true, "text": REDACTED, "start": 1, "lines": 1})
        );
        assert_eq!(
            redact_read(dir.path(), &json!({"path": "notes.md"}), &result),
            result
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_through_a_symlink_to_a_secret_file_is_redacted() {
        let dir = Dir::new("link");
        dir.write(".env");
        std::os::unix::fs::symlink(".env", dir.path().join("plain"))
            .unwrap_or_else(|error| panic!("link: {error:?}"));
        let result = json!({"ok": true, "text": "body"});
        let logged = redact_read(dir.path(), &json!({"path": "plain"}), &result);
        assert_eq!(logged["text"], REDACTED);
    }

    #[test]
    fn grep_redacts_only_matches_from_secret_files() {
        let dir = Dir::new("grep");
        dir.write(".env");
        dir.write("notes.md");
        let result = json!({"ok": true, "matches": [
            {"path": ".env", "line": 1, "text": "body"},
            {"path": "notes.md", "line": 1, "text": "body"}
        ]});
        let logged = redact_grep(dir.path(), &json!({"pattern": "body"}), &result);
        assert_eq!(logged["matches"][0]["text"], REDACTED);
        assert_eq!(logged["matches"][1]["text"], "body");
    }

    #[test]
    fn shell_that_names_a_secret_file_keeps_its_exit_code() {
        let dir = Dir::new("shell");
        dir.write(".env");
        let result = json!({"ok": true, "exit_code": 0, "stdout": "body", "stderr": "body"});
        let logged = redact_shell(dir.path(), &json!({"command": "head <.env"}), &result);
        assert_eq!(logged["stdout"], REDACTED);
        assert_eq!(logged["stderr"], REDACTED);
        assert_eq!(logged["ok"], true);
        assert_eq!(logged["exit_code"], 0);
        assert_eq!(
            redact_shell(dir.path(), &json!({"command": "cargo test"}), &result),
            result
        );
    }
}
