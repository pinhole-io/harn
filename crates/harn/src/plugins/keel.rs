//! Harn host for the Keel SDK. The plugin maps turn hooks onto `Verifier`.

use std::path::PathBuf;
use std::sync::Arc;

use keel::{
    AgentId, ChildReturn, Keel, ProposedCall, ReasonCode, SessionId, ToolResult, TurnClose,
    VerificationId, Verifier,
};

use crate::turns::{
    ChildReturnNotice, Hook, PluginSpec, RuntimePluginContext, StartedRuntime, ToolNotice,
    ToolPoint, ToolRequest, TurnDone, TurnError, TurnPlugin,
};

pub(crate) const ID: &str = "keel";

const REJECTED_TOOL: &str = "keel rejected the tool";
const REJECTED_RETURN: &str = "keel rejected the subagent return";
const UNAVAILABLE: &str = "keel is unavailable";
const NOT_CONFIGURED: &str = "keel is not configured";

enum State {
    Ready(Arc<dyn Verifier>),
    Idle,
    Broken,
}

/// In-process Keel. Tests pass a fake `Verifier`. Production builds `Keel`.
pub(crate) struct KeelPlugin {
    state: State,
    parent_id: String,
}

impl KeelPlugin {
    /// Open the store when `KEEL_DB` is set. A missing variable leaves the plugin idle.
    pub(crate) fn from_environment() -> Self {
        let Some(db) = std::env::var_os("KEEL_DB") else {
            tracing::info!("keel idle");
            return Self {
                state: State::Idle,
                parent_id: String::new(),
            };
        };
        let Some(policy) = std::env::var_os("KEEL_POLICY") else {
            tracing::warn!("keel is not configured");
            return Self {
                state: State::Broken,
                parent_id: String::new(),
            };
        };
        match open_keel(PathBuf::from(db), PathBuf::from(policy)) {
            Ok(keel) => {
                tracing::info!("keel store open");
                Self {
                    state: State::Ready(Arc::new(keel)),
                    parent_id: String::new(),
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "keel store failed");
                Self {
                    state: State::Broken,
                    parent_id: String::new(),
                }
            }
        }
    }

    /// Test constructor. The verifier is already built.
    #[cfg(test)]
    fn ready(verifier: Arc<dyn Verifier>) -> Self {
        Self {
            state: State::Ready(verifier),
            parent_id: "sess".to_string(),
        }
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
                    note(
                        "tool_result",
                        after_tool(verifier.as_ref(), &self.parent_id, notice).await,
                    )
                }
                Hook::AfterModel(done) => {
                    before_finish(verifier.as_ref(), &self.parent_id, done).await
                }
                Hook::BeforeSubagentReturn(child) => {
                    note("subagent", before_return(verifier.as_ref(), child).await)
                }
                Hook::BeforeModel(_) => Ok(()),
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

async fn after_tool(
    verifier: &dyn Verifier,
    parent: &str,
    notice: &ToolNotice<'_>,
) -> Result<(), TurnError> {
    if notice.point != ToolPoint::Result {
        return Ok(());
    }
    let (session_id, agent_id) = ids(parent)?;
    let body = notice.result.cloned().unwrap_or(serde_json::Value::Null);
    verifier
        .after_tool(ToolResult {
            tool: notice.name.to_string(),
            ok: notice.ok,
            body,
            session_id,
            agent_id,
        })
        .await
        .map_err(|_| TurnError {
            message: UNAVAILABLE,
        })?;
    Ok(())
}

async fn before_finish(
    verifier: &dyn Verifier,
    parent: &str,
    done: &mut TurnDone,
) -> Result<(), TurnError> {
    let (session_id, agent_id) = match ids(parent) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::info!(hook = "reply", error = err.message, "keel blocked");
            return Err(err);
        }
    };
    let decision = match verifier
        .before_finish(TurnClose {
            session_id,
            agent_id,
            assistant_text: done.assistant_text.clone(),
        })
        .await
    {
        Ok(decision) => decision,
        Err(_) => {
            tracing::info!(hook = "reply", error = UNAVAILABLE, "keel blocked");
            return Err(TurnError {
                message: UNAVAILABLE,
            });
        }
    };
    if decision.allowed {
        if let Some(rendered) = decision.rendered_text.filter(|text| !text.is_empty()) {
            done.assistant_text = rendered;
        }
        tracing::info!(hook = "reply", "keel allowed");
        return Ok(());
    }
    for item in &decision.feedback {
        done.assistant_text.push_str("\n\n");
        done.assistant_text.push_str(&reason_name(item.reason_code));
        done.assistant_text.push_str(": ");
        done.assistant_text.push_str(&item.detail);
    }
    tracing::info!(hook = "reply", "keel unverified");
    Ok(())
}

fn reason_name(code: ReasonCode) -> String {
    match serde_json::to_value(code) {
        Ok(value) => match value.as_str() {
            Some(name) => name.to_string(),
            None => "unverified".to_string(),
        },
        Err(_) => "unverified".to_string(),
    }
}

async fn before_return(
    verifier: &dyn Verifier,
    child: &ChildReturnNotice<'_>,
) -> Result<(), TurnError> {
    let (session_id, parent_agent_id) = ids(child.parent_id)?;
    let child_agent_id = AgentId::new("child").map_err(|_| TurnError {
        message: REJECTED_RETURN,
    })?;
    let receipt_id = receipt_token(child.child_text).and_then(|id| VerificationId::new(id).ok());
    let decision = verifier
        .before_subagent_return(ChildReturn {
            session_id,
            parent_agent_id,
            child_agent_id,
            receipt_id,
            notes: Some(child.child_text.to_string()),
        })
        .await
        .map_err(|_| TurnError {
            message: UNAVAILABLE,
        })?;
    if decision.allowed {
        Ok(())
    } else {
        Err(TurnError {
            message: REJECTED_RETURN,
        })
    }
}

fn note(hook: &'static str, result: Result<(), TurnError>) -> Result<(), TurnError> {
    match &result {
        Ok(()) => tracing::info!(hook, "keel allowed"),
        Err(err) => tracing::info!(hook, error = err.message, "keel blocked"),
    }
    result
}

fn ids(parent: &str) -> Result<(SessionId, AgentId), TurnError> {
    let session_id = SessionId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    let agent_id = AgentId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    Ok((session_id, agent_id))
}

fn receipt_token(text: &str) -> Option<String> {
    let marker = "keel-receipt:";
    let start = text.find(marker)? + marker.len();
    let id: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':'))
        .collect();
    if id.is_empty() { None } else { Some(id) }
}

fn open_keel(db: PathBuf, policy_path: PathBuf) -> Result<Keel, String> {
    let bytes = std::fs::read(policy_path).map_err(|err| err.to_string())?;
    let raw = std::env::var("KEEL_VERIFYING_KEY")
        .map_err(|_| "KEEL_VERIFYING_KEY is required".to_string())?;
    keel::open_sqlite(&db, &bytes, &raw).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use keel::{
        CallDecision, ChildReturn, EvidenceHit, EvidenceQuery, FinishDecision, KeelError,
        ProposedCall, RawSource, Receipt, ReturnDecision, StoredSource, ToolResult, TurnClose,
        VerificationId, Verifier,
    };

    use super::KeelPlugin;
    use crate::turns::{Hook, TurnDone, TurnPlugin};

    struct Gate {
        down: bool,
    }

    #[async_trait]
    impl Verifier for Gate {
        async fn register_source(&self, _raw: RawSource) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn submit_draft(&self, _draft: keel::Draft) -> Result<Receipt, KeelError> {
            Err(KeelError::Signature)
        }
        async fn get_receipt(&self, _id: &VerificationId) -> Result<Option<Receipt>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn find_evidence(
            &self,
            _query: &EvidenceQuery,
        ) -> Result<Vec<EvidenceHit>, KeelError> {
            Err(KeelError::Signature)
        }
        async fn after_tool(&self, _result: ToolResult) -> Result<StoredSource, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_tool(&self, _call: ProposedCall) -> Result<CallDecision, KeelError> {
            Err(KeelError::Signature)
        }
        async fn before_finish(&self, _turn: TurnClose) -> Result<FinishDecision, KeelError> {
            if self.down {
                return Err(KeelError::Signature);
            }
            Ok(FinishDecision {
                allowed: false,
                reason: None,
                rendered_text: None,
                feedback: vec![keel::Feedback {
                    claim_id: None,
                    reason_code: keel::ReasonCode::RawQuantity,
                    detail: "The count is 17.".to_string(),
                    missing: Vec::new(),
                }],
            })
        }
        async fn before_subagent_return(
            &self,
            _child: ChildReturn,
        ) -> Result<ReturnDecision, KeelError> {
            Ok(ReturnDecision {
                allowed: false,
                reason: None,
                notes_source: None,
            })
        }
    }

    #[tokio::test]
    async fn an_unverified_reply_names_the_failed_sentence() {
        let plugin = KeelPlugin::ready(Arc::new(Gate { down: false }));
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "The sky is clear. The count is 17.".to_string(),
        };
        match plugin.on(Hook::AfterModel(&mut done)).await {
            Ok(()) => {}
            Err(err) => panic!("reply was dropped: {}", err.message),
        }
        assert!(
            done.assistant_text
                .starts_with("The sky is clear. The count is 17.")
        );
        assert!(
            done.assistant_text
                .contains("raw_quantity: The count is 17.")
        );
        assert!(!done.assistant_text.contains("Not verified."));
        assert!(!done.assistant_text.contains("raw_quantity: The sky"));
    }

    #[tokio::test]
    async fn a_store_error_blocks_the_reply() {
        let plugin = KeelPlugin::ready(Arc::new(Gate { down: true }));
        let mut done = TurnDone {
            user_text: "hi".to_string(),
            assistant_text: "unverified".to_string(),
        };
        let err = match plugin.on(Hook::AfterModel(&mut done)).await {
            Err(err) => err,
            Ok(()) => panic!("store error was ignored"),
        };
        assert_eq!(err.message, "keel is unavailable");
        assert_eq!(done.assistant_text, "unverified");
    }
}
