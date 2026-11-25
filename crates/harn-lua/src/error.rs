//! Errors from the sandboxed Lua runtime.

use std::path::PathBuf;

/// Failure while loading or running Lua.
#[derive(Debug, thiserror::Error)]
pub enum LuaError {
    /// A file could not be read.
    #[error("failed to read {path}: {source}")]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// OS error.
        #[source]
        source: std::io::Error,
    },
    /// A short reason. It does not include a secret.
    #[error("{0}")]
    Message(String),
    /// The worker thread is gone.
    #[error("lua runtime stopped")]
    Stopped,
}
