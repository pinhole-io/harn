//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

mod command;
mod completion;
mod execution;
mod gate;
mod hub;
mod limits;
mod model;
mod plugin;
mod session;
mod stream;

pub(crate) use completion::{Completer, CompleterError, ModelReply, PromptBlocks, TokenCounts};
pub(crate) use gate::{ToolBus, registry_from};
#[cfg(test)]
pub(super) use hub::write_slot;
pub(crate) use hub::{ModelSlots, TurnHub, read_slot};
pub(crate) use model::SuperGlueCompleter;
#[cfg(test)]
pub(super) use plugin::TurnMessage;
pub(crate) use plugin::{
    MAX_PLUGINS, PluginContext, PluginRouter, SessionHandle, TurnPlugin, catalog_with,
    valid_plugin_id,
};
pub use plugin::{PluginReport, PluginStatus, plugin_report};
pub(crate) use stream::{InputPiece, PieceLane, StreamPiece, ToolPiece};

#[cfg(test)]
mod tests;
