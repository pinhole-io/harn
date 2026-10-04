//! Loopback HTTP server and the event log.

mod bind;
mod catalog;
pub(crate) mod log;
pub(crate) mod routes;
mod serve;
pub(crate) mod state;

pub use bind::{BindError, parse_bind};
pub use serve::{ServeError, serve, serve_config};
