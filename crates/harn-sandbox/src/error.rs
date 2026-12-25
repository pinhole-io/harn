//! Short failures for sandbox operations.
//!
//! [`Display`] is the client string. It does not include a path, a body,
//! or command output.

use thiserror::Error;

/// A sandbox operation failed.
///
/// The display text is stable. Callers may show it. They must not parse it
/// to choose a branch.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SandboxError {
    /// The path is empty, absolute in the wrong way, or leaves the root.
    #[error("invalid path")]
    InvalidPath,
    /// The command is empty or contains a null byte.
    #[error("invalid command")]
    InvalidCommand,
    /// The command would wipe `/` or leave the workspace.
    #[error("destructive command")]
    DestructiveCommand,
    /// The command uses an unquoted expansion the guard cannot inspect.
    #[error("opaque command")]
    OpaqueCommand,
    /// `git push` is not a tool the sandbox runs.
    #[error("git push is denied")]
    GitPushDenied,
    /// Bubblewrap is not available on this host.
    #[error("sandbox unavailable")]
    Unavailable,
    /// The sandbox process could not be started or read.
    #[error("sandbox failed")]
    Failed,
    /// A host `sh -c` could not be started or read.
    #[error("shell failed")]
    ShellFailed,
    /// The path does not exist.
    #[error("not found")]
    NotFound,
    /// The path exists and is not a file.
    #[error("not a file")]
    NotAFile,
    /// The path exists and is not a directory.
    #[error("not a directory")]
    NotADirectory,
    /// A read window started at line 0.
    #[error("invalid start")]
    InvalidStart,
    /// A read window asked for zero lines.
    #[error("invalid count")]
    InvalidCount,
    /// The file or the write body is over the byte cap.
    #[error("file too large")]
    FileTooLarge,
    /// A create hit a path that already exists.
    #[error("already exists")]
    AlreadyExists,
    /// Command output crossed the byte cap.
    #[error("output too large")]
    OutputTooLarge,
    /// The command crossed the time cap.
    #[error("timed out")]
    TimedOut,
    /// File bytes are not UTF-8.
    #[error("not utf-8")]
    NotUtf8,
    /// The ripgrep pattern is empty or invalid.
    #[error("invalid pattern")]
    InvalidPattern,
    /// The ripgrep glob is invalid.
    #[error("invalid glob")]
    InvalidGlob,
    /// A background process policy was rejected.
    #[error("invalid process")]
    InvalidProcess,
    /// A background process could not start.
    #[error("process failed")]
    ProcessFailed,
    /// A background process crossed the time cap.
    #[error("process timed out")]
    ProcessTimedOut,
    /// A background process crossed the output cap.
    #[error("process output too large")]
    ProcessOutputTooLarge,
    /// `docker` is not a valid background command.
    #[error("docker background is refused")]
    DockerBackgroundRefused,
    /// The docker argv does not match the allowlist.
    #[error("docker command refused")]
    DockerRefused,
    /// The docker client could not run.
    #[error("docker failed")]
    DockerFailed,
    /// The docker client is not on this host.
    #[error("docker unavailable")]
    DockerUnavailable,
}

impl From<SandboxError> for String {
    fn from(error: SandboxError) -> Self {
        error.to_string()
    }
}
