//! Run one shell command in the workspace root.
//!
//! `Off` runs `sh -c` on the host and inherits the process environment.
//! `Host` also runs `sh -c` on the host and inherits the process environment.
//! `Bubblewrap` runs the same command inside Sandy with a clean environment
//! and no network. A missing `bwrap` does not run the command.
//! A destructive command is refused before `Off`, `Host`, or `Bubblewrap` starts.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use harn_sandbox::SandboxError;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

struct Finished {
    exit_code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
}

pub(crate) fn accept_command(root: &Path, command: &str) -> Result<(), String> {
    if command.is_empty() || command.contains('\0') {
        return Err(SandboxError::InvalidCommand.into());
    }
    if command_pushes(command) {
        return Err(SandboxError::GitPushDenied.into());
    }
    let cwd = root.canonicalize().map_err(|_| SandboxError::InvalidPath)?;
    if !cwd.is_dir() {
        return Err(SandboxError::InvalidPath.into());
    }
    harn_sandbox::check_command(&cwd, command)?;
    Ok(())
}

pub(super) async fn run(
    root: &Path,
    arguments: &serde_json::Value,
    sandbox: harn_sandbox::SandboxType,
    bins: &harn_sandbox::HostBins,
) -> Result<serde_json::Value, String> {
    let command = super::file::required_str(arguments, "command")?;
    if command.is_empty() || command.contains('\0') {
        return Err(SandboxError::InvalidCommand.into());
    }
    if command_pushes(command) {
        return Err(SandboxError::GitPushDenied.into());
    }
    let cwd = root.canonicalize().map_err(|_| SandboxError::InvalidPath)?;
    if !cwd.is_dir() {
        return Err(SandboxError::InvalidPath.into());
    }
    harn_sandbox::check_command(&cwd, command)?;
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

async fn host(cwd: &Path, command: &str) -> Result<Finished, SandboxError> {
    let cwd = cwd.to_path_buf();
    let command = command.to_string();
    match tokio::task::spawn_blocking(move || host_blocking(&cwd, &command)).await {
        Ok(result) => result,
        Err(_) => Err(SandboxError::ShellFailed),
    }
}

fn host_blocking(cwd: &Path, script: &str) -> Result<Finished, SandboxError> {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|_| SandboxError::ShellFailed)?;
    let stdout = child.stdout.take().ok_or(SandboxError::ShellFailed)?;
    let stderr = child.stderr.take().ok_or(SandboxError::ShellFailed)?;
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
    let (stdout, stdout_truncated) = join_output(stdout_thread)?;
    let (stderr, stderr_truncated) = join_output(stderr_thread)?;
    let exit_code = status.code().ok_or(SandboxError::ShellFailed)?;
    Ok(Finished {
        exit_code,
        stdout,
        stderr,
        truncated: stdout_truncated || stderr_truncated,
    })
}

fn wait_timeout(child: &mut std::process::Child) -> Result<std::process::ExitStatus, SandboxError> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if start.elapsed() >= TIMEOUT => {
                kill_group(child);
                return Err(SandboxError::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err(SandboxError::ShellFailed),
        }
    }
}

fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .output();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn join_output(
    handle: std::thread::JoinHandle<Result<(String, bool), SandboxError>>,
) -> Result<(String, bool), SandboxError> {
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err(SandboxError::ShellFailed),
    }
}

fn read_capped(mut reader: impl Read) -> Result<(String, bool), SandboxError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(SandboxError::ShellFailed),
        };
        if buf.len() >= MAX_OUTPUT_BYTES {
            truncated = true;
            continue;
        }
        let room = MAX_OUTPUT_BYTES - buf.len();
        let take = n.min(room);
        buf.extend_from_slice(&chunk[..take]);
        if take < n {
            truncated = true;
        }
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

/// True when the sandbox parser sees `git push`.
pub(super) fn command_pushes(command: &str) -> bool {
    harn_sandbox::command_pushes(command)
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
