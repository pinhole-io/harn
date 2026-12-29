//! File tools.
//!
//! A loopback client can submit a prompt. The model can then call these tools.
//! A relative path starts at the workspace root. An absolute path is used as given.
//! A file over 256 KiB is rejected.
//! `read` returns a line window. `ls` lists a directory. `grep` searches with ripgrep.
//! `write` creates or replaces a whole file. `shell` runs a command that must exit.
//! Each tool carries a [`harn_sandbox::SandboxType`]. `Off` uses the host.
//! An error is a short JSON value and does not include file contents.

mod audit;
mod delegate;
mod file;
mod list;
mod patch;
mod path;
mod plugin;
mod shell;

pub(crate) use path::contain;

pub(crate) use file::required_str;
#[cfg(test)]
pub(super) use file::{FileTool, Kind, MAX_FILE_BYTES};
pub(crate) use list::mention_paths;
pub(crate) use list::mention_paths_under;
pub(crate) use patch::header_paths;
pub(crate) use plugin::{ID, ToolsCore};

/// `true` when this host can start a Bubblewrap sandbox.
#[cfg(test)]
pub(crate) fn bubblewrap_available() -> bool {
    harn_sandbox::SandboxType::Bubblewrap.is_available()
}

#[cfg(test)]
mod tests;
