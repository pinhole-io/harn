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
    Ok(canon)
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
    }

    #[test]
    fn an_existing_directory_is_canonical() {
        let path = std::env::temp_dir();
        let raw = path.to_string_lossy();
        let canon = validate_workspace(&raw).expect("temp dir");
        assert!(canon.is_absolute());
        assert!(canon.parent().is_some());
    }
}
