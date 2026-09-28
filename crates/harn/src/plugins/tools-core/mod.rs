//! File tools.
//!
//! A loopback client can submit a prompt. The model can then call these tools.
//! A relative path starts at the workspace root. An absolute path is used as given.
//! A file over 256 KiB is rejected.
//! `ls` lists a directory. It does not return file contents.
//! `shell` runs a command in the workspace root.
//! Each tool carries a [`harn_sandbox::SandboxType`]. `Off` uses the host.
//! An error is a short JSON value and does not include file contents.

mod list;
mod path;
mod shell;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

use crate::turns::TurnPlugin;

const MAX_FILE_BYTES: u64 = 256 * 1024;

/// Plugin id. The default config enables this id.
pub(crate) const ID: &str = "tools-core";

/// Built-in file tools. The default config enables this plugin.
pub(crate) struct ToolsCore {
    root: Arc<PathBuf>,
}

impl ToolsCore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root: Arc::new(root),
        }
    }

    /// `HARN_WORKSPACE` when it is set and not blank. Otherwise the process cwd.
    pub(crate) fn from_env() -> Self {
        let root = match std::env::var("HARN_WORKSPACE") {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
            _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        Self::new(root)
    }
}

impl TurnPlugin for ToolsCore {
    fn id(&self) -> &'static str {
        ID
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        // Each pair is one tool and its sandbox. Change a tool to
        // `SandboxType::Bubblewrap` here to run that tool inside Sandy.
        [
            (Kind::Read, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::List, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Write, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Create, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Edit, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Delete, harn_sandbox::SandboxType::Bubblewrap),
            (Kind::Shell, harn_sandbox::SandboxType::Bubblewrap),
        ]
        .into_iter()
        .map(|(kind, sandbox)| {
            Arc::new(FileTool {
                root: Arc::clone(&self.root),
                kind,
                sandbox,
            }) as Arc<dyn Tool>
        })
        .collect()
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Read,
    List,
    Write,
    Create,
    Edit,
    Delete,
    Shell,
}

struct FileTool {
    root: Arc<PathBuf>,
    kind: Kind,
    sandbox: harn_sandbox::SandboxType,
}

#[async_trait::async_trait]
impl Tool for FileTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, schema) = match self.kind {
            Kind::Read => (
                "read",
                "Read a text file. A relative path starts at the workspace root. Do not pass a directory. Use ls to list a directory.",
                path_schema(),
            ),
            Kind::List => (
                "ls",
                "List files and directories. A relative path starts at the workspace root. Shallow by default. Pass paths to list up to 8 directories.",
                list::schema(),
            ),
            Kind::Write => (
                "write",
                "Create or replace a text file. A relative path starts at the workspace root.",
                content_schema(),
            ),
            Kind::Create => (
                "create",
                "Create a text file that does not already exist.",
                content_schema(),
            ),
            Kind::Edit => (
                "edit",
                "Replace one exact text match in a file.",
                edit_schema(),
            ),
            Kind::Delete => (
                "delete",
                "Delete one file. A relative path starts at the workspace root.",
                path_schema(),
            ),
            Kind::Shell => (
                "shell",
                "Run a shell command in the workspace root. Stdout and stderr each stop at 256 KiB.",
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
        let result = match self.kind {
            Kind::Read => read_file(&self.root, &arguments, self.sandbox).await,
            Kind::List => list::list_dir(&self.root, &arguments, self.sandbox).await,
            Kind::Write => write_file(&self.root, &arguments, false, self.sandbox).await,
            Kind::Create => write_file(&self.root, &arguments, true, self.sandbox).await,
            Kind::Edit => edit_file(&self.root, &arguments, self.sandbox).await,
            Kind::Delete => delete_file(&self.root, &arguments, self.sandbox).await,
            Kind::Shell => shell::run(&self.root, &arguments, self.sandbox).await,
        };
        Ok(match result {
            Ok(value) => value,
            Err(message) => serde_json::json!({"ok": false, "error": message}),
        })
    }
}

fn shell_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"command": {"type": "string"}},
        "required": ["command"]
    })
}

fn path_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"path": {"type": "string"}},
        "required": ["path"]
    })
}

fn content_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "content": {"type": "string"}
        },
        "required": ["path", "content"]
    })
}

fn edit_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "old_string": {"type": "string"},
            "new_string": {"type": "string"}
        },
        "required": ["path", "old_string", "new_string"]
    })
}

async fn read_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let path = resolve_arg(root, arguments)?;
    let text = match sandbox {
        harn_sandbox::SandboxType::Off => read_text(&path)?,
        harn_sandbox::SandboxType::Bubblewrap => harn_sandbox::read(&path).await?,
    };
    Ok(serde_json::json!({"ok": true, "text": text}))
}

async fn write_file(
    root: &Path,
    arguments: &serde_json::Value,
    create_only: bool,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let path = resolve_arg(root, arguments)?;
    let content = required_str(arguments, "content")?;
    if content.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    match sandbox {
        harn_sandbox::SandboxType::Off => write_host(&path, content, create_only)?,
        harn_sandbox::SandboxType::Bubblewrap if create_only => {
            harn_sandbox::create(&path, content).await?;
        }
        harn_sandbox::SandboxType::Bubblewrap => harn_sandbox::write(&path, content).await?,
    }
    Ok(serde_json::json!({"ok": true}))
}

fn write_host(path: &Path, content: &str, create_only: bool) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if create_only {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let mut file = options.open(path).map_err(|err| io_message(&err))?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|err| io_message(&err))?;
    Ok(())
}

async fn edit_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let path = resolve_arg(root, arguments)?;
    let old = required_str(arguments, "old_string")?;
    let new = required_str(arguments, "new_string")?;
    let text = match sandbox {
        harn_sandbox::SandboxType::Off => read_text(&path)?,
        harn_sandbox::SandboxType::Bubblewrap => harn_sandbox::read(&path).await?,
    };
    let updated = replace_one(&text, old, new)?;
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            std::fs::write(&path, updated.as_bytes()).map_err(|err| io_message(&err))?;
        }
        harn_sandbox::SandboxType::Bubblewrap => harn_sandbox::write(&path, &updated).await?,
    }
    Ok(serde_json::json!({"ok": true}))
}

async fn delete_file(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
) -> Result<serde_json::Value, String> {
    let path = resolve_arg(root, arguments)?;
    match sandbox {
        harn_sandbox::SandboxType::Off => {
            let meta = std::fs::metadata(&path).map_err(|err| io_message(&err))?;
            if !meta.is_file() {
                return Err("not a file".to_string());
            }
            std::fs::remove_file(&path).map_err(|err| io_message(&err))?;
        }
        harn_sandbox::SandboxType::Bubblewrap => harn_sandbox::delete(&path).await?,
    }
    Ok(serde_json::json!({"ok": true}))
}

fn resolve_arg(root: &Path, arguments: &serde_json::Value) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve(root, raw).map_err(ToString::to_string)
}

fn required_str<'a>(arguments: &'a serde_json::Value, key: &str) -> Result<&'a str, String> {
    match arguments.get(key).and_then(serde_json::Value::as_str) {
        Some(value) => Ok(value),
        None => Err("invalid arguments".to_string()),
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|err| io_message(&err))?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err("file too large".to_string());
    }
    let mut file = std::fs::File::open(path).map_err(|err| io_message(&err))?;
    let mut buf = Vec::new();
    let mut limited = file.by_ref().take(MAX_FILE_BYTES + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|err| io_message(&err))?;
    if buf.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    String::from_utf8(buf).map_err(|_| "not utf-8".to_string())
}

fn replace_one(text: &str, old: &str, new: &str) -> Result<String, String> {
    if old.is_empty() {
        return Err("edit did not match".to_string());
    }
    let mut found = text.match_indices(old);
    let Some((start, _)) = found.next() else {
        return Err("edit did not match".to_string());
    };
    if found.next().is_some() {
        return Err("edit did not match".to_string());
    }
    let mut out = String::with_capacity(text.len() - old.len() + new.len());
    out.push_str(&text[..start]);
    out.push_str(new);
    out.push_str(&text[start + old.len()..]);
    if out.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    Ok(out)
}

fn io_message(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(err),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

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
            .join(format!("harn-tools-{}-{n}", std::process::id()));
        match std::fs::create_dir_all(&path) {
            Ok(()) => TempDir(path),
            Err(err) => panic!("temp dir: {err}"),
        }
    }

    fn tool<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a dyn Tool {
        match tools.iter().find(|tool| tool.spec().name == name) {
            Some(tool) => tool.as_ref(),
            None => panic!("missing tool {name}"),
        }
    }

    async fn call(tool: &dyn Tool, arguments: serde_json::Value) -> serde_json::Value {
        match tool.call(arguments).await {
            Ok(value) => value,
            Err(err) => panic!("tool error: {err}"),
        }
    }

    fn assert_error(value: &serde_json::Value, message: &str) {
        assert_eq!(
            value.get("ok").and_then(serde_json::Value::as_bool),
            Some(false),
            "{value}"
        );
        assert_eq!(
            value.get("error").and_then(serde_json::Value::as_str),
            Some(message),
            "{value}"
        );
    }

    fn write_fixture(path: &std::path::Path, text: &str) {
        match std::fs::write(path, text) {
            Ok(()) => {}
            Err(err) => panic!("fixture: {err}"),
        }
    }

    fn read_fixture(path: &std::path::Path) -> String {
        match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => panic!("fixture read: {err}"),
        }
    }

    #[tokio::test]
    async fn each_file_operation() {
        let dir = temp_dir();
        let outside = temp_dir();
        let core = ToolsCore::new(dir.0.clone());
        let tools = core.tools();
        let note = dir.0.join("note.txt");

        let created = call(
            tool(&tools, "create"),
            serde_json::json!({"path": "note.txt", "content": "alpha"}),
        )
        .await;
        assert_eq!(
            created.get("ok").and_then(serde_json::Value::as_bool),
            Some(true),
            "{created}"
        );
        assert_eq!(read_fixture(&note), "alpha");

        let again = call(
            tool(&tools, "create"),
            serde_json::json!({"path": "note.txt", "content": "nope"}),
        )
        .await;
        assert_error(&again, "already exists");
        assert_eq!(read_fixture(&note), "alpha");

        let read = call(
            tool(&tools, "read"),
            serde_json::json!({"path": "note.txt"}),
        )
        .await;
        assert_eq!(
            read.get("text").and_then(serde_json::Value::as_str),
            Some("alpha")
        );

        let replaced = call(
            tool(&tools, "write"),
            serde_json::json!({"path": "note.txt", "content": "hello world"}),
        )
        .await;
        assert_eq!(
            replaced.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );

        let edited = call(
            tool(&tools, "edit"),
            serde_json::json!({"path": "note.txt", "old_string": "world", "new_string": "there"}),
        )
        .await;
        assert_eq!(
            edited.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(read_fixture(&note), "hello there");

        let missed = call(
            tool(&tools, "edit"),
            serde_json::json!({"path": "note.txt", "old_string": "missing", "new_string": "x"}),
        )
        .await;
        assert_error(&missed, "edit did not match");
        assert_eq!(read_fixture(&note), "hello there");

        write_fixture(&note, "a a");
        let many = call(
            tool(&tools, "edit"),
            serde_json::json!({"path": "note.txt", "old_string": "a", "new_string": "b"}),
        )
        .await;
        assert_error(&many, "edit did not match");
        assert_eq!(read_fixture(&note), "a a");

        let removed = call(
            tool(&tools, "delete"),
            serde_json::json!({"path": "note.txt"}),
        )
        .await;
        assert_eq!(
            removed.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(!note.exists());

        let folder = dir.0.join("folder");
        match std::fs::create_dir(&folder) {
            Ok(()) => {}
            Err(err) => panic!("mkdir: {err}"),
        }
        let denied = call(
            tool(&tools, "delete"),
            serde_json::json!({"path": "folder"}),
        )
        .await;
        assert_error(&denied, "not a file");
        assert!(folder.is_dir());

        let outside_file = outside.0.join("secret.txt");
        write_fixture(&outside_file, "secret");
        let absolute = call(
            tool(&tools, "read"),
            serde_json::json!({"path": outside_file.to_string_lossy()}),
        )
        .await;
        assert_eq!(
            absolute.get("text").and_then(serde_json::Value::as_str),
            Some("secret")
        );
        let outside_name = match outside.0.file_name().and_then(|name| name.to_str()) {
            Some(name) => name,
            None => panic!("outside dir has no name"),
        };
        let relative = call(
            tool(&tools, "read"),
            serde_json::json!({"path": format!("../{outside_name}/secret.txt")}),
        )
        .await;
        assert_eq!(
            relative.get("text").and_then(serde_json::Value::as_str),
            Some("secret")
        );

        let huge = "x".repeat(MAX_FILE_BYTES as usize + 1);
        let too_big = call(
            tool(&tools, "write"),
            serde_json::json!({"path": "big.txt", "content": huge}),
        )
        .await;
        assert_error(&too_big, "file too large");
        assert!(!dir.0.join("big.txt").exists());
    }

    #[tokio::test]
    async fn symlink_outside_the_root_is_followed() {
        let dir = temp_dir();
        let outside = temp_dir();
        let secret = outside.0.join("secret.txt");
        write_fixture(&secret, "secret");
        let link = dir.0.join("link");
        match std::os::unix::fs::symlink(&secret, &link) {
            Ok(()) => {}
            Err(err) => panic!("symlink: {err}"),
        }
        let core = ToolsCore::new(dir.0.clone());
        let tools = core.tools();
        let value = call(tool(&tools, "read"), serde_json::json!({"path": "link"})).await;
        assert_eq!(
            value.get("text").and_then(serde_json::Value::as_str),
            Some("secret")
        );
        assert_eq!(read_fixture(&secret), "secret");
    }

    #[tokio::test]
    async fn shell_off_echoes_in_the_workspace() {
        let dir = temp_dir();
        let tool = FileTool {
            root: Arc::new(dir.0.clone()),
            kind: Kind::Shell,
            sandbox: harn_sandbox::SandboxType::Off,
        };
        let value = call(&tool, serde_json::json!({"command": "echo hello"})).await;
        assert_eq!(
            value.get("ok").and_then(serde_json::Value::as_bool),
            Some(true),
            "{value}"
        );
        assert_eq!(
            value.get("exit_code").and_then(serde_json::Value::as_i64),
            Some(0),
            "{value}"
        );
        assert_eq!(
            value.get("stdout").and_then(serde_json::Value::as_str),
            Some("hello\n"),
            "{value}"
        );
        assert_eq!(
            value.get("truncated").and_then(serde_json::Value::as_bool),
            Some(false),
            "{value}"
        );
        let failed = call(&tool, serde_json::json!({"command": "exit 7"})).await;
        assert_eq!(
            failed.get("ok").and_then(serde_json::Value::as_bool),
            Some(true),
            "{failed}"
        );
        assert_eq!(
            failed.get("exit_code").and_then(serde_json::Value::as_i64),
            Some(7),
            "{failed}"
        );
    }

    #[tokio::test]
    async fn shell_off_refuses_a_workspace_wipe() {
        let dir = temp_dir();
        let marker = dir.0.join("kept.txt");
        write_fixture(&marker, "kept");
        let nested = dir.0.join("nested");
        match std::fs::create_dir(&nested) {
            Ok(()) => {}
            Err(err) => panic!("mkdir: {err}"),
        }
        write_fixture(&nested.join("note.txt"), "note");
        let tool = FileTool {
            root: Arc::new(dir.0.clone()),
            kind: Kind::Shell,
            sandbox: harn_sandbox::SandboxType::Off,
        };
        let wiped = call(&tool, serde_json::json!({"command": "rm -rf ."})).await;
        assert_error(&wiped, "destructive command");
        assert_eq!(read_fixture(&marker), "kept");
        let removed = call(&tool, serde_json::json!({"command": "rm -rf nested"})).await;
        assert_eq!(
            removed.get("ok").and_then(serde_json::Value::as_bool),
            Some(true),
            "{removed}"
        );
        assert!(!nested.exists());
        assert_eq!(read_fixture(&marker), "kept");
    }
}
