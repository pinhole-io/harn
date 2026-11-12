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
        let _ = self.child.start_kill();
    }
}

/// Return a child when this process had to start the server.
pub(crate) async fn ensure_server(base_url: &str) -> Result<Option<StartedServer>, String> {
    if health(base_url).await {
        return Ok(None);
    }
    let log_path = server_log_path()?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|_| "server log is unavailable".to_string())?;
    let exe = std::env::current_exe().map_err(|_| "harn binary is unavailable".to_string())?;
    let child = Command::new(exe)
        .arg("server")
        .stdin(Stdio::null())
        .stdout(
            log.try_clone()
                .map_err(|_| "server log is unavailable".to_string())?,
        )
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "harn server did not start".to_string())?;
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    while tokio::time::Instant::now() < deadline {
        if health(base_url).await {
            return Ok(Some(StartedServer { child }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("harn server did not become ready".to_string())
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
        .build()
    else {
        return false;
    };
    client
        .get(url)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

fn server_log_path() -> Result<PathBuf, String> {
    let dir = crate::prompting::harn_home().join("logs");
    std::fs::create_dir_all(&dir).map_err(|_| "log directory is unavailable".to_string())?;
    Ok(dir.join("server.log"))
}
