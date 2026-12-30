//! Probe the loopback server and start one when it is down.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::server::lease::{self, ClientLease};

const READY_WAIT: Duration = Duration::from_secs(10);

/// Hold the shared server and start it when it is down.
///
/// The server runs in its own process group. An ACP host that kills this
/// client's group must not stop a server that other clients still use.
pub(crate) async fn ensure_server(base_url: &str) -> Result<Option<ClientLease>, String> {
    let (host, port) = match bind_from_url(base_url) {
        Ok(bind) => bind,
        Err(err) => {
            return if health(base_url).await {
                Ok(None)
            } else {
                Err(err)
            };
        }
    };
    let held = ClientLease::join(&lease::lease_path(port), READY_WAIT)
        .await
        .map_err(|_| "server lease is unavailable".to_string())?;
    let _starting = lease::start_guard(&lease::start_path(port), READY_WAIT * 2)
        .await
        .map_err(|_| "server lease is unavailable".to_string())?;
    if health(base_url).await {
        return Ok(Some(held));
    }
    let log_path = server_log_path()?;
    let log = super::open_private_log(&log_path, "server log is unavailable")?;
    let exe = std::env::current_exe().map_err(|_| "harn binary is unavailable".to_string())?;
    let mut command = server_command(exe, &host, port);
    let mut child = command
        .stdout(
            log.try_clone()
                .map_err(|_| "server log is unavailable".to_string())?,
        )
        .stderr(log)
        .spawn()
        .map_err(|err| {
            format!(
                "harn server did not start: {}",
                crate::fault::safe_error(&err)
            )
        })?;
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    while tokio::time::Instant::now() < deadline {
        if health(base_url).await {
            tokio::spawn(watch_exit(child));
            return Ok(Some(held));
        }
        if let Ok(Some(status)) = child.try_wait() {
            tracing::warn!(%status, "harn server exited before it was ready");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_unready(&mut child).await;
    Err(ready_failure_from_log(&log_path))
}

fn server_command(exe: PathBuf, host: &str, port: u16) -> Command {
    let mut command = Command::new(exe);
    command
        .arg("server")
        .arg("--host")
        .arg(host)
        .arg("--port")
        .arg(port.to_string())
        .arg("--acp-lease")
        .stdin(Stdio::null())
        .process_group(0);
    command
}

async fn stop_unready(child: &mut Child) {
    let Some(pid) = child.id() else {
        return;
    };
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}

/// Log how the server ended while this client still runs.
async fn watch_exit(mut child: Child) {
    match child.wait().await {
        Ok(status) => tracing::warn!(%status, "harn server exited"),
        Err(err) => tracing::warn!(error = %err, "harn server exit status is unavailable"),
    }
}

pub(super) async fn health(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Ok(url) = url.join("/health") else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return false;
    };
    let loopback = url.host_str().is_some_and(url_host_is_loopback);
    let mut request = client.get(url);
    if loopback && let Ok(token) = crate::server::auth::read_bearer() {
        request = request.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
    }
    request
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

fn bind_from_url(base_url: &str) -> Result<(String, u16), String> {
    let url = reqwest::Url::parse(base_url).map_err(|_| "server url is invalid".to_string())?;
    let host = url
        .host_str()
        .ok_or_else(|| "server url is invalid".to_string())?;
    if !url_host_is_loopback(host) {
        return Err("server url is invalid".to_string());
    }
    let port = url
        .port()
        .ok_or_else(|| "server url is invalid".to_string())?;
    let host = if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        host
    };
    crate::server::parse_bind(host, port).map_err(|_| "server url is invalid".to_string())?;
    Ok((host.to_string(), port))
}

/// `host` is a URL host, with no port. `::1` stays intact.
pub(super) fn url_host_is_loopback(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn ready_failure_from_log(path: &std::path::Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    ready_failure(&text)
}

fn ready_failure(log: &str) -> String {
    let reason = log.lines().rev().find_map(|line| {
        let clean = strip_ansi(line);
        let clean = clean.trim();
        clean
            .strip_prefix("error:")
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    });
    match reason {
        Some(reason) => format!(
            "harn server did not become ready: {}",
            crate::fault::safe_error(&reason)
        ),
        None => "harn server did not become ready".to_string(),
    }
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for next in chars.by_ref() {
                if next == 'm' {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn server_log_path() -> Result<PathBuf, String> {
    let dir = crate::prompting::harn_home().join("logs");
    std::fs::create_dir_all(&dir).map_err(|_| "log directory is unavailable".to_string())?;
    Ok(dir.join("server.log"))
}

#[cfg(test)]
mod tests {
    use super::{ready_failure, server_command};

    #[tokio::test]
    async fn started_server_runs_outside_the_client_process_group() {
        use std::os::unix::fs::PermissionsExt;

        let exe = std::env::temp_dir().join(format!("harn-acp-group-{}", std::process::id()));
        std::fs::write(&exe, "#!/bin/sh\nexec sleep 30\n")
            .unwrap_or_else(|err| panic!("script: {err}"));
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|err| panic!("mode: {err}"));
        let mut child = server_command(exe.clone(), "127.0.0.1", 4097)
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|err| panic!("spawn: {err}"));
        let pid = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(rustix::process::Pid::from_raw)
            .unwrap_or_else(|| panic!("pid"));
        let group = rustix::process::getpgid(Some(pid)).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(group, pid);
        assert_ne!(group, rustix::process::getpgrp());
        let _ = child.kill().await;
        let _ = std::fs::remove_file(exe);
    }

    #[test]
    fn ready_failure_keeps_the_server_error() {
        let log = "\u{1b}[2m2026\u{1b}[0m info listening\nerror: failed to start plugin charlotte: browser host failed: browser missing\n";
        assert_eq!(
            ready_failure(log),
            "harn server did not become ready: failed to start plugin charlotte: browser host failed: browser missing"
        );
    }

    #[test]
    fn ready_failure_without_an_error_line_stays_short() {
        assert_eq!(
            ready_failure("listening\n"),
            "harn server did not become ready"
        );
    }
}
