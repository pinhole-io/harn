use super::*;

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
