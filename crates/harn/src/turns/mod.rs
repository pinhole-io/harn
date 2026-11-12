//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

mod approval;
mod client_broker;
mod command;
mod completion;
mod control;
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
mod workspace;

pub(crate) use approval::{ApprovalPolicy, PolicyDecision, Rule};
pub(crate) use client_broker::{ClientBroker, ClientSession};
pub(crate) use completion::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply, PromptBlocks,
    TokenCounts,
};
#[cfg(test)]
pub(crate) use control::{ChooserPick, Lane, WorkflowRegistry, is_chooser_prompt, triage};
#[allow(unused_imports)]
pub(crate) use control::{LanePolicy, TaskType, WorkflowSpec, registry_from_plugins};
pub(crate) use gate::{ToolBus, ToolSelection, registry_from_selected};
#[cfg(test)]
pub(super) use gate::{registry_from, registry_from_excluding};
#[cfg(test)]
pub(super) use hub::write_slot;
pub(crate) use hub::{ModelSlots, TurnHub, TurnHubConfig, read_slot};
pub(crate) use limits::{ContextWindows, ModelBudget, model_budget};
pub(crate) use manager::{
    ClientOffer, ConversationManager, ConversationManagerConfig, ConversationManagerError,
    RuntimeProfile, valid_conversation_id,
};
pub(crate) use model::SuperGlueCompleter;
#[cfg(all(test, feature = "porque"))]
pub(crate) use plugin::TurnDone;
pub(crate) use plugin::{
    ApprovalResourceProjector, Hook, MAX_PLUGINS, PluginContext, PluginRegistry, PluginRouter,
    PluginTool, RuntimePluginContext, RuntimeToolState, SessionHandle, TurnError, TurnPlugin,
    catalog_with, start_plugins_for_runtime, valid_plugin_id,
};
pub use plugin::{PluginReport, PluginStatus, plugin_report};
#[cfg(any(test, feature = "porque", feature = "charlotte"))]
pub(crate) use settings::PluginSettingDefault;
#[cfg(feature = "porque")]
pub(crate) use settings::ResolvedPluginSettings;
pub(crate) use settings::is_embedding_model;
pub(crate) use settings::{
    PluginModelCapability, PluginSettingKind, PluginSettingSource, PluginSettingSpec,
    PluginSettingValue, PluginSettings, ResolvedPluginSetting,
};
pub(crate) use stream::{InputPiece, PieceLane, StreamPiece, ToolPiece};
pub(crate) use workspace::validate_workspace;

#[cfg(test)]
mod evals;
#[cfg(test)]
mod tests;
