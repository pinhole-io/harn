//! Resolve a user path.
//!
//! A relative path starts at `root`.
//! Absolute paths, parent escapes, and external symlinks are rejected.
//! An existing path is canonicalized, so a symlink is followed.

use std::path::{Component, Path, PathBuf};

const MAX_SYMLINKS: usize = 8;

/// Resolve `raw`.
///
/// A relative path starts at `root`.
/// An existing path is canonicalized, so a symlink is followed.
/// A missing path canonicalizes the parent, then joins the final name.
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
            Err(_) => {
                let parent = current.parent().ok_or("invalid path")?;
                let name = current.file_name().ok_or("invalid path")?;
                let parent = parent.canonicalize().map_err(|_| "invalid path")?;
                let resolved = parent.join(name);
                ensure_inside(&root, &resolved)?;
                return Ok(resolved);
            }
        }
    }
    Err("path rejected")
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

fn ensure_inside(root: &Path, path: &Path) -> Result<(), &'static str> {
    if path.starts_with(root) {
        Ok(())
    } else {
        Err("path rejected")
    }
}
