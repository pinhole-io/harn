use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{list, patch, path, shell};
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

pub(crate) const MAX_FILE_BYTES: u64 = 256 * 1024;
const DEFAULT_READ_START: u64 = 1;
const DEFAULT_READ_COUNT: u64 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    List,
    Grep,
    Write,
    ApplyPatch,
    Delete,
    Shell,
}

pub(crate) struct FileTool {
    pub(crate) root: Arc<PathBuf>,
    pub(crate) kind: Kind,
    pub(crate) sandbox: harn_sandbox::SandboxType,
    pub(crate) host_bins: harn_sandbox::HostBins,
    pub(crate) client: Option<Arc<crate::turns::ClientSession>>,
}

#[async_trait::async_trait]
impl Tool for FileTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, schema) = match self.kind {
            Kind::Read => (
                "read",
                "Read a line window from a text file. A relative path starts at the workspace root. \
Line 1 is the start of the file. Default start is 1. Default count is 200. There is no maximum count. \
Returned text stops at 256 KiB. Do not pass a directory. Use ls to list a directory.",
                read_schema(),
            ),
            Kind::List => (
                "ls",
                "List files and directories. A relative path starts at the workspace root. \
Pass path or paths, not both; paths wins when both are sent. Default depth is 2 \
(children and grandchildren). Maximum depth is 8. Pass paths to list up to 8 directories.",
                list::schema(),
            ),
            Kind::Grep => (
                "grep",
                "Search workspace text with ripgrep. pattern is a regex. Optional path defaults to `.` \
and may be a file or directory. Optional glob is one ripgrep glob. \
Smart case: an all-lowercase pattern is case-insensitive; a pattern with an uppercase letter is case-sensitive. \
Respects gitignore, skips hidden and binary files. Returns up to 200 matches.",
                grep_schema(),
            ),
            Kind::Write => (
                "write",
                "Create or replace a whole text file. A relative path starts at the workspace root. \
Creates the file when it is missing. Replaces the entire file when it exists. \
Use apply_patch for a partial edit.",
                content_schema(),
            ),
            Kind::ApplyPatch => (
                "apply_patch",
                "Apply one patch that updates, adds, or deletes workspace files. \
Use this to change part of an existing file, or to add and delete files in one patch. \
Patch must be: *** Begin Patch / *** Update File: path / @@ / context / -old / +new / *** End Patch. \
Each body line starts with a space, '-', or '+'. @@ is optional seek context, not a unified-diff range.",
                patch_schema(),
            ),
            Kind::Delete => (
                "delete",
                "Delete one file. A relative path starts at the workspace root. Not a directory.",
                path_schema(),
            ),
            Kind::Shell => (
                "shell",
                shell_description(self.sandbox, &self.host_bins),
                shell_schema(),
            ),
        };
        ToolSpec::new(name, schema).with_description(description)
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        if let Some(value) = super::delegate::try_delegate(self, &arguments).await {
            return Ok(value);
        }
        let result = match self.kind {
            Kind::Read => read_file(&self.root, &arguments, self.sandbox).await,
            Kind::List => list::list_dir(&self.root, &arguments, self.sandbox).await,
            Kind::Grep => grep_files(&self.root, &arguments, self.sandbox).await,
            Kind::Write => write_file(&self.root, &arguments, self.sandbox).await,
            Kind::ApplyPatch => patch::apply(&self.root, &arguments, self.sandbox).await,
            Kind::Delete => delete_file(&self.root, &arguments, self.sandbox).await,
            Kind::Shell => shell::run(&self.root, &arguments, self.sandbox, &self.host_bins).await,
        };
        Ok(match result {
            Ok(value) => value,
            Err(error) => serde_json::json!({"ok": false, "error": error}),
        })
    }
}

fn shell_description(
    sandbox: harn_sandbox::SandboxType,
    bins: &harn_sandbox::HostBins,
) -> &'static str {
    match sandbox {
        harn_sandbox::SandboxType::Host => {
            "Run one shell command that must exit, as the server user in the workspace root. \
The process inherits the server environment. Stops at 30 seconds. \
Stdout and stderr each stop at 256 KiB. A destructive command waits for approval. \
A process that stays up is process_start."
        }
        harn_sandbox::SandboxType::Bubblewrap | harn_sandbox::SandboxType::Off
            if bins.allows("docker") =>
        {
            "Run one shell command that must exit in the workspace root. Stops at 30 seconds. \
Sandbox has no network. Stdout and stderr each stop at 256 KiB. \
One docker command can run on the host. docker allows version, ps, images, build, and run. \
run mounts only the workspace and sets the container network to none. \
A process that stays up is process_start."
        }
        harn_sandbox::SandboxType::Bubblewrap | harn_sandbox::SandboxType::Off => {
            "Run one shell command that must exit in the workspace root. Stops at 30 seconds. \
Sandbox has no network. Stdout and stderr each stop at 256 KiB. \
A process that stays up is process_start."
        }
    }
}

fn shell_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"command": {"type": "string"}},
        "required": ["command"],
        "additionalProperties": false
    })
}

fn path_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"path": {"type": "string"}},
        "required": ["path"],
        "additionalProperties": false
    })
}

fn read_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "start": {
                "type": "integer",
                "minimum": 1,
                "description": "First line to read. Line 1 is the start of the file. Default is 1."
            },
            "count": {
                "type": "integer",
                "minimum": 1,
                "description": "Number of lines to return. Default is 200. No maximum."
            }
        },
        "required": ["path"],
        "additionalProperties": false
    })
}

fn grep_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "pattern": {
                "type": "string",
                "minLength": 1,
                "description": "Ripgrep regex. Smart case applies."
            },
            "path": {
                "type": "string",
                "description": "File or directory to search. Relative paths start at the workspace root. Default is `.`."
            },
            "glob": {
                "type": "string",
                "description": "One ripgrep glob, for example `*.rs`."
            }
        },
        "required": ["pattern"],
        "additionalProperties": false
    })
}

fn content_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "content": {"type": "string"}
        },
        "required": ["path", "content"],
        "additionalProperties": false
    })
}

fn patch_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "patch": {
                "type": "string",
                "description": "*** Begin Patch\\n*** Update File: relative/path\\n@@\\n context\\n-old\\n+new\\n*** End Patch"
            }
        },
        "required": ["patch"],
        "additionalProperties": false
    })
}

async fn read_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let arguments = arguments.clone();
            let window = blocking_io(move || read_off(&root, &arguments)).await?;
            Ok(read_value(window))
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = resolve_arg(root, arguments)?;
            let start = optional_u64(arguments, "start")?.unwrap_or(DEFAULT_READ_START);
            let count = optional_u64(arguments, "count")?.unwrap_or(DEFAULT_READ_COUNT);
            if start == 0 || count == 0 {
                return Err("invalid arguments".to_string());
            }
            let window = harn_sandbox::read(&path, start, count).await?;
            Ok(read_value(window))
        }
        harn_sandbox::SandboxType::Host => {
            let _path = resolve_arg(root, arguments)?;
            let _start = optional_u64(arguments, "start")?;
            let _count = optional_u64(arguments, "count")?;
            Err("sandbox unavailable".to_string())
        }
    }
}

fn read_off(
    root: &Path,
    arguments: &serde_json::Value,
) -> Result<harn_sandbox::ReadWindow, String> {
    let path = resolve_arg(root, arguments)?;
    let start = optional_u64(arguments, "start")?.unwrap_or(DEFAULT_READ_START);
    let count = optional_u64(arguments, "count")?.unwrap_or(DEFAULT_READ_COUNT);
    if start == 0 || count == 0 {
        return Err("invalid arguments".to_string());
    }
    harn_sandbox::read_host(&path, start, count).map_err(String::from)
}

fn read_value(window: harn_sandbox::ReadWindow) -> serde_json::Value {
    let mut value = serde_json::Map::new();
    value.insert("ok".to_string(), serde_json::json!(true));
    value.insert("text".to_string(), serde_json::json!(window.text));
    value.insert("start".to_string(), serde_json::json!(window.start));
    value.insert("lines".to_string(), serde_json::json!(window.lines));
    if let Some(next) = window.next {
        value.insert("next".to_string(), serde_json::json!(next));
    }
    serde_json::Value::Object(value)
}

async fn grep_files(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let pattern = required_str(arguments, "pattern")?;
    if pattern.is_empty() || pattern.contains('\0') || pattern.contains('\n') {
        return Err("invalid pattern".to_string());
    }
    let raw_path = arguments
        .get("path")
        .and_then(serde_json::Value::as_str)
        .filter(|path| !path.is_empty())
        .unwrap_or(".");
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let raw_path = raw_path.to_string();
            let pattern = pattern.to_string();
            let glob = arguments
                .get("glob")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            blocking_io(move || grep_off(&root, &raw_path, &pattern, glob.as_deref())).await
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = path::resolve(root, raw_path).map_err(ToString::to_string)?;
            let glob = optional_glob(arguments)?;
            let root = root
                .canonicalize()
                .map_err(|_| "invalid path".to_string())?;
            let result = harn_sandbox::grep(&path, pattern, glob).await?;
            Ok(grep_value(&root, result))
        }
        harn_sandbox::SandboxType::Host => {
            let _path = path::resolve(root, raw_path).map_err(ToString::to_string)?;
            let _glob = optional_glob(arguments)?;
            let _root = root
                .canonicalize()
                .map_err(|_| "invalid path".to_string())?;
            Err("sandbox unavailable".to_string())
        }
    }
}

fn grep_off(
    root: &Path,
    raw_path: &str,
    pattern: &str,
    glob_text: Option<&str>,
) -> Result<serde_json::Value, String> {
    let path = path::resolve(root, raw_path).map_err(ToString::to_string)?;
    let glob = match glob_text {
        Some(glob) if !glob.is_empty() => {
            if glob.contains('\0') || glob.contains('\n') {
                return Err("invalid glob".to_string());
            }
            Some(glob)
        }
        Some(_) => return Err("invalid glob".to_string()),
        None => None,
    };
    let root = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    let result = harn_sandbox::grep_host(&path, pattern, glob)?;
    Ok(grep_value(&root, result))
}

fn optional_glob(arguments: &serde_json::Value) -> Result<Option<&str>, String> {
    match arguments.get("glob").and_then(serde_json::Value::as_str) {
        Some(glob) if !glob.is_empty() => {
            if glob.contains('\0') || glob.contains('\n') {
                return Err("invalid glob".to_string());
            }
            Ok(Some(glob))
        }
        Some(_) => Err("invalid glob".to_string()),
        None => Ok(None),
    }
}

fn grep_value(root: &Path, result: harn_sandbox::GrepResult) -> serde_json::Value {
    let matches: Vec<_> = result
        .matches
        .into_iter()
        .map(|item| {
            serde_json::json!({
                "path": display_path(root, &item.path),
                "line": item.line,
                "text": item.text,
            })
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "matches": matches,
        "truncated": result.truncated,
    })
}

async fn write_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let arguments = arguments.clone();
            blocking_io(move || write_off(&root, &arguments)).await?;
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = resolve_mutable_arg(root, arguments)?;
            let content = required_str(arguments, "content")?;
            if content.len() > MAX_FILE_BYTES as usize {
                return Err("file too large".to_string());
            }
            harn_sandbox::write(&path, content).await?;
        }
        harn_sandbox::SandboxType::Host => {
            let _path = resolve_mutable_arg(root, arguments)?;
            let content = required_str(arguments, "content")?;
            if content.len() > MAX_FILE_BYTES as usize {
                return Err("file too large".to_string());
            }
            return Err("sandbox unavailable".to_string());
        }
    }
    Ok(serde_json::json!({"ok": true}))
}

fn write_off(root: &Path, arguments: &serde_json::Value) -> Result<(), String> {
    let path = resolve_mutable_arg(root, arguments)?;
    let content = required_str(arguments, "content")?;
    if content.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    write_host(&path, content)
}

fn write_host(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|err| io_message(&err))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = options.open(path).map_err(|err| io_message(&err))?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|err| io_message(&err))?;
    Ok(())
}

async fn delete_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let root = root.to_path_buf();
            let arguments = arguments.clone();
            blocking_io(move || delete_off(&root, &arguments)).await?;
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let path = resolve_mutable_arg(root, arguments)?;
            harn_sandbox::delete(&path).await?;
        }
        harn_sandbox::SandboxType::Host => {
            let _path = resolve_mutable_arg(root, arguments)?;
            return Err("sandbox unavailable".to_string());
        }
    }
    Ok(serde_json::json!({"ok": true}))
}

fn delete_off(root: &Path, arguments: &serde_json::Value) -> Result<(), String> {
    let path = resolve_mutable_arg(root, arguments)?;
    let meta = std::fs::metadata(&path).map_err(|err| io_message(&err))?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    std::fs::remove_file(&path).map_err(|err| io_message(&err))
}

fn resolve_arg(root: &Path, arguments: &serde_json::Value) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve(root, raw).map_err(ToString::to_string)
}

fn resolve_mutable_arg(root: &Path, arguments: &serde_json::Value) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve_mutable(root, raw).map_err(ToString::to_string)
}

fn display_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    }
}

fn optional_u64(arguments: &serde_json::Value, key: &str) -> Result<Option<u64>, String> {
    match arguments.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|number| *number > 0)
            .map(Some)
            .ok_or_else(|| "invalid arguments".to_string()),
    }
}

pub(crate) fn required_str<'a>(
    arguments: &'a serde_json::Value,
    key: &str,
) -> Result<&'a str, String> {
    match arguments.get(key).and_then(serde_json::Value::as_str) {
        Some(value) => Ok(value),
        None => Err("invalid arguments".to_string()),
    }
}

pub(super) async fn blocking_io<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(_) => Err(harn_sandbox::SandboxError::Failed.into()),
    }
}

fn io_message(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(err),
    }
}
