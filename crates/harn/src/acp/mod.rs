//! `harn acp` speaks Agent Client Protocol on stdio.
//!
//! Stdout carries JSON-RPC only. Logs go to stderr and `$HARN_HOME/logs/acp.log`.

mod agent;
mod command;
#[cfg(test)]
mod drive;
mod editor;
mod mapping;
mod options;
mod replay;
mod server;
mod turn;

pub(crate) use mapping::shell_summary;

use std::fs::OpenOptions;
use std::io::IsTerminal;

use tracing_subscriber::fmt::writer::MakeWriterExt;

/// Serve ACP on stdio. Start the loopback server when `/health` fails.
pub async fn run(base_url: String, debug: bool) -> Result<(), String> {
    init_acp_tracing(debug)?;
    let started = server::ensure_server(&base_url).await?;
    let result = agent::serve(base_url, agent_client_protocol::Stdio::new()).await;
    drop(started);
    result.map_err(|err| err.to_string())
}

fn init_acp_tracing(debug: bool) -> Result<(), String> {
    let dir = crate::prompting::harn_home().join("logs");
    std::fs::create_dir_all(&dir).map_err(|_| "log directory is unavailable".to_string())?;
    let file = open_private_log(&dir.join("acp.log"), "acp log is unavailable")?;
    let from_env = std::env::var("RUST_LOG").ok();
    let selected = crate::utilities::observe::log_filter(debug, from_env.as_deref());
    let filter = tracing_subscriber::EnvFilter::try_new(selected)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("harn=info"));
    let writer = std::io::stderr.and(file);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(writer)
        .try_init()
        .map_err(|_| "logging is already active".to_string())
}

fn open_private_log(
    path: &std::path::Path,
    unavailable: &'static str,
) -> Result<std::fs::File, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(unavailable.to_string());
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| unavailable.to_string())?;
    let mut permissions = file
        .metadata()
        .map_err(|_| unavailable.to_string())?
        .permissions();
    permissions.set_mode(0o600);
    std::fs::set_permissions(path, permissions).map_err(|_| unavailable.to_string())?;
    Ok(file)
}
