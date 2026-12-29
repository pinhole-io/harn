use super::coding_settle::LeaseFile;
use super::*;

pub(crate) fn scope_within(workspace: &Path, scope: &str) -> bool {
    crate::plugins::tools_core::contain(workspace, scope).is_ok()
}

/// Error when a spawn scope is not a safe path in the workspace.
pub(crate) const CHUNK_SCOPE: &str = "spawn scope must be an existing file or directory in the workspace (or a safe relative path for implementers). Use `.` for the workspace.";

/// A spawn scope is an existing file or directory in the workspace.
///
/// `.` is the workspace. A missing path and a sentence are not a scope.
#[cfg(test)]
pub(crate) fn chunk_scope(workspace: &Path, scope: &str) -> Result<(), &'static str> {
    chunk_scope_for_role(workspace, scope, Role::Generic)
}

/// Validate a spawn scope for `role`.
///
/// Implementers may name a non-existent relative file or directory inside
/// the workspace so greenfield repos can be split into parallel chunks.
/// Read-only roles require an existing path. Prose, escapes, wildcards,
/// control characters, and `.git` components are always rejected.
pub(crate) fn chunk_scope_for_role(
    workspace: &Path,
    scope: &str,
    role: Role,
) -> Result<(), &'static str> {
    let path = crate::plugins::tools_core::contain(workspace, scope).map_err(|_| CHUNK_SCOPE)?;
    if path.exists() {
        return Ok(());
    }
    if !role.spec().awaits_verify {
        return Err(CHUNK_SCOPE);
    }
    if safe_missing_scope(scope) {
        Ok(())
    } else {
        Err(CHUNK_SCOPE)
    }
}

pub(super) fn safe_missing_scope(scope: &str) -> bool {
    let trimmed = scope.trim();
    if trimmed.is_empty()
        || trimmed != scope
        || Path::new(trimmed).is_absolute()
        || trimmed.starts_with('-')
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '*' | '?' | '['))
    {
        return false;
    }
    Path::new(trimmed)
        .components()
        .all(|component| match component {
            std::path::Component::CurDir => true,
            std::path::Component::Normal(part) => part != ".git",
            _ => false,
        })
}

/// A scope inside `<workspace>/.mancer/worktrees/<id>` uses that worktree.
///
/// The child edits the review branch. A new `harn/<task>` worktree would hide it.
pub(crate) fn review_tree(workspace: &Path, scopes: &[String]) -> Option<PathBuf> {
    let root = workspace.canonicalize().ok()?;
    let trees = root.join(".mancer").join("worktrees");
    for scope in scopes {
        let Ok(path) = crate::plugins::tools_core::contain(&root, scope) else {
            continue;
        };
        let mut cursor = if path.is_dir() {
            path
        } else {
            path.parent()?.to_path_buf()
        };
        loop {
            let parent = cursor.parent()?.to_path_buf();
            if parent == trees && cursor.join(".git").exists() {
                return Some(cursor);
            }
            if cursor == root {
                break;
            }
            cursor = parent;
        }
    }
    None
}

/// True when two scope lists name overlapping files or directories.
pub(crate) fn scopes_overlap(left: &[String], right: &[String]) -> bool {
    for a in left {
        let pa = normalize_scope_path(a);
        for b in right {
            let pb = normalize_scope_path(b);
            if pa.as_os_str().is_empty()
                || pb.as_os_str().is_empty()
                || pa.starts_with(&pb)
                || pb.starts_with(&pa)
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn normalize_scope_path(scope: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in Path::new(scope.trim()).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => out.push(part),
            _ => {}
        }
    }
    out
}

/// Return `true` when `path` is allowed by the declared task `scope`.
///
/// An empty `scope` or an entry equal to `.` matches every relative path.
pub(crate) fn path_in_scope(path: &str, scope: &[String]) -> bool {
    if scope.is_empty() {
        return true;
    }
    let path_has_unsafe = Path::new(path).components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    if path_has_unsafe {
        return false;
    }
    let norm_path = normalize_scope_path(path);
    if norm_path.as_os_str().is_empty() {
        return false;
    }
    for entry in scope {
        let trimmed = entry.trim();
        if trimmed == "." || trimmed == "./" {
            return true;
        }
        let has_unsafe = Path::new(trimmed).components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
        if has_unsafe {
            continue;
        }
        let norm_scope = normalize_scope_path(trimmed);
        if norm_scope.as_os_str().is_empty() {
            continue;
        }
        if norm_path == norm_scope || norm_path.starts_with(&norm_scope) {
            return true;
        }
    }
    false
}

pub(super) const MAX_SCOPE_CHARS: usize = 2_048;

pub(super) fn clip_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub(super) fn missing_field(key: &str) -> &'static str {
    match key {
        "label" => "label is required",
        "objective" => "objective is required",
        "context" => "context is required",
        "output_format" => "output format is required",
        "definition_of_done" => "definition of done is required",
        "role" => "role must be generic, explorer, implementer, tester, or reviewer",
        _ => "a swarm brief is required",
    }
}

pub(super) fn required_text<'a>(
    value: &'a serde_json::Value,
    key: &str,
) -> Result<&'a str, &'static str> {
    optional_text(value, key).ok_or(missing_field(key))
}

pub(super) fn optional_text<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub(super) fn string_list(
    value: &serde_json::Value,
    key: &str,
) -> Result<Vec<String>, &'static str> {
    let Some(raw) = value.get(key) else {
        return Ok(Vec::new());
    };
    let items = match raw {
        serde_json::Value::Array(items) => items.clone(),
        serde_json::Value::String(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Array(items)) => items,
            _ => {
                let text = text.trim();
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                return Ok(vec![text.to_string()]);
            }
        },
        _ => return Err("brief list is invalid"),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or("brief list is invalid")?;
        out.push(text.to_string());
    }
    Ok(out)
}

pub(super) fn read_lease(path: &Path) -> Option<LeaseFile> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub(super) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), &'static str> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| "swarm store unavailable")?;
    }
    let text = serde_json::to_string(value).map_err(|_| "swarm store unavailable")?;
    fs::write(path, text).map_err(|_| "swarm store unavailable")
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
