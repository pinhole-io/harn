//! Built-in server plugins.

pub(crate) mod agents;
#[cfg(feature = "charlotte")]
pub(crate) mod charlotte;
pub(crate) mod coding;
pub(crate) mod dispatcher;
pub(crate) mod fetch;
#[cfg(feature = "keel")]
pub(crate) mod keel;
pub(crate) mod lua;
pub(crate) mod mcp;
pub(crate) mod plan;
#[cfg(feature = "porque")]
pub(crate) mod porque;
pub(crate) mod processes;
pub(crate) mod sessions;
pub(crate) mod skills;
pub(crate) mod tools_core;
pub(crate) mod user_input;
