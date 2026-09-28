//! Resolve a user path and keep it under one root.

use std::path::{Component, Path, PathBuf};

const MAX_SYMLINKS: usize = 8;

/// Resolve `raw` under `root`.
///
/// An existing path is canonicalized, so a symlink is followed.
/// A missing path canonicalizes the parent, then joins the final name.
/// The result must stay under `root`.
pub(super) fn resolve(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("invalid path");
    }
    let root = root.canonicalize().map_err(|_| "invalid path")?;
    let mut current = lexical_join(&root, Path::new(raw))?;
    for _ in 0..MAX_SYMLINKS {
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
                if !current.starts_with(&root) {
                    return Err("path rejected");
                }
            }
            Ok(_) => {
                let canon = current.canonicalize().map_err(|_| "path rejected")?;
                if !canon.starts_with(&root) {
                    return Err("path rejected");
                }
                return Ok(canon);
            }
            Err(_) => {
                let parent = current.parent().ok_or("invalid path")?;
                let name = current.file_name().ok_or("invalid path")?;
                let parent = parent.canonicalize().map_err(|_| "invalid path")?;
                if !parent.starts_with(&root) {
                    return Err("path rejected");
                }
                return Ok(parent.join(name));
            }
        }
    }
    Err("path rejected")
}

fn lexical_join(root: &Path, raw: &Path) -> Result<PathBuf, &'static str> {
    let mut out = if raw.is_absolute() {
        PathBuf::new()
    } else {
        root.to_path_buf()
    };
    push_components(&mut out, raw)?;
    if !out.starts_with(root) {
        return Err("path rejected");
    }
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
