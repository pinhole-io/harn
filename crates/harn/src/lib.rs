//! Harn server.
//!
//! The server keeps one event log. Clients attach to the server.
//! There is no session id on the wire.

mod chat;
mod client;
mod config;
mod fault;
mod observe;
mod rules;
mod server;
mod turns;

#[path = "plugins/tools-core/mod.rs"]
mod tools_core;

pub use config::{CliOverrides, Config, ConfigError};
pub use turns::{PluginReport, PluginStatus, plugin_report};

pub use chat::chat;
pub use client::{
    ClientError, DEFAULT_SOURCE, consume_event, fetch_info, follow_events, parse_meta, post_cancel,
    post_hello, post_ping, post_send, post_submit,
};
pub use observe::init_tracing;
pub use server::{BindError, ServeError, parse_bind, serve};

#[cfg(test)]
mod tests;
