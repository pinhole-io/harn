//! Harn server and command-line client.
//!
//! The server keeps one event log. Clients attach to the server.
//! There is no session id on the wire.

mod bind;
mod client;
mod log;
mod observe;
mod routes;
mod serve;
mod state;

pub use bind::{BindError, parse_bind};
pub use client::{
    ClientError, DEFAULT_SOURCE, consume_event, fetch_info, follow_events, parse_meta, post_hello,
    post_ping, post_send,
};
pub use observe::init_tracing;
pub use serve::{ServeError, serve};

#[cfg(test)]
mod tests;
