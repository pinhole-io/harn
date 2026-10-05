//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

mod approval;
mod command;
mod completion;
mod execution;
mod gate;
mod hub;
mod limits;
mod manager;
mod model;
mod plugin;
mod session;
mod settings;
mod stream;

pub(crate) use approval::{ApprovalPolicy, PolicyDecision, Rule};
pub(crate) use completion::{
    Completer, CompleterError, CompletionRequest, ModelReply, PromptBlocks, TokenCounts,
};
pub(crate) use gate::{ToolBus, ToolSelection, registry_from_selected};
#[cfg(test)]
pub(super) use gate::{registry_from, registry_from_excluding};
#[cfg(test)]
pub(super) use hub::write_slot;
pub(crate) use hub::{ModelSlots, TurnHub, TurnHubConfig, read_slot};
pub(crate) use limits::ModelBudget;
pub(crate) use manager::{
    ConversationManager, ConversationManagerConfig, ConversationManagerError, RuntimeProfile,
    valid_conversation_id,
};
pub(crate) use model::SuperGlueCompleter;
#[cfg(feature = "charlotte")]
pub(crate) use plugin::PluginTool;
#[cfg(all(test, feature = "porque"))]
pub(crate) use plugin::TurnDone;
pub(crate) use plugin::{
    Hook, MAX_PLUGINS, PluginContext, PluginRegistry, PluginRouter, RuntimePluginContext,
    RuntimeToolState, SessionHandle, TurnError, TurnPlugin, catalog_with,
    start_plugins_for_runtime, valid_plugin_id,
};
pub use plugin::{PluginReport, PluginStatus, plugin_report};
#[cfg(any(test, feature = "porque", feature = "charlotte"))]
pub(crate) use settings::PluginSettingDefault;
#[cfg(feature = "porque")]
pub(crate) use settings::ResolvedPluginSettings;
pub(crate) use settings::{
    PluginModelCapability, PluginSettingKind, PluginSettingSource, PluginSettingSpec,
    PluginSettingValue, PluginSettings, ResolvedPluginSetting,
};
pub(crate) use stream::{InputPiece, PieceLane, StreamPiece, ToolPiece};

#[cfg(test)]
mod tests;
