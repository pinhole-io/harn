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

const TIMEOUT: Duration = Duration::from_secs(30);

struct Finished {
    exit_code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
}

pub(crate) fn accept_command(root: &Path, command: &str) -> Result<(), String> {
    if command.is_empty() || command.contains('\0') {
        return Err("invalid command".to_string());
    }
    if command_pushes(command) {
        return Err("git push is denied".to_string());
    }
    let cwd = root
        .canonicalize()
        .map_err(|_| "invalid path".to_string())?;
    if !cwd.is_dir() {
        return Err("invalid path".to_string());
    }
    harn_sandbox::check_command(&cwd, command)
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
    if command_pushes(command) {
        return Err("git push is denied".to_string());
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
    let stdout_thread = std::thread::spawn(move || read_all(stdout));
    let stderr_thread = std::thread::spawn(move || read_all(stderr));
    let status = match wait_timeout(&mut child) {
        Ok(status) => status,
        Err(err) => {
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(err);
        }
    };
    let stdout = join_output(stdout_thread)?;
    let stderr = join_output(stderr_thread)?;
    let exit_code = status.code().ok_or_else(|| "shell failed".to_string())?;
    Ok(Finished {
        exit_code,
        stdout,
        stderr,
        truncated: false,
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

fn join_output(handle: std::thread::JoinHandle<Result<String, String>>) -> Result<String, String> {
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err("shell failed".to_string()),
    }
}

fn read_all(mut reader: impl Read) -> Result<String, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("shell failed".to_string()),
        };
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// True when a shell segment invokes `git push`.
pub(super) fn command_pushes(command: &str) -> bool {
    command.split(['\n', ';', '|', '&']).any(|segment| {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let git = tokens
            .iter()
            .any(|token| *token == "git" || token.ends_with("/git"));
        git && tokens.contains(&"push")
    })
}

#[cfg(test)]
mod tests {
    use super::command_pushes;

    #[test]
    fn git_push_is_denied_and_other_git_commands_are_not() {
        assert!(command_pushes("git push"));
        assert!(command_pushes("git -C ../repo push origin main"));
        assert!(command_pushes("echo ok && git push"));
        assert!(!command_pushes("git status"));
        assert!(!command_pushes("git merge --no-ff harn/task"));
    }
}
