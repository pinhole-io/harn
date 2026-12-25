use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::turns::TurnPlugin;
use superglue::tools::Tool;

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
    if !bubblewrap_available() {
        return;
    }
    let dir = temp_dir();
    let outside = temp_dir();
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let note = dir.0.join("note.txt");

    let created = call(
        tool(&tools, "write"),
        serde_json::json!({"path": "note.txt", "content": "alpha\n"}),
    )
    .await;
    assert_eq!(
        created.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{created}"
    );
    assert_eq!(read_fixture(&note), "alpha\n");

    let again = call(
        tool(&tools, "write"),
        serde_json::json!({"path": "note.txt", "content": "nope\n"}),
    )
    .await;
    assert_eq!(
        again.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{again}"
    );
    assert_eq!(read_fixture(&note), "nope\n");

    let read = call(
        tool(&tools, "read"),
        serde_json::json!({"path": "note.txt"}),
    )
    .await;
    assert_eq!(
        read.get("text").and_then(serde_json::Value::as_str),
        Some("nope\n")
    );
    assert_eq!(
        read.get("start").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    assert_eq!(
        read.get("lines").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    assert!(read.get("next").is_none());

    let replaced = call(
        tool(&tools, "write"),
        serde_json::json!({"path": "note.txt", "content": "hello world"}),
    )
    .await;
    assert_eq!(
        replaced.get("ok").and_then(serde_json::Value::as_bool),
        Some(true)
    );

    let patched = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-hello world\n+hello there\n*** End Patch\n"
        }),
    )
    .await;
    assert_eq!(
        patched.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{patched}"
    );
    assert_eq!(read_fixture(&note), "hello there");

    let missed = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-missing\n+x\n*** End Patch\n"
        }),
    )
    .await;
    assert!(
        missed
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|error| error.contains("did not match")),
        "{missed}"
    );
    assert_eq!(read_fixture(&note), "hello there");

    write_fixture(&note, "a\nx\na\n");
    let first = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n"
        }),
    )
    .await;
    assert_eq!(
        first.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{first}"
    );
    assert_eq!(read_fixture(&note), "b\nx\na\n");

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
    assert_error(&absolute, "path rejected");
    let outside_name = match outside.0.file_name().and_then(|name| name.to_str()) {
        Some(name) => name,
        None => panic!("outside dir has no name"),
    };
    let relative = call(
        tool(&tools, "read"),
        serde_json::json!({"path": format!("../{outside_name}/secret.txt")}),
    )
    .await;
    assert_error(&relative, "path rejected");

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
async fn read_returns_a_line_window() {
    if !bubblewrap_available() {
        return;
    }
    let dir = temp_dir();
    write_fixture(&dir.0.join("lines.txt"), "one\ntwo\nthree\nfour\n");
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let window = call(
        tool(&tools, "read"),
        serde_json::json!({"path": "lines.txt", "start": 2, "count": 2}),
    )
    .await;
    assert_eq!(
        window.get("text").and_then(serde_json::Value::as_str),
        Some("two\nthree\n"),
        "{window}"
    );
    assert_eq!(
        window.get("start").and_then(serde_json::Value::as_u64),
        Some(2)
    );
    assert_eq!(
        window.get("lines").and_then(serde_json::Value::as_u64),
        Some(2)
    );
    assert_eq!(
        window.get("next").and_then(serde_json::Value::as_u64),
        Some(4)
    );
}

#[tokio::test]
async fn grep_finds_workspace_matches() {
    let dir = temp_dir();
    write_fixture(&dir.0.join("note.txt"), "alpha\nbeta alpha\ngamma\n");
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let result = call(
        tool(&tools, "grep"),
        serde_json::json!({"pattern": "alpha", "path": "."}),
    )
    .await;
    assert_eq!(
        result.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{result}"
    );
    let matches = result
        .get("matches")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(matches.len(), 2, "{result}");
    assert_eq!(
        matches[0].get("path").and_then(serde_json::Value::as_str),
        Some("note.txt")
    );
    assert_eq!(
        matches[0].get("line").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}

#[tokio::test]
async fn apply_patch_keeps_files_when_a_later_hunk_misses() {
    if !bubblewrap_available() {
        return;
    }
    let dir = temp_dir();
    write_fixture(&dir.0.join("a.txt"), "one\n");
    write_fixture(&dir.0.join("b.txt"), "two\n");
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let value = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+alpha\n*** Update File: b.txt\n@@\n-missing\n+beta\n*** End Patch\n"
        }),
    )
    .await;
    assert!(
        value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|error| error.contains("b.txt") && error.contains("did not match")),
        "{value}"
    );
    assert_eq!(read_fixture(&dir.0.join("a.txt")), "one\n");
    assert_eq!(read_fixture(&dir.0.join("b.txt")), "two\n");
}

#[tokio::test]
async fn apply_patch_rejects_escaped_paths() {
    if !bubblewrap_available() {
        return;
    }
    let dir = temp_dir();
    let outside = temp_dir();
    write_fixture(&outside.0.join("secret.txt"), "secret");
    let outside_name = match outside.0.file_name().and_then(|name| name.to_str()) {
        Some(name) => name,
        None => panic!("outside dir has no name"),
    };
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let value = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": format!(
                "*** Begin Patch\n*** Update File: ../{outside_name}/secret.txt\n@@\n-secret\n+leaked\n*** End Patch\n"
            )
        }),
    )
    .await;
    assert_error(&value, "path rejected");
    assert_eq!(read_fixture(&outside.0.join("secret.txt")), "secret");
}

#[tokio::test]
async fn apply_patch_trims_trailing_whitespace_on_retry() {
    if !bubblewrap_available() {
        return;
    }
    let dir = temp_dir();
    write_fixture(&dir.0.join("note.txt"), "alpha  \nbeta\n");
    let core = ToolsCore::new(dir.0.clone());
    let tools = core.tools();
    let value = call(
        tool(&tools, "apply_patch"),
        serde_json::json!({
            "patch": "*** Begin Patch\n*** Update File: note.txt\n@@\n alpha\n-beta\n+gamma\n*** End Patch\n"
        }),
    )
    .await;
    assert_eq!(
        value.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{value}"
    );
    assert_eq!(read_fixture(&dir.0.join("note.txt")), "alpha\ngamma\n");
}

#[tokio::test]
async fn symlink_outside_the_root_is_rejected() {
    if !bubblewrap_available() {
        return;
    }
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
    assert_error(&value, "path rejected");
    assert_eq!(read_fixture(&secret), "secret");
}

#[tokio::test]
async fn shell_off_echoes_in_the_workspace() {
    let dir = temp_dir();
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Off,
        host_bins: harn_sandbox::HostBins::docker(),
        client: None,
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
async fn shell_off_keeps_output_past_the_old_byte_cap() {
    let dir = temp_dir();
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Off,
        host_bins: harn_sandbox::HostBins::docker(),
        client: None,
    };
    let bytes = (256 * 1024) + 8;
    let value = call(
        &tool,
        serde_json::json!({"command": format!("printf '%*s' {bytes} '' | tr ' ' a")}),
    )
    .await;
    let stdout = value
        .get("stdout")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    assert_eq!(stdout.len(), bytes, "{value}");
    assert_eq!(
        value.get("truncated").and_then(serde_json::Value::as_bool),
        Some(false),
        "{value}"
    );
}

#[tokio::test]
async fn read_off_stops_at_the_byte_cap() {
    let dir = temp_dir();
    let huge = format!("{}\n", "x".repeat(MAX_FILE_BYTES as usize + 8));
    write_fixture(&dir.0.join("big.txt"), &huge);
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Read,
        sandbox: harn_sandbox::SandboxType::Off,
        host_bins: harn_sandbox::HostBins::docker(),
        client: None,
    };
    let value = call(
        &tool,
        serde_json::json!({"path": "big.txt", "start": 1, "count": 10}),
    )
    .await;
    assert_eq!(
        value.get("error").and_then(serde_json::Value::as_str),
        Some("file too large"),
        "{value}"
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
        host_bins: harn_sandbox::HostBins::docker(),
        client: None,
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

#[tokio::test]
async fn shell_host_inherits_home() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = temp_dir();
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Host,
        host_bins: harn_sandbox::HostBins::none(),
        client: None,
    };
    let value = call(
        &tool,
        serde_json::json!({"command": "printf '%s' \"$HOME\""}),
    )
    .await;
    assert_eq!(
        value.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{value}"
    );
    assert_eq!(
        value.get("stdout").and_then(serde_json::Value::as_str),
        Some(home.to_string_lossy().as_ref()),
        "{value}"
    );
}

#[tokio::test]
async fn shell_host_runs_rm_inside_the_workspace() {
    let dir = temp_dir();
    let marker = dir.0.join("note.txt");
    write_fixture(&marker, "note");
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Host,
        host_bins: harn_sandbox::HostBins::none(),
        client: None,
    };
    let value = call(&tool, serde_json::json!({"command": "rm note.txt"})).await;
    assert_eq!(
        value.get("ok").and_then(serde_json::Value::as_bool),
        Some(true),
        "{value}"
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn shell_host_refuses_a_root_wipe() {
    let dir = temp_dir();
    let marker = dir.0.join("kept.txt");
    write_fixture(&marker, "kept");
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Host,
        host_bins: harn_sandbox::HostBins::none(),
        client: None,
    };
    let wiped = call(&tool, serde_json::json!({"command": "rm -rf /"})).await;
    assert_error(&wiped, "destructive command");
    assert_eq!(read_fixture(&marker), "kept");
}

#[tokio::test]
async fn shell_host_refuses_an_unquoted_expansion_as_opaque() {
    let dir = temp_dir();
    let tool = FileTool {
        root: Arc::new(dir.0.clone()),
        kind: Kind::Shell,
        sandbox: harn_sandbox::SandboxType::Host,
        host_bins: harn_sandbox::HostBins::none(),
        client: None,
    };
    let refused = call(&tool, serde_json::json!({"command": "echo $HOME"})).await;
    assert_error(&refused, "opaque command");
}
