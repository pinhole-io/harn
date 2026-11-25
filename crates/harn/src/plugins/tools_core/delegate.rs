//! Editor filesystem and terminal calls.
//!
//! These run only when config opts in and the editor offered the capability.
//! The path is still checked against the workspace before the request leaves.

use std::path::Path;
use std::time::Duration;

use harn_protocol::v1;
use serde_json::Value;

use super::file::{FileTool, Kind, MAX_FILE_BYTES, required_str};
use super::path;
use super::shell;
use crate::turns::ClientSession;

/// Same limit as the host shell. The editor process is killed at this limit.
const EDITOR_SHELL_TIMEOUT: Duration = Duration::from_secs(30);

/// Run the tool through the editor when this conversation delegates it.
///
/// `None` means the sandbox path should run.
pub(super) async fn try_delegate(tool: &FileTool, arguments: &Value) -> Option<Value> {
    let client = tool.client.as_ref()?;
    if !client.delegate {
        return None;
    }
    let result = match tool.kind {
        Kind::Read if client.fs_read => read(client, &tool.root, arguments).await,
        Kind::Write if client.fs_write => write(client, &tool.root, arguments).await,
        Kind::ApplyPatch if client.fs_read && client.fs_write => {
            patch(client, &tool.root, arguments).await
        }
        Kind::Shell if client.terminal => shell_in_editor(client, &tool.root, arguments).await,
        Kind::Read
        | Kind::Write
        | Kind::ApplyPatch
        | Kind::Shell
        | Kind::List
        | Kind::Grep
        | Kind::Delete => return None,
    };
    Some(match result {
        Ok(value) => value,
        Err(message) => serde_json::json!({"ok": false, "error": message}),
    })
}

async fn read(client: &ClientSession, root: &Path, arguments: &Value) -> Result<Value, String> {
    let path = resolve(root, arguments, false)?;
    let start = optional_start(arguments)?;
    let count = optional_count(arguments)?;
    let text = client
        .broker
        .request(v1::client_request::Request::FsRead(v1::ClientFsRead {
            path: path.to_string_lossy().into_owned(),
            line: u32::try_from(start).unwrap_or(u32::MAX),
            limit: u32::try_from(count).unwrap_or(u32::MAX),
        }))
        .await
        .map_err(|_| "editor read failed".to_string())?
        .text()?;
    if text.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    Ok(serde_json::json!({
        "ok": true,
        "text": text,
        "start": start,
        "lines": text.lines().count(),
    }))
}

async fn write(client: &ClientSession, root: &Path, arguments: &Value) -> Result<Value, String> {
    let path = resolve(root, arguments, true)?;
    let content = required_str(arguments, "content")?;
    if content.len() > MAX_FILE_BYTES as usize {
        return Err("file too large".to_string());
    }
    client
        .broker
        .request(v1::client_request::Request::FsWrite(v1::ClientFsWrite {
            path: path.to_string_lossy().into_owned(),
            content: content.to_string(),
        }))
        .await
        .map_err(|_| "editor write failed".to_string())?
        .text()?;
    Ok(serde_json::json!({"ok": true}))
}

async fn patch(client: &ClientSession, root: &Path, arguments: &Value) -> Result<Value, String> {
    super::patch::apply_delegated(root, arguments, client).await
}

async fn shell_in_editor(
    client: &ClientSession,
    root: &Path,
    arguments: &Value,
) -> Result<Value, String> {
    let command = required_str(arguments, "command")?;
    shell::accept_command(root, command)?;
    let cwd = super::file::blocking_io({
        let root = root.to_path_buf();
        move || root.canonicalize().map_err(|_| "invalid path".to_string())
    })
    .await?;
    let created = match tokio::time::timeout(
        EDITOR_SHELL_TIMEOUT,
        client
            .broker
            .request(v1::client_request::Request::TerminalCreate(
                v1::ClientTerminalCreate {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), command.to_string()],
                    cwd: cwd.to_string_lossy().into_owned(),
                },
            )),
    )
    .await
    {
        Ok(Ok(created)) => created,
        Ok(Err(_)) => return Err("editor terminal failed".to_string()),
        Err(_) => return Err(harn_sandbox::SandboxError::TimedOut.into()),
    };
    if !created.ok || created.terminal_id.is_empty() {
        return Err(created.error);
    }
    let terminal_id = created.terminal_id;
    let wait = client
        .broker
        .request(v1::client_request::Request::TerminalWait(
            v1::ClientTerminalRef {
                terminal_id: terminal_id.clone(),
            },
        ));
    tokio::pin!(wait);
    let waited = match tokio::time::timeout(EDITOR_SHELL_TIMEOUT, &mut wait).await {
        Ok(result) => result,
        Err(_) => {
            // Kill before release so the editor reaps the child. Drain `wait`
            // so the broker does not keep the pending request.
            let _ = client
                .broker
                .request(v1::client_request::Request::TerminalKill(
                    v1::ClientTerminalRef {
                        terminal_id: terminal_id.clone(),
                    },
                ))
                .await;
            let _ = client
                .broker
                .request(v1::client_request::Request::TerminalRelease(
                    v1::ClientTerminalRef {
                        terminal_id: terminal_id.clone(),
                    },
                ))
                .await;
            let _ = wait.await;
            return Err(harn_sandbox::SandboxError::TimedOut.into());
        }
    };
    let output = match tokio::time::timeout(
        EDITOR_SHELL_TIMEOUT,
        client
            .broker
            .request(v1::client_request::Request::TerminalOutput(
                v1::ClientTerminalRef {
                    terminal_id: terminal_id.clone(),
                },
            )),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            let _ = client
                .broker
                .request(v1::client_request::Request::TerminalKill(
                    v1::ClientTerminalRef {
                        terminal_id: terminal_id.clone(),
                    },
                ))
                .await;
            let _ = client
                .broker
                .request(v1::client_request::Request::TerminalRelease(
                    v1::ClientTerminalRef { terminal_id },
                ))
                .await;
            return Err(harn_sandbox::SandboxError::TimedOut.into());
        }
    };
    let _ = client
        .broker
        .request(v1::client_request::Request::TerminalRelease(
            v1::ClientTerminalRef { terminal_id },
        ))
        .await;
    let waited = waited.map_err(|_| "editor terminal failed".to_string())?;
    let output = output.map_err(|_| "editor terminal failed".to_string())?;
    if !waited.ok {
        return Err(waited.error);
    }
    let text = output.text()?;
    Ok(serde_json::json!({
        "ok": true,
        "exit_code": waited.exit_code,
        "stdout": text,
        "stderr": "",
        "truncated": text.len() >= MAX_FILE_BYTES as usize,
    }))
}

fn resolve(root: &Path, arguments: &Value, mutable: bool) -> Result<std::path::PathBuf, String> {
    let raw = required_str(arguments, "path")?;
    if mutable {
        path::resolve_mutable(root, raw).map_err(ToString::to_string)
    } else {
        path::resolve(root, raw).map_err(ToString::to_string)
    }
}

fn optional_start(arguments: &Value) -> Result<u64, String> {
    match arguments.get("start").and_then(Value::as_u64) {
        Some(0) => Err("invalid arguments".to_string()),
        Some(value) => Ok(value),
        None => Ok(1),
    }
}

fn optional_count(arguments: &Value) -> Result<u64, String> {
    match arguments.get("count").and_then(Value::as_u64) {
        Some(0) => Err("invalid arguments".to_string()),
        Some(value) => Ok(value),
        None => Ok(200),
    }
}
