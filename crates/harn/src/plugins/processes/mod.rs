//! Conversation-owned background process tools.
//!
//! Each runtime receives its own process registry. Commands run in a
//! fail-closed Bubblewrap sandbox and stop when the registry is dropped.

mod plugin;
mod registry;

pub(crate) use plugin::{ID, Processes};

#[cfg(test)]
mod tests;
