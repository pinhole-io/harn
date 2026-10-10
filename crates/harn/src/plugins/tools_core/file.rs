use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{list, patch, path, shell};
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolSpec};

pub(crate) const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    List,
    Write,
    Create,
    ApplyPatch,
    Delete,
    Shell,
}

pub(crate) struct FileTool {
    pub(crate) root: Arc<PathBuf>,
    pub(crate) kind: Kind,
    pub(crate) sandbox: harn_sandbox::SandboxType,
    pub(crate) host_bins: harn_sandbox::HostBins,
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
            Kind::ApplyPatch => (
                "apply_patch",
                "Apply one patch that updates, adds, or deletes workspace files. Patch must be: *** Begin Patch / *** Update File: path / @@ / context / -old / +new / *** End Patch. Each body line starts with a space, '-', or '+'. @@ is optional seek context, not a unified-diff range.",
                patch_schema(),
            ),
            Kind::Delete => (
                "delete",
                "Delete one file. A relative path starts at the workspace root.",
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
        let result = match self.kind {
            Kind::Read => read_file(&self.root, &arguments, self.sandbox).await,
            Kind::List => list::list_dir(&self.root, &arguments, self.sandbox).await,
            Kind::Write => write_file(&self.root, &arguments, false, self.sandbox).await,
            Kind::Create => write_file(&self.root, &arguments, true, self.sandbox).await,
            Kind::ApplyPatch => patch::apply(&self.root, &arguments, self.sandbox).await,
            Kind::Delete => delete_file(&self.root, &arguments, self.sandbox).await,
            Kind::Shell => shell::run(&self.root, &arguments, self.sandbox, &self.host_bins).await,
        };
        Ok(match result {
            Ok(value) => value,
            Err(message) => serde_json::json!({"ok": false, "error": message}),
        })
    }
}

fn shell_description(
    sandbox: harn_sandbox::SandboxType,
    bins: &harn_sandbox::HostBins,
) -> &'static str {
    match sandbox {
        harn_sandbox::SandboxType::Host => {
            "Run a shell command as the server user in the workspace root. The process inherits the server environment. Stdout and stderr each stop at 256 KiB. A destructive command waits for approval."
        }
        harn_sandbox::SandboxType::Bubblewrap | harn_sandbox::SandboxType::Off
            if bins.allows("docker") =>
        {
            "Run a shell command in the workspace root. Stdout and stderr each stop at 256 KiB. One docker command can run on the host. docker allows version, ps, images, build, and run. run mounts only the workspace and sets the container network to none."
        }
        harn_sandbox::SandboxType::Bubblewrap | harn_sandbox::SandboxType::Off => {
            "Run a shell command in the workspace root. Stdout and stderr each stop at 256 KiB."
        }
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

fn patch_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "patch": {
                "type": "string",
                "description": "*** Begin Patch\\n*** Update File: relative/path\\n@@\\n context\\n-old\\n+new\\n*** End Patch"
            }
        },
        "required": ["patch"]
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
        harn_sandbox::SandboxType::Host => return Err("sandbox unavailable".to_string()),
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
        harn_sandbox::SandboxType::Host => return Err("sandbox unavailable".to_string()),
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
        harn_sandbox::SandboxType::Host => return Err("sandbox unavailable".to_string()),
    }
    Ok(serde_json::json!({"ok": true}))
}

fn resolve_arg(root: &Path, arguments: &serde_json::Value) -> Result<PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    path::resolve(root, raw).map_err(ToString::to_string)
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

fn io_message(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        std::io::ErrorKind::AlreadyExists => "already exists".to_string(),
        _ => crate::fault::safe_error(err),
    }
}
