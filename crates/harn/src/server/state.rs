use std::sync::Arc;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::log::EventLog;
use super::serve::ServeError;
use crate::session::Session;
use crate::turns::{Completer, SuperGlueCompleter, TurnHub, TurnPlugin};

/// Shared server state. One event log and one active session.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) server_id: String,
    pub(crate) version: &'static str,
    pub(crate) log: Arc<Mutex<EventLog>>,
    pub(crate) hub: Arc<TurnHub>,
    /// Cancelled on Ctrl-C so open event streams can end.
    pub(crate) shutdown: CancellationToken,
}

/// Create state with the default model. Tests use this so they do not read a config file.
#[cfg(test)]
pub(crate) async fn boot_state() -> Result<AppState, ServeError> {
    let model = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_MODEL.to_string(),
    ));
    let thinking = Arc::new(std::sync::Mutex::new(
        crate::config::DEFAULT_THINKING.to_string(),
    ));
    let completer = SuperGlueCompleter::new(
        Arc::clone(&model),
        Arc::clone(&thinking),
        crate::config::DEFAULT_MAX_TOOL_ROUNDS,
    )?;
    boot_with(
        Arc::new(completer),
        Vec::new(),
        model,
        thinking,
        Session::memory("test"),
    )
    .await
}

/// Boot the production completer with `model` and the enabled plugin ids.
pub(crate) async fn boot_with_model(
    model: &str,
    plugin_ids: &[String],
    thinking: &str,
    max_tool_rounds: u32,
) -> Result<AppState, ServeError> {
    let model_slot = Arc::new(std::sync::Mutex::new(model.to_string()));
    let thinking_slot = Arc::new(std::sync::Mutex::new(thinking.to_string()));
    let completer = SuperGlueCompleter::new(
        Arc::clone(&model_slot),
        Arc::clone(&thinking_slot),
        max_tool_rounds,
    )?;
    let plugins = crate::turns::catalog()
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?
        .enable(plugin_ids)
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let cwd = crate::rules::workspace_root()
        .to_string_lossy()
        .into_owned();
    let session = Session::resume(&crate::session::session_root(), &cwd);
    boot_with(
        Arc::new(completer),
        plugins,
        model_slot,
        thinking_slot,
        session,
    )
    .await
}

/// Boot with a caller-supplied completer and plugin list.
pub(crate) async fn boot_with(
    completer: Arc<dyn Completer>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    model: Arc<std::sync::Mutex<String>>,
    thinking: Arc<std::sync::Mutex<String>>,
    session: Session,
) -> Result<AppState, ServeError> {
    let server_id = new_server_id();
    let version = env!("CARGO_PKG_VERSION");
    let mut log = EventLog::new();
    log.record_ready(&server_id, version)
        .map_err(|_| ServeError::Ready)?;
    let log = Arc::new(Mutex::new(log));
    let bus = Arc::new(crate::turns::ToolBus::new(Arc::clone(&log)));
    let tools = crate::turns::registry_from(&plugins, Arc::clone(&bus))
        .await
        .map_err(|err| ServeError::Plugins(err.message.to_string()))?;
    let hub = Arc::new(TurnHub::new(
        Arc::clone(&log),
        completer,
        plugins,
        tools,
        bus,
        crate::turns::ModelSlots { model, thinking },
        session,
    ));
    Ok(AppState {
        server_id,
        version,
        log,
        hub,
        shutdown: CancellationToken::new(),
    })
}

fn new_server_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos:x}-{n}", std::process::id())
}
