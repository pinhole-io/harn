use std::sync::Arc;

use tokio::sync::Mutex;

use crate::log::EventLog;
use crate::serve::ServeError;

/// Shared server state. One event log. No session id.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) server_id: String,
    pub(crate) version: &'static str,
    pub(crate) log: Arc<Mutex<EventLog>>,
}

/// Create state and record the ready event before the socket accepts clients.
pub(crate) fn boot_state() -> Result<AppState, ServeError> {
    let server_id = new_server_id();
    let version = env!("CARGO_PKG_VERSION");
    let mut log = EventLog::new();
    log.record_ready(&server_id, version)
        .map_err(|_| ServeError::Ready)?;
    Ok(AppState {
        server_id,
        version,
        log: Arc::new(Mutex::new(log)),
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
