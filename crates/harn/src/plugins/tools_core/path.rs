//! Resolve a user path.
//!
//! A relative path starts at `root`.
//! Parent escapes and external symlinks are rejected.
//! `resolve` rejects an absolute path. `contain` accepts one that stays inside `root`.
//! An existing path is canonicalized, so a symlink is followed.
//! A missing directory is joined onto the nearest existing directory inside `root`.

use std::path::{Component, Path, PathBuf};

const MAX_SYMLINKS: usize = 8;

/// Resolve `raw` and require the result to stay inside `root`.
///
/// A relative path starts at `root`. An absolute path is accepted when it
/// canonicalizes inside `root`. A symlink that leaves `root` is rejected.
pub(crate) fn contain(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("invalid path");
    }
    let root = root.canonicalize().map_err(|_| "invalid path")?;
    let raw_path = Path::new(raw);
    let mut current = if raw_path.is_absolute() {
        normalize(raw_path)?
    } else {
        lexical_join(&root, raw_path)?
    };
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

/// Resolve `raw`.
///
/// A relative path starts at `root`. An absolute path is rejected.
/// An existing path is canonicalized, so a symlink is followed.
/// A missing path canonicalizes the nearest existing directory, then joins the rest.
pub(crate) fn resolve(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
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
pub(crate) fn resolve_mutable(root: &Path, raw: &str) -> Result<PathBuf, &'static str> {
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
    use super::{contain, resolve, resolve_mutable};

    #[test]
    fn missing_parents_stay_inside_the_root() {
        let root = std::env::temp_dir().join(format!("harn-path-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("root: {error:?}"));
        let resolved = resolve(&root, "notes/release/checklist.md")
            .unwrap_or_else(|error| panic!("path: {error:?}"));
        let root = root
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical root: {error:?}"));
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
        std::fs::create_dir_all(root.join(".git/hooks"))
            .unwrap_or_else(|error| panic!("git dir: {error:?}"));
        std::fs::create_dir_all(root.join("vendor/lib/.git"))
            .unwrap_or_else(|error| panic!("nested git dir: {error:?}"));
        std::os::unix::fs::symlink(".git/hooks", root.join("hooks-link"))
            .unwrap_or_else(|error| panic!("symlink: {error:?}"));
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

    #[test]
    fn contain_follows_a_symlink_and_keeps_an_absolute_path_inside() {
        let root = std::env::temp_dir().join(format!("harn-contain-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("harn-contain-out-{}", std::process::id()));
        std::fs::create_dir_all(root.join("inside"))
            .unwrap_or_else(|error| panic!("root: {error:?}"));
        std::fs::create_dir_all(&outside).unwrap_or_else(|error| panic!("outside: {error:?}"));
        std::os::unix::fs::symlink(&outside, root.join("escape"))
            .unwrap_or_else(|error| panic!("symlink: {error:?}"));
        let root_canon = root
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonical root: {error:?}"));
        let inside = root_canon.join("inside");
        assert!(contain(&root, inside.to_str().unwrap_or_else(|| panic!("utf8"))).is_ok());
        assert!(contain(&root, "inside/note.txt").is_ok());
        assert!(contain(&root, "escape").is_err());
        assert!(contain(&root, "escape/secret").is_err());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    fn scratch(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "harn-path-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(root.join("inside"))
            .unwrap_or_else(|error| panic!("root: {error:?}"));
        std::fs::create_dir_all(root.join(".git")).unwrap_or_else(|error| panic!("git: {error:?}"));
        let outside =
            std::env::temp_dir().join(format!("harn-path-out-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap_or_else(|error| panic!("outside: {error:?}"));
        std::os::unix::fs::symlink(&outside, root.join("escape"))
            .unwrap_or_else(|error| panic!("symlink: {error:?}"));
        (root, outside)
    }

    fn stays_inside(root: &std::path::Path, resolved: &std::path::Path) -> bool {
        let Ok(canon) = root.canonicalize() else {
            return false;
        };
        resolved.starts_with(&canon)
    }

    proptest::proptest! {
        #[test]
        fn resolved_paths_stay_inside_the_root(
            raw in proptest::sample::select(&[
                "inside",
                "inside/note.txt",
                "notes/release/checklist.md",
                "./inside",
                "inside/../inside/note.txt",
            ]),
        ) {
            let (root, outside) = scratch("stay");
            if let Ok(resolved) = contain(&root, raw) {
                proptest::prop_assert!(stays_inside(&root, &resolved), "{resolved:?}");
            }
            if let Ok(resolved) = resolve(&root, raw) {
                proptest::prop_assert!(stays_inside(&root, &resolved), "{resolved:?}");
            }
            if let Ok(resolved) = resolve_mutable(&root, raw) {
                proptest::prop_assert!(stays_inside(&root, &resolved), "{resolved:?}");
                proptest::prop_assert!(
                    !resolved.components().any(|part| part.as_os_str() == ".git")
                );
            }
            let _ = std::fs::remove_dir_all(&root);
            let _ = std::fs::remove_dir_all(&outside);
        }

        #[test]
        fn resolve_rejects_absolute_and_escaping_paths(
            raw in proptest::sample::select(&[
                "/etc/passwd",
                "/tmp",
                "../outside.txt",
                "inside/../../outside.txt",
                "escape",
                "escape/secret",
            ]),
        ) {
            let (root, outside) = scratch("reject");
            let resolve_rejected = resolve(&root, raw).is_err();
            proptest::prop_assert!(resolve_rejected, "{raw}");
            if raw.starts_with('/') || raw.contains("escape") || raw.contains("..") {
                let contained = contain(&root, raw);
                let contain_ok = contained.is_err()
                    || contained
                        .ok()
                        .is_some_and(|resolved| stays_inside(&root, &resolved));
                proptest::prop_assert!(contain_ok);
            }
            let _ = std::fs::remove_dir_all(&root);
            let _ = std::fs::remove_dir_all(&outside);
        }

        #[test]
        fn resolve_mutable_never_returns_git_metadata(
            raw in proptest::sample::select(&[
                ".git/config",
                ".git/hooks/post-merge",
                "./.git/info/attributes",
                "inside/.git/config",
            ]),
        ) {
            let (root, outside) = scratch("git");
            std::fs::create_dir_all(root.join("inside/.git"))
                .unwrap_or_else(|error| panic!("nested git: {error:?}"));
            proptest::prop_assert!(resolve_mutable(&root, raw).is_err(), "{raw}");
            let _ = std::fs::remove_dir_all(&root);
            let _ = std::fs::remove_dir_all(&outside);
        }
    }

    #[test]
    fn path_checks_cover_empty_nul_symlink_and_parent_walk() {
        let (root, outside) = scratch("bounds");
        std::fs::write(root.join("inside/note.txt"), b"ok")
            .unwrap_or_else(|error| panic!("write: {error:?}"));
        std::os::unix::fs::symlink("inside/note.txt", root.join("note-link"))
            .unwrap_or_else(|error| panic!("symlink: {error:?}"));
        assert_eq!(contain(&root, ""), Err("invalid path"));
        assert_eq!(contain(&root, "inside/\0note.txt"), Err("invalid path"));
        assert_eq!(resolve(&root, ""), Err("invalid path"));
        assert_eq!(resolve(&root, "inside/\0note.txt"), Err("invalid path"));
        let resolved = resolve(&root, "inside/../inside/note.txt")
            .unwrap_or_else(|error| panic!("parent walk: {error:?}"));
        assert!(resolved.ends_with("inside/note.txt"), "{resolved:?}");
        let linked =
            resolve(&root, "note-link").unwrap_or_else(|error| panic!("symlink: {error:?}"));
        assert!(linked.ends_with("inside/note.txt"), "{linked:?}");
        let contained = contain(&root, "note-link")
            .unwrap_or_else(|error| panic!("contain symlink: {error:?}"));
        assert!(contained.ends_with("inside/note.txt"), "{contained:?}");
        std::os::unix::fs::symlink("inside/missing.txt", root.join("dangle"))
            .unwrap_or_else(|error| panic!("dangle: {error:?}"));
        let dangling =
            resolve(&root, "dangle").unwrap_or_else(|error| panic!("dangling symlink: {error:?}"));
        assert!(dangling.ends_with("inside/missing.txt"), "{dangling:?}");
        let contained_dangle =
            contain(&root, "dangle").unwrap_or_else(|error| panic!("contain dangling: {error:?}"));
        assert!(
            contained_dangle.ends_with("inside/missing.txt"),
            "{contained_dangle:?}"
        );
        assert!(contain(&root, "escape").is_err());
        assert!(resolve(&root, "escape").is_err());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
