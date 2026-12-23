//! Validate a per-conversation workspace path.
//!
//! The path must be absolute, exist, be a directory, and not be the filesystem root.
//! Canonicalization resolves symlinks before those checks.

use std::path::{Path, PathBuf};

/// Validate `raw` as a conversation workspace.
pub(crate) fn validate_workspace(raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() || raw.contains('\0') || raw.len() > 4096 {
        return Err("invalid workspace");
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err("workspace must be absolute");
    }
    let canon = path.canonicalize().map_err(|_| "workspace is missing")?;
    if !canon.is_dir() {
        return Err("workspace is not a directory");
    }
    if canon.parent().is_none() {
        return Err("workspace cannot be the root");
    }
    if sensitive_workspace(&canon) {
        return Err("workspace is not allowed");
    }
    Ok(canon)
}

fn sensitive_workspace(path: &Path) -> bool {
    let text = path.to_string_lossy();
    for prefix in ["/etc", "/proc", "/sys", "/dev"] {
        if text == prefix || text.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home.trim());
        if path.starts_with(home.join(".harn")) || path.starts_with(home.join(".ssh")) {
            return true;
        }
    }
    if let Ok(harn_home) = std::env::var("HARN_HOME") {
        let harn_home = harn_home.trim();
        if !harn_home.is_empty() && path.starts_with(Path::new(harn_home)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::validate_workspace;

    #[test]
    fn root_and_relative_paths_fail() {
        assert_eq!(validate_workspace("/"), Err("workspace cannot be the root"));
        assert_eq!(
            validate_workspace("relative"),
            Err("workspace must be absolute")
        );
        assert_eq!(validate_workspace(""), Err("invalid workspace"));
        assert_eq!(validate_workspace("/etc"), Err("workspace is not allowed"));
        assert_eq!(
            validate_workspace("/proc/self"),
            Err("workspace is not allowed")
        );
    }

    #[test]
    fn an_existing_directory_is_canonical() {
        let path = std::env::temp_dir();
        let raw = path.to_string_lossy();
        let canon = validate_workspace(&raw).unwrap_or_else(|error| panic!("temp dir: {error:?}"));
        assert!(canon.is_absolute());
        assert!(canon.parent().is_some());
    }
}
