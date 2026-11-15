use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;

use tokio_util::sync::CancellationToken;

use super::control::{ChooserPick, WorkflowRegistry, chooser_prompt, parse_chooser_reply};
use super::plugin::{TurnMessage, TurnRole};
use super::stream::PieceLane;

pub(crate) use crate::prompting::PromptBlocks;

pub(crate) enum CompleterError {
    /// The cancel token fired.
    Cancelled,
    /// The provider key is missing. The string names the provider, not the key.
    Credentials(String),
    /// The provider or tool round failed. The string is the cause.
    Failed(String),
    /// [`plugin::Hook::BeforeTool`] rejected the call.
    Plugin(String),
}

pub(crate) struct TokenCounts {
    pub prompt_tokens: u32,
    pub cached_tokens: u32,
}

/// One finished model call.
pub(crate) struct ModelReply {
    pub text: String,
    pub usage: Option<TokenCounts>,
}

/// Inputs for one provider completion.
pub(crate) struct CompletionRequest<'a> {
    pub(crate) prompt: &'a PromptBlocks,
    pub(crate) messages: &'a [TurnMessage],
    pub(crate) tools: &'a superglue::tools::ToolRegistry,
    pub(crate) model: &'a str,
    pub(crate) thinking: &'a str,
    pub(crate) max_tool_rounds: u32,
    pub(crate) cancel: CancellationToken,
    pub(crate) lane: Arc<PieceLane>,
    pub(crate) steering: Arc<Mutex<VecDeque<TurnMessage>>>,
    /// One tool-free model call after the tool-round cap.
    pub(crate) answer_after_tool_cap: bool,
}

/// Inputs for one control-path choice.
pub(crate) struct ChooseRequest<'a> {
    /// User text for this turn.
    pub(crate) request: &'a str,
    /// Workflows the chooser may name.
    pub(crate) workflows: &'a WorkflowRegistry,
    /// Driver id and chooser line pairs the spec allows.
    pub(crate) lanes: &'a [(&'static str, &'static str)],
    /// Stops the call when the turn is cancelled.
    pub(crate) cancel: CancellationToken,
}

/// Streams one reply. Tests supply a fake. Production uses SuperGlue.
pub(crate) trait Completer: Send + Sync {
    /// Push pieces on `lane`, then return the full reply.
    ///
    /// An empty `tools` registry uses a completion with no tool round.
    /// `usage` is the latest call, not a sum across tool rounds.
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>>;

    /// Pick a workflow and a lane.
    ///
    /// The default sends the JSON chooser prompt through [`Self::complete`].
    /// Production overrides this and calls System One.
    fn choose<'a>(
        &'a self,
        request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let prompt_text = chooser_prompt(request.workflows, request.request, request.lanes);
            let messages = [TurnMessage {
                role: TurnRole::User,
                text: prompt_text,
                images: Vec::new(),
            }];
            let empty = superglue::tools::ToolRegistry::new();
            let lane = Arc::new(PieceLane::new());
            let prompt = PromptBlocks::cached_only(
                "You route Harn turns. Reply with the JSON object only. No prose.",
            );
            let thinking = "none";
            let steering = Arc::new(Mutex::new(VecDeque::new()));
            let reply = self
                .complete(CompletionRequest {
                    prompt: &prompt,
                    messages: &messages,
                    tools: &empty,
                    model: super::control::TRIAGE_MODEL,
                    thinking,
                    max_tool_rounds: 0,
                    cancel: request.cancel,
                    lane,
                    steering,
                    answer_after_tool_cap: false,
                })
                .await?;
            Ok(parse_chooser_reply(&reply.text))
        })
    }
}
