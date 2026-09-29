//! Fetch text from an HTTP or HTTPS URL.
//!
//! The default configuration enables this plugin. It can reach private-network services.

mod plugin;
mod request;

#[cfg(test)]
mod tests;

pub(crate) use plugin::{Fetch, ID};
#[cfg(test)]
pub(super) use request::{FetchTool, MAX_BODY_BYTES, parse_url};
