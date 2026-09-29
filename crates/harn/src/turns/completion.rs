use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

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

/// Streams one reply. Tests supply a fake. Production uses SuperGlue.
pub(crate) trait Completer: Send + Sync {
    /// Push pieces on `lane`, then return the full reply.
    ///
    /// An empty `tools` registry uses a completion with no tool round.
    /// `usage` is the latest call, not a sum across tool rounds.
    fn complete<'a>(
        &'a self,
        prompt: &'a PromptBlocks,
        messages: &'a [TurnMessage],
        tools: &'a superglue::tools::ToolRegistry,
        cancel: CancellationToken,
        lane: Arc<PieceLane>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>>;
}
