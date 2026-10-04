//! Built-in server plugins.

pub(crate) mod agents;
pub(crate) mod dispatcher;
pub(crate) mod fetch;
#[cfg(feature = "porque")]
pub(crate) mod porque;
pub(crate) mod processes;
pub(crate) mod sessions;
#[path = "user-input/mod.rs"]
pub(crate) mod user_input;
