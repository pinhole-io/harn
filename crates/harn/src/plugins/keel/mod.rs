//! Harn host for the Keel SDK. The plugin maps turn hooks onto `Verifier`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use keel::{
    AgentId, ChildReturn, ChoiceCall, DecideError, Decider, Keel, PinnedContext, ProposedCall,
    ReasonCode, SessionId, SourceId, ToolResult, TurnClose, VerificationId, Verifier,
};
use tokio_util::sync::CancellationToken;

use crate::turns::{
    ChildReturnNotice, Completer, CompleterError, CompletionRequest, Hook, PieceLane, PluginSpec,
    PromptBlocks, RuntimePluginContext, StartedRuntime, ToolNotice, ToolPoint, ToolRequest,
    TurnDone, TurnError, TurnMessage, TurnPlugin, TurnRole,
};

mod receipt;

use receipt::{after_tool, before_finish, before_return, ids, note, open_keel, open_keel_with};

pub(crate) const ID: &str = "keel";

const MAX_TURN_SOURCES: usize = 128;
const MAX_CHILD_RECEIPTS: usize = 256;
const REJECTED_TOOL: &str = "keel rejected the tool";
const UNAVAILABLE: &str = "keel is unavailable";
const NOT_CONFIGURED: &str = "keel is not configured";

type ChildReceipts = Arc<Mutex<Vec<(String, VerificationId)>>>;

enum State {
    Ready(Arc<dyn Verifier>),
    Idle,
    Broken,
}

/// In-process Keel. Tests pass a fake `Verifier`. Production builds `Keel`.
pub(crate) struct KeelPlugin {
    state: State,
    parent_id: String,
    sources: Mutex<Vec<SourceId>>,
    receipts: ChildReceipts,
    agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
}

/// Closed-option decider on top of the Harn completer.
struct SuperGlueDecider {
    completer: Arc<dyn Completer>,
    model: String,
}

#[async_trait]
impl Decider for SuperGlueDecider {
    async fn choose(&self, call: &ChoiceCall) -> Result<keel::ChoiceAnswer, DecideError> {
        let prompt = PromptBlocks::cached_only(
            "Pick one option. Reply with JSON only: {\"option_id\":\"...\"}.",
        );
        let options = call
            .options
            .iter()
            .map(|option| format!("- {}: {}", option.id, option.label))
            .collect::<Vec<_>>()
            .join("\n");
        let user = format!("{}\n\nOptions:\n{options}\n\n{}", call.prompt, call.data);
        let messages = [TurnMessage {
            role: TurnRole::User,
            text: user,
            images: Vec::new(),
        }];
        let tools = superglue::tools::ToolRegistry::new();
        let lane = Arc::new(PieceLane::new());
        let steering = Arc::new(tokio::sync::Mutex::new(VecDeque::new()));
        let thinking = "none";
        let reply = self
            .completer
            .complete(CompletionRequest {
                prompt: &prompt,
                messages: &messages,
                tools: &tools,
                model: &self.model,
                thinking,
                max_tool_rounds: 0,
                cancel: CancellationToken::new(),
                lane,
                steering,
                answer_after_tool_cap: false,
            })
            .await
            .map_err(|_err: CompleterError| DecideError::Failed)?;
        let option_id = option_id(&reply.text).ok_or(DecideError::Failed)?;
        if !call.options.iter().any(|option| option.id == option_id) {
            return Err(DecideError::UnknownOption);
        }
        Ok(keel::ChoiceAnswer {
            option_id,
            confidence: 0.9,
            model_id: self.model.clone(),
            reasons: Vec::new(),
        })
    }
}

fn option_id(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let id = value.get("option_id")?.as_str()?;
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

impl KeelPlugin {
    /// Metadata catalog instance. It does not open the store.
    pub(crate) fn idle() -> Self {
        Self {
            state: State::Idle,
            parent_id: String::new(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    /// Open the store when `KEEL_DB` is set. A missing variable leaves the plugin idle.
    ///
    /// `KEEL_MODEL` unset or `scripted` uses the scripted decider.
    /// Any other model uses `completer`.
    pub(crate) fn from_environment_with(
        completer: Arc<dyn Completer>,
        agents: Option<Arc<crate::plugins::agents::AgentCoordinator>>,
    ) -> Self {
        let mut plugin = Self::open(completer);
        plugin.agents = agents;
        plugin
    }

    fn open(completer: Arc<dyn Completer>) -> Self {
        let Some(db) = std::env::var_os("KEEL_DB") else {
            tracing::info!("keel idle");
            return Self::idle();
        };
        let Some(policy) = std::env::var_os("KEEL_POLICY") else {
            tracing::warn!("keel is not configured");
            return Self::broken();
        };
        let model = std::env::var("KEEL_MODEL").unwrap_or_default();
        let model = if model.is_empty() {
            "scripted".to_string()
        } else {
            model
        };
        let opened = if model == "scripted" {
            open_keel(PathBuf::from(db), PathBuf::from(policy))
        } else {
            open_keel_with(
                PathBuf::from(db),
                PathBuf::from(policy),
                Arc::new(SuperGlueDecider {
                    completer,
                    model: model.clone(),
                }),
                &model,
            )
        };
        match opened {
            Ok(keel) => {
                tracing::info!("keel store open");
                Self {
                    state: State::Ready(Arc::new(keel)),
                    parent_id: String::new(),
                    sources: Mutex::new(Vec::new()),
                    receipts: Arc::new(Mutex::new(Vec::new())),
                    agents: None,
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "keel store failed");
                Self::broken()
            }
        }
    }

    fn broken() -> Self {
        Self {
            state: State::Broken,
            parent_id: String::new(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    /// Test constructor. The verifier is already built.
    #[cfg(test)]
    fn ready(verifier: Arc<dyn Verifier>) -> Self {
        Self {
            state: State::Ready(verifier),
            parent_id: "sess".to_string(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::new(Mutex::new(Vec::new())),
            agents: None,
        }
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    fn bound(&self, parent_id: &str) -> Arc<Self> {
        let state = match &self.state {
            State::Ready(verifier) => State::Ready(Arc::clone(verifier)),
            State::Idle => State::Idle,
            State::Broken => State::Broken,
        };
        Arc::new(Self {
            state,
            parent_id: parent_id.to_string(),
            sources: Mutex::new(Vec::new()),
            receipts: Arc::clone(&self.receipts),
            agents: self.agents.clone(),
        })
    }
}

impl TurnPlugin for KeelPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::new(ID, "Ground drafts and actions before they leave the turn.")
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a RuntimePluginContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>,
    > {
        Box::pin(async move {
            match self.state {
                State::Ready(_) => {
                    tracing::info!("keel attached");
                    Ok(StartedRuntime::Replace(self.bound(&context.parent_id)))
                }
                State::Idle => Ok(StartedRuntime::Skip),
                State::Broken => Err(TurnError {
                    message: NOT_CONFIGURED,
                }),
            }
        })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), TurnError>> + Send + 'a>>
    {
        Box::pin(async move {
            let State::Ready(verifier) = &self.state else {
                return Err(TurnError {
                    message: NOT_CONFIGURED,
                });
            };
            match hook {
                Hook::BeforeTool(request) => note(
                    "tool",
                    before_tool(verifier.as_ref(), &self.parent_id, request).await,
                ),
                Hook::Tool(notice) => {
                    if notice.point != ToolPoint::Result {
                        return Ok(());
                    }
                    after_tool(
                        verifier.as_ref(),
                        &self.parent_id,
                        &self.sources,
                        &self.receipts,
                        self.agents.as_deref(),
                        notice,
                    )
                    .await
                }
                Hook::AfterModel(done) => {
                    before_finish(
                        verifier.as_ref(),
                        &self.parent_id,
                        &self.sources,
                        &self.receipts,
                        done,
                    )
                    .await
                }
                Hook::BeforeSubagentReturn(child) => {
                    before_return(verifier.as_ref(), &self.sources, &self.receipts, child).await
                }
                Hook::BeforeModel(_) | Hook::Interaction(_) => Ok(()),
            }
        })
    }
}

async fn before_tool(
    verifier: &dyn Verifier,
    parent: &str,
    request: &ToolRequest<'_>,
) -> Result<(), TurnError> {
    let (session_id, agent_id) = ids(parent)?;
    let draft = request
        .arguments
        .get("draft")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    let decision = verifier
        .before_tool(ProposedCall {
            tool: request.name.to_string(),
            arguments: request.arguments.clone(),
            session_id,
            agent_id,
            draft,
            pinned: PinnedContext::default(),
        })
        .await
        .map_err(|_| TurnError {
            message: UNAVAILABLE,
        })?;
    if decision.allowed {
        Ok(())
    } else {
        Err(TurnError {
            message: REJECTED_TOOL,
        })
    }
}

#[cfg(test)]
mod tests;
