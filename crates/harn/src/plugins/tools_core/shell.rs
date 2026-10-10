//! Run one shell command in the workspace root.
//!
//! `Off` runs `sh -c` on the host and inherits the process environment.
//! `Host` also runs `sh -c` on the host and inherits the process environment.
//! A destructive `Host` command is gated by approval before this module runs.
//! `Bubblewrap` runs the same command inside Sandy with a clean environment
//! and no network. A missing `bwrap` does not run the command.
//! A destructive command is refused before `Off` or `Bubblewrap` starts.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_OUTPUT: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

struct Finished {
    exit_code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
}

pub(super) async fn run(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
    bins: &harn_sandbox::HostBins,
) -> Result<serde_json::Value, String> {
    let command = super::file::required_str(arguments, "command")?;
    if command.is_empty() || command.contains('\0') {
        return Err("invalid command".to_string());
    }
    let cwd = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    if !cwd.is_dir() {
        return Err("invalid path".to_string());
    }
    match sandbox {
        harn_sandbox::SandboxType::Off | harn_sandbox::SandboxType::Bubblewrap => {
            harn_sandbox::check_command(&cwd, command)?;
        }
        harn_sandbox::SandboxType::Host => {}
    }
    let finished = match sandbox {
        harn_sandbox::SandboxType::Off | harn_sandbox::SandboxType::Host => {
            host(&cwd, command).await?
        }
        harn_sandbox::SandboxType::Bubblewrap => {
            let output = harn_sandbox::shell(&cwd, command, bins).await?;
            Finished {
                exit_code: output.exit_code,
                stdout: output.stdout,
                stderr: output.stderr,
                truncated: output.truncated,
            }
        }
    };
    Ok(serde_json::json!({
        "ok": true,
        "exit_code": finished.exit_code,
        "stdout": finished.stdout,
        "stderr": finished.stderr,
        "truncated": finished.truncated,
    }))
}

async fn host(cwd: &Path, command: &str) -> Result<Finished, String> {
    let cwd = cwd.to_path_buf();
    let command = command.to_string();
    match tokio::task::spawn_blocking(move || host_blocking(&cwd, &command)).await {
        Ok(result) => result,
        Err(_) => Err("shell failed".to_string()),
    }
}

fn host_blocking(cwd: &Path, command: &str) -> Result<Finished, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "shell failed".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "shell failed".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "shell failed".to_string())?;
    let stdout_thread = std::thread::spawn(move || read_capped(stdout));
    let stderr_thread = std::thread::spawn(move || read_capped(stderr));
    let status = match wait_timeout(&mut child) {
        Ok(status) => status,
        Err(err) => {
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(err);
        }
    };
    let (stdout, stdout_truncated) = join_capped(stdout_thread)?;
    let (stderr, stderr_truncated) = join_capped(stderr_thread)?;
    let exit_code = status.code().ok_or_else(|| "shell failed".to_string())?;
    Ok(Finished {
        exit_code,
        stdout,
        stderr,
        truncated: stdout_truncated || stderr_truncated,
    })
}

fn wait_timeout(child: &mut std::process::Child) -> Result<std::process::ExitStatus, String> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if start.elapsed() >= TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err("shell failed".to_string()),
        }
    }
}

fn join_capped(
    handle: std::thread::JoinHandle<Result<(String, bool), String>>,
) -> Result<(String, bool), String> {
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err("shell failed".to_string()),
    }
}

fn read_capped(mut reader: impl Read) -> Result<(String, bool), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("shell failed".to_string()),
        };
        if truncated {
            continue;
        }
        let room = MAX_OUTPUT.saturating_sub(buf.len());
        if n > room {
            buf.extend_from_slice(&chunk[..room]);
            truncated = true;
        } else {
            buf.extend_from_slice(&chunk[..n]);
        }
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}
