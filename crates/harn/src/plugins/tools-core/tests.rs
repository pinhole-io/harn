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

fn bubblewrap_available() -> bool {
    harn_sandbox::SandboxType::Bubblewrap.is_available()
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
