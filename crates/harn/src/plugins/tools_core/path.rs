//! Resolve a user path.
//!
//! A relative path starts at `root`.
//! Absolute paths, parent escapes, and external symlinks are rejected.
//! An existing path is canonicalized, so a symlink is followed.
//! A missing directory is joined onto the nearest existing directory inside `root`.

use std::path::{Component, Path, PathBuf};

const MAX_SYMLINKS: usize = 8;

/// Resolve `raw`.
///
/// A relative path starts at `root`.
/// An existing path is canonicalized, so a symlink is followed.
/// A missing path canonicalizes the nearest existing directory, then joins the rest.
pub(super) fn resolve(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("invalid path");
    }
    let root = root.canonicalize().map_err(|_| "invalid path")?;
    let mut current = lexical_join(&root, Path::new(raw))?;
    for _ in 0..MAX_SYMLINKS {
        ensure_inside(&root, &current)?;
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current).map_err(|_| "path rejected")?;
                let parent = current.parent().ok_or("path rejected")?;
                let joined = if target.is_absolute() {
                    target
                } else {
                    parent.join(target)
                };
                current = normalize(&joined)?;
            }
            Ok(_) => {
                let resolved = current.canonicalize().map_err(|_| "path rejected")?;
                ensure_inside(&root, &resolved)?;
                return Ok(resolved);
            }
            Err(_) => return join_missing(&root, &current),
        }
    }
    Err("path rejected")
}

/// Resolve `raw` for a write, a patch, or a delete.
///
/// A path inside any `.git` directory is refused. Host `git` runs hooks and
/// commands named in Git config, so a change there runs code outside the sandbox.
pub(super) fn resolve_mutable(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    let resolved = resolve(root, raw)?;
    let root = root.canonicalize().map_err(|_| "invalid path")?;
    let inside = resolved.strip_prefix(&root).map_err(|_| "path rejected")?;
    if inside
        .components()
        .any(|part| part == Component::Normal(".git".as_ref()))
    {
        return Err("git metadata is read-only");
    }
    Ok(resolved)
}

fn lexical_join(root: &Path, raw: &Path) -> Result<PathBuf, &'static str> {
    if raw.is_absolute() {
        return Err("path rejected");
    }
    let mut out = root.to_path_buf();
    push_components(&mut out, raw)?;
    ensure_inside(root, &out)?;
    Ok(out)
}

fn normalize(path: &Path) -> Result<PathBuf, &'static str> {
    let mut out = PathBuf::new();
    push_components(&mut out, path)?;
    Ok(out)
}

fn push_components(out: &mut PathBuf, path: &Path) -> Result<(), &'static str> {
    for component in path.components() {
        match component {
            Component::Prefix(_) => return Err("path rejected"),
            Component::RootDir => out.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err("path rejected");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Ok(())
}

fn join_missing(root: &Path, path: &Path) -> Result<PathBuf, &'static str> {
    let mut missing = Vec::new();
    let mut ancestor = path.to_path_buf();
    loop {
        if ancestor.as_os_str() == "/" {
            return Err("invalid path");
        }
        match std::fs::symlink_metadata(&ancestor) {
            Ok(_) => break,
            Err(_) => {
                let name = ancestor.file_name().ok_or("invalid path")?.to_os_string();
                if !ancestor.pop() {
                    return Err("invalid path");
                }
                missing.push(name);
            }
        }
    }
    let ancestor = ancestor.canonicalize().map_err(|_| "invalid path")?;
    ensure_inside(root, &ancestor)?;
    let mut resolved = ancestor;
    for name in missing.into_iter().rev() {
        resolved.push(name);
        ensure_inside(root, &resolved)?;
    }
    Ok(resolved)
}

fn ensure_inside(root: &Path, path: &Path) -> Result<(), &'static str> {
    if path.starts_with(root) {
        Ok(())
    } else {
        Err("path rejected")
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve, resolve_mutable};

    #[test]
    fn missing_parents_stay_inside_the_root() {
        let root = std::env::temp_dir().join(format!("harn-path-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("root");
        let resolved = resolve(&root, "notes/release/checklist.md").expect("path");
        let root = root.canonicalize().expect("canonical root");
        assert!(resolved.starts_with(&root), "{resolved:?}");
        assert!(
            resolved.ends_with("notes/release/checklist.md"),
            "{resolved:?}"
        );
        assert!(resolve(&root, "../outside.txt").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_change_inside_git_metadata_is_refused() {
        let root = std::env::temp_dir().join(format!("harn-path-git-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git/hooks")).expect("git dir");
        std::fs::create_dir_all(root.join("vendor/lib/.git")).expect("nested git dir");
        std::os::unix::fs::symlink(".git/hooks", root.join("hooks-link")).expect("symlink");
        for raw in [
            ".git/config",
            ".git/hooks/post-merge",
            "./.git/info/attributes",
            "hooks-link/pre-commit",
            "vendor/lib/.git/config",
        ] {
            assert_eq!(
                resolve_mutable(&root, raw),
                Err("git metadata is read-only"),
                "{raw}"
            );
        }
        assert!(resolve_mutable(&root, "notes/.gitignore").is_ok());
        assert!(resolve_mutable(&root, ".gitattributes").is_ok());
        let _ = std::fs::remove_dir_all(root);
    }
}
