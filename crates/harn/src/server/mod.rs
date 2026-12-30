//! Loopback HTTP server and the event log.

pub(crate) mod auth;
mod bind;
pub(crate) mod catalog;
pub(crate) mod lease;
pub(crate) mod log;
pub(crate) mod routes;
mod serve;
pub(crate) mod state;

pub use bind::{BindError, parse_bind};
pub use serve::{ServeError, serve, serve_config, serve_leased_config};
