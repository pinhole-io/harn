//! Probe the loopback server and start one when it is down.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};

const READY_WAIT: Duration = Duration::from_secs(10);

/// A server this process started. Drop kills it.
pub(crate) struct StartedServer {
    child: Child,
}

impl Drop for StartedServer {
    fn drop(&mut self) {
        let Some(pid) = self.child.id() else {
            return;
        };
        signal_term(pid);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => break,
            }
        }
        let _ = self.child.start_kill();
        let _ = self.child.try_wait();
    }
}

fn signal_term(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    if pid <= 0 {
        return;
    }
    // SAFETY: `pid` is the child from `Child::id`. Signal 15 is SIGTERM.
    let _ = unsafe { kill(pid, 15) };
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Return a child when this process had to start the server.
pub(crate) async fn ensure_server(base_url: &str) -> Result<Option<StartedServer>, String> {
    if health(base_url).await {
        return Ok(None);
    }
    let (host, port) = bind_from_url(base_url)?;
    let log_path = server_log_path()?;
    let log = super::open_private_log(&log_path, "server log is unavailable")?;
    let exe = std::env::current_exe().map_err(|_| "harn binary is unavailable".to_string())?;
    let child = Command::new(exe)
        .arg("server")
        .arg("--host")
        .arg(host)
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(
            log.try_clone()
                .map_err(|_| "server log is unavailable".to_string())?,
        )
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| {
            format!(
                "harn server did not start: {}",
                crate::fault::safe_error(&err)
            )
        })?;
    let mut started = StartedServer { child };
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    while tokio::time::Instant::now() < deadline {
        if health(base_url).await {
            return Ok(Some(started));
        }
        if started
            .child
            .try_wait()
            .ok()
            .and_then(|status| status)
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(started);
    Err(ready_failure_from_log(&log_path))
}

async fn health(base_url: &str) -> bool {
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
    use super::ready_failure;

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
