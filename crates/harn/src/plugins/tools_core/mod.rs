//! File tools.
//!
//! A loopback client can submit a prompt. The model can then call these tools.
//! A relative path starts at the workspace root. An absolute path is used as given.
//! A file over 256 KiB is rejected.
//! `ls` lists a directory. It does not return file contents.
//! `shell` runs a command in the workspace root.
//! Each tool carries a [`harn_sandbox::SandboxType`]. `Off` uses the host.
//! An error is a short JSON value and does not include file contents.

mod file;
mod list;
mod patch;
mod path;
mod plugin;
mod shell;

pub(crate) use file::required_str;
#[cfg(test)]
pub(super) use file::{FileTool, Kind, MAX_FILE_BYTES};
pub(crate) use list::mention_paths;
pub(crate) use patch::header_paths;
pub(crate) use plugin::{ID, ToolsCore};

#[cfg(test)]
mod tests;
