//! List directories.
//!
//! A relative path starts at the workspace root. The walk is shallow.
//! Junk directories are omitted. The result is capped.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const DEFAULT_MAX_DEPTH: usize = 2;
const MAX_DEPTH: usize = 8;
const MAX_ENTRIES: usize = 500;
const MAX_PATHS: usize = 8;
/// Cap for the mention picker. The `ls` tool keeps [`MAX_ENTRIES`].
const MENTION_MAX_ENTRIES: usize = 4_000;
const MENTION_MAX_DEPTH: usize = 8;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    "vendor",
];

pub(super) fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "Directory path. A relative path starts at the workspace root. Default is `.`. Do not send path when paths is set; paths wins when both are sent."
            },
            "paths": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "maxItems": MAX_PATHS,
                "description": "Up to 8 directories in one call. Wins over path when both are sent."
            },
            "max_depth": {
                "type": "integer",
                "description": "Max recursion depth. Default is 2 (children and grandchildren). Maximum is 8."
            }
        },
        "additionalProperties": false
    })
}

pub(super) async fn list_dir(
    root: &Path,
    arguments: &Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<Value, String> {
    let paths = requested_paths(arguments)?;
    let max_depth = requested_depth(arguments);
    if sandbox == harn_sandbox::SandboxType::Off {
        let root = root.to_path_buf();
        return super::file::blocking_io(move || list_off(&root, &paths, max_depth)).await;
    }
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    if paths.len() == 1 {
        return list_one(&root, &paths[0], max_depth, sandbox).await;
    }
    let mut results = Vec::with_capacity(paths.len());
    for path in &paths {
        results.push(match list_one(&root, path, max_depth, sandbox).await {
            Ok(value) => value,
            Err(message) => json!({"path": path, "error": message, "entries": []}),
        });
    }
    Ok(json!({"ok": true, "results": results}))
}

fn list_off(root: &Path, paths: &[String], max_depth: usize) -> Result<Value, String> {
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    if paths.len() == 1 {
        return list_one_off(&root, &paths[0], max_depth);
    }
    let mut results = Vec::with_capacity(paths.len());
    for path in paths {
        results.push(match list_one_off(&root, path, max_depth) {
            Ok(value) => value,
            Err(message) => json!({"path": path, "error": message, "entries": []}),
        });
    }
    Ok(json!({"ok": true, "results": results}))
}

fn list_one_off(root: &Path, raw: &str, max_depth: usize) -> Result<Value, String> {
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    let dir = super::path::resolve(&root, raw).map_err(ToString::to_string)?;
    let meta = std::fs::metadata(&dir).map_err(|err| io_message(&err))?;
    if !meta.is_dir() {
        return Err("not a directory".to_string());
    }
    let mut entries = Vec::new();
    let truncated = collect(&root, &dir, 0, max_depth, &mut entries);
    Ok(json!({
        "ok": true,
        "path": raw,
        "entries": entries,
        "truncated": truncated,
    }))
}

async fn list_one(
    root: &Path,
    raw: &str,
    max_depth: usize,
    sandbox: harn_sandbox::SandboxType,
) -> Result<Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let raw = raw.to_string();
            super::file::blocking_io(move || list_one_off(&root, &raw, max_depth)).await
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let dir = super::path::resolve(root, raw).map_err(ToString::to_string)?;
            let listing = harn_sandbox::list(&dir, max_depth).await?;
            let entries: Vec<_> = listing
                .entries
                .iter()
                .map(|entry| {
                    json!({
                        "path": display_path(root, &entry.path),
                        "kind": if entry.is_dir { "dir" } else { "file" },
                    })
                })
                .collect();
            Ok(json!({
                "ok": true,
                "path": raw,
                "entries": entries,
                "truncated": listing.truncated,
            }))
        }
        harn_sandbox::SandboxType::Host => {
            let _ = super::path::resolve(root, raw).map_err(ToString::to_string)?;
            Err("sandbox unavailable".to_string())
        }
    }
}

fn requested_paths(arguments: &Value) -> Result<Vec<String>, String> {
    if let Some(paths) = arguments.get("paths") {
        let Some(paths) = paths.as_array() else {
            return Err("invalid arguments".to_string());
        };
        if paths.is_empty() {
            return Ok(vec![".".to_string()]);
        }
        if paths.len() > MAX_PATHS {
            return Err("too many paths".to_string());
        }
        return paths
            .iter()
            .map(|path| match path.as_str() {
                Some(path) if !path.is_empty() => Ok(path.to_string()),
                _ => Err("invalid arguments".to_string()),
            })
            .collect();
    }
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .unwrap_or(".");
    Ok(vec![path.to_string()])
}

fn requested_depth(arguments: &Value) -> usize {
    arguments
        .get("max_depth")
        .and_then(Value::as_u64)
        .map(|depth| (depth as usize).clamp(0, MAX_DEPTH))
        .unwrap_or(DEFAULT_MAX_DEPTH)
}

fn collect(root: &Path, dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<Value>) -> bool {
    if out.len() >= MAX_ENTRIES {
        return true;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_ENTRIES {
            return true;
        }
        if skipped(&path) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        out.push(json!({
            "path": display_path(root, &path),
            "kind": if is_dir { "dir" } else { "file" },
        }));
        if is_dir && depth < max_depth && collect(root, &path, depth + 1, max_depth, out) {
            return true;
        }
    }
    false
}

fn skipped(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| SKIP_DIRS.contains(&name))
}

fn display_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    }
}

fn io_message(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        _ => crate::fault::safe_error(err),
    }
}

/// Workspace-relative paths for the mention picker.
///
/// Directories keep a trailing `/`. A walk failure returns an empty list.
pub(crate) async fn mention_paths() -> Vec<String> {
    mention_paths_under(&crate::prompting::workspace_root()).await
}

/// Paths under `root` for the mention picker.
pub(crate) async fn mention_paths_under(root: &std::path::Path) -> Vec<String> {
    let root_buf = root.to_path_buf();
    let root = match tokio::task::spawn_blocking(move || root_buf.canonicalize()).await {
        Ok(Ok(root)) => root,
        _ => return Vec::new(),
    };
    if harn_sandbox::SandboxType::Bubblewrap.is_available() {
        match harn_sandbox::list_capped(&root, MENTION_MAX_DEPTH, MENTION_MAX_ENTRIES).await {
            Ok(listing) => listing
                .entries
                .into_iter()
                .filter_map(|entry| mention_display(&root, &entry.path, entry.is_dir))
                .collect(),
            Err(_) => Vec::new(),
        }
    } else {
        match tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            collect_mentions(&root, &root, 0, MENTION_MAX_DEPTH, &mut out);
            out
        })
        .await
        {
            Ok(paths) => paths,
            Err(_) => Vec::new(),
        }
    }
}

fn mention_display(root: &Path, path: &Path, is_dir: bool) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    let mut display = relative.to_string_lossy().replace('\\', "/");
    if is_dir && !display.ends_with('/') {
        display.push('/');
    }
    Some(display)
}

fn collect_mentions(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<String>,
) {
    if out.len() >= MENTION_MAX_ENTRIES {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if out.len() >= MENTION_MAX_ENTRIES {
            return;
        }
        if skipped(&path) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let is_dir = meta.is_dir();
        if let Some(display) = mention_display(root, &path, is_dir) {
            out.push(display);
        }
        if is_dir && depth + 1 < max_depth {
            collect_mentions(root, &path, depth + 1, max_depth, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::super::ToolsCore;
    use crate::turns::TurnPlugin;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox")
            .join(format!("harn-ls-{}-{n}", std::process::id()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir(path),
            Err(err) => panic!("temp dir: {err}"),
        }
    }

    fn write_fixture(path: &std::path::Path, text: &str) {
        if let Some(parent) = path.parent() {
            match std::fs::create_dir_all(parent) {
                Ok(()) => {}
                Err(err) => panic!("fixture dir: {err}"),
            }
        }
        match std::fs::write(path, text) {
            Ok(()) => {}
            Err(err) => panic!("fixture: {err}"),
        }
    }

    fn bubblewrap_available() -> bool {
        harn_sandbox::SandboxType::Bubblewrap.is_available()
    }

    async fn call(root: &std::path::Path, arguments: serde_json::Value) -> serde_json::Value {
        let tools = ToolsCore::new(root.to_path_buf()).tools();
        let tool = match tools.iter().find(|tool| tool.spec().name == "ls") {
            Some(tool) => Arc::clone(tool),
            None => panic!("missing ls"),
        };
        match tool.call(arguments).await {
            Ok(value) => value,
            Err(err) => panic!("ls: {err}"),
        }
    }

    fn names(value: &serde_json::Value) -> Vec<String> {
        value
            .get("entries")
            .and_then(|entries| entries.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.get("path").and_then(|path| path.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn lists_children_and_skips_junk_dirs() {
        if !bubblewrap_available() {
            return;
        }
        let dir = temp_dir();
        write_fixture(&dir.0.join("src/main.rs"), "fn main() {}");
        write_fixture(&dir.0.join("target/debug/harn"), "bin");
        write_fixture(&dir.0.join("note.txt"), "hi");

        let listed = call(&dir.0, serde_json::json!({})).await;
        let found = names(&listed);
        assert!(found.iter().any(|path| path == "note.txt"));
        assert!(found.iter().any(|path| path == "src"));
        assert!(found.iter().any(|path| path == "src/main.rs"));
        assert!(found.iter().all(|path| !path.starts_with("target")));
        assert_eq!(
            listed.get("truncated").and_then(serde_json::Value::as_bool),
            Some(false)
        );

        let shallow = call(&dir.0, serde_json::json!({"max_depth": 0})).await;
        let shallow_names = names(&shallow);
        assert!(shallow_names.iter().any(|path| path == "src"));
        assert!(shallow_names.iter().all(|path| path != "src/main.rs"));
    }

    #[tokio::test]
    async fn lists_several_paths_and_rejects_an_external_symlink() {
        if !bubblewrap_available() {
            return;
        }
        let dir = temp_dir();
        let outside = temp_dir();
        write_fixture(&dir.0.join("a.txt"), "a");
        write_fixture(&outside.0.join("secret.txt"), "secret");
        let link = dir.0.join("link");
        match std::os::unix::fs::symlink(&outside.0, &link) {
            Ok(()) => {}
            Err(err) => panic!("symlink: {err}"),
        }

        let batch = call(&dir.0, serde_json::json!({"paths": ["." , "missing"]})).await;
        let results = batch
            .get("results")
            .and_then(|results| results.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        assert_eq!(results.len(), 2);
        assert!(names(&results[0]).iter().any(|path| path == "a.txt"));
        assert!(names(&results[0]).iter().all(|path| path != "secret.txt"));
        assert_eq!(
            results[1].get("error").and_then(serde_json::Value::as_str),
            Some("not found")
        );

        let followed = call(&dir.0, serde_json::json!({"path": "link"})).await;
        assert_eq!(
            followed.get("error").and_then(serde_json::Value::as_str),
            Some("path rejected")
        );
        assert_eq!(
            std::fs::read_to_string(outside.0.join("secret.txt"))
                .ok()
                .as_deref(),
            Some("secret")
        );

        let file = call(&dir.0, serde_json::json!({"path": "a.txt"})).await;
        assert_eq!(
            file.get("error").and_then(serde_json::Value::as_str),
            Some("not a directory")
        );
    }
}
