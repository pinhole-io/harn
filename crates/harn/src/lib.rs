//! Harn server.
//!
//! The server keeps one event log and optional plugin-owned state.
//! Clients attach to the server.

mod client;
mod config;
/// Example clients that use Harn.
pub mod examples;
mod plugins;
mod prompting;
mod server;
mod turns;
mod utilities;

#[path = "plugins/tools-core/mod.rs"]
mod tools_core;

pub use config::{CliOverrides, Config, ConfigError};
pub use turns::{PluginReport, PluginStatus, plugin_report};

pub use client::{
    ClientError, DEFAULT_SOURCE, consume_event, fetch_info, fetch_session, follow_events,
    parse_meta, post_branch, post_cancel, post_compact, post_fork, post_hello, post_new_session,
    post_ping, post_send, post_submit,
};
pub use server::{BindError, ServeError, parse_bind, serve};
pub(crate) use utilities::fault;
pub use utilities::observe::init_tracing;

#[cfg(test)]
mod tests;
