//! One in-flight model turn.
//!
//! Lock `inner` before `log`. Do not hold either lock across the model call.

mod agent;
mod approval;
mod client_broker;
mod command;
mod completion;
pub(crate) mod control;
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

pub(crate) use agent::{
    AgentSpec, ChildAgent, CoordinationSource, DoneCheck, RoundBudget, ToolPolicy, ToolSet,
};
pub(crate) use approval::{ApprovalPolicy, PolicyDecision, Rule};
pub(crate) use client_broker::{ClientBroker, ClientSession};
pub(crate) use completion::{
    ChooseRequest, Completer, CompleterError, CompletionRequest, ModelReply, PromptBlocks,
    TokenCounts,
};
pub(crate) use control::{Budget, LoopLane, TurnDriver};
#[cfg(test)]
pub(crate) use control::{ChooserPick, WorkflowRegistry, catalog, is_chooser_prompt, triage};
#[allow(unused_imports)]
pub(crate) use control::{TaskType, WorkflowSpec, registry_from_plugins};
#[cfg(test)]
pub(crate) use gate::with_tool_parent;
pub(crate) use gate::{ToolBus, ToolParent, ToolSelection, registry_from_selected, tool_parent};
#[cfg(test)]
pub(super) use gate::{registry_from, registry_from_excluding};
#[cfg(test)]
pub(super) use hub::write_slot;
pub(crate) use hub::{Finished, Job, TurnStop};
pub(crate) use hub::{ModelSlots, TurnHub, TurnHubConfig, read_slot};
pub(crate) use limits::{
    CODE_GRAPH_FAILED, ContextWindows, ModelBudget, PLAN_GRAPH_FAILED, TURN_CANCELLED, model_budget,
};
pub(crate) use manager::{
    ClientOffer, ConversationManager, ConversationManagerConfig, ConversationManagerError,
    valid_conversation_id,
};
pub(crate) use model::{SuperGlueCompleter, provider_credentials};
#[cfg(feature = "keel")]
pub(crate) use plugin::ChildReturnNotice;
pub(crate) use plugin::{
    ApprovalResourceProjector, AuditResultProjector, Hook, InteractionEvent, MAX_PLUGINS,
    PluginContext, PluginRegistry, PluginRouter, PluginSpec, PluginTool, RuntimePluginContext,
    RuntimeToolState, SessionHandle, StartedRuntime, ToolNotice, ToolPoint, ToolRequest, TurnDone,
    TurnError, TurnMessage, TurnPlugin, TurnPrep, TurnRole, catalog_with,
    start_plugins_for_runtime, valid_plugin_id,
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
