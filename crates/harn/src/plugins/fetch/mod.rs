//! Fetch text from an HTTP or HTTPS URL.
//!
//! The server binary refuses loopback, link-local, and private addresses.
//! Tests still parse those URLs so the local HTTP fixture can run.

mod plugin;
mod request;

#[cfg(test)]
mod tests;

pub(crate) use plugin::{Fetch, ID};
pub(crate) use request::host_is_blocked;
#[cfg(test)]
pub(super) use request::{FetchTool, MAX_BODY_BYTES, parse_url};
