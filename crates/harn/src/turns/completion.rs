use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;

use tokio_util::sync::CancellationToken;

use super::plugin::TurnMessage;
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
}
