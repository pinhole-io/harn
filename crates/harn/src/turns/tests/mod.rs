use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harn_protocol::v1::{self, AgentEventEnvelope};
use harn_protocol::{
    FrameDecoder, answer_text_command, cancel_command, decode_message, set_model_command,
    set_thinking_command, submit_command, unattended_submit_command,
};
use tokio::sync::{Mutex, Notify, broadcast};

use super::limits::{
    DELTA_IDLE_MS, INVALID_MODEL, INVALID_THINKING, TURN_CANCELLED, TURN_IN_PROGRESS,
};
use super::plugin::{Hook, TurnError};
use super::*;
use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::server::log::{CommandOutcome, EventLog, LiveEvent};

mod skip_tests;
mod submit_astra_tests;
mod tool_tests;
mod turn_tests;

mod hub_label;
mod types;

use hub_label::{ack_of, hub, hub_with_input, hub_with_options, script, turn_labels, wait_kind};
use types::{
    AgentsToolPlugin, ChooserProbe, FailPlugin, LaneProbe, LookupWorkflowPlugin,
    MigrateWorkflowPlugin, Probe, Suffix, WorkspaceToolsPlugin,
};

struct FailChooser {
    hub: std::sync::Mutex<std::sync::Weak<TurnHub>>,
    lane: Mutex<Option<String>>,
}

impl Completer for FailChooser {
    fn complete<'a>(
        &'a self,
        _request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        Box::pin(async move {
            let hub = self.hub.lock().ok().and_then(|slot| slot.upgrade());
            if let Some(hub) = hub
                && let Some(state) = hub.run_state.lock().await.as_ref()
            {
                *self.lane.lock().await = Some(state.lane.clone());
            }
            Ok(ModelReply {
                text: "still running".to_string(),
                usage: None,
            })
        })
    }

    fn choose<'a>(
        &'a self,
        _request: ChooseRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ChooserPick, CompleterError>> + Send + 'a>> {
        Box::pin(async { Err(CompleterError::Failed("chooser down".to_string())) })
    }
}

struct Script {
    chunks: Vec<String>,
    calls: Arc<AtomicUsize>,
    system: Arc<Mutex<String>>,
    thinking: Arc<Mutex<Vec<String>>>,
}

fn chooser_messages(request: &CompletionRequest<'_>) -> bool {
    request
        .messages
        .iter()
        .any(|message| super::is_chooser_prompt(&message.text))
}

const CHOOSER_FALLBACK: &str = r#"{"workflow_id":"chat"}"#;

impl Completer for Script {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let thinking_level = request.thinking.to_string();
        let CompletionRequest { prompt, lane, .. } = request;
        let chunks = self.chunks.clone();
        let calls = Arc::clone(&self.calls);
        let system = Arc::clone(&self.system);
        let thinking = Arc::clone(&self.thinking);
        let system_prompt = prompt.joined();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            {
                let mut slot = system.lock().await;
                *slot = system_prompt;
            }
            thinking.lock().await.push(thinking_level);
            let mut full = String::new();
            for chunk in chunks {
                full.push_str(&chunk);
                lane.push(StreamPiece::Text(chunk));
            }
            Ok(ModelReply {
                text: full,
                usage: None,
            })
        })
    }
}

/// Pushes a short reply, then pauses so the idle flush can publish it.
struct PauseAfterText;

impl Completer for PauseAfterText {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { lane, .. } = request;
        Box::pin(async move {
            lane.push(StreamPiece::Text("hi".to_string()));
            tokio::time::sleep(std::time::Duration::from_millis(
                DELTA_IDLE_MS.saturating_mul(4),
            ))
            .await;
            Ok(ModelReply {
                text: "hi".to_string(),
                usage: None,
            })
        })
    }
}

struct Gate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Completer for Gate {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: CHOOSER_FALLBACK.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { cancel, lane, .. } = request;
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            entered.notify_one();
            tokio::select! {
                () = cancel.cancelled() => Err(CompleterError::Cancelled),
                () = release.notified() => {
                    lane.push(StreamPiece::Text("ok".to_string()));
                    Ok(ModelReply {
                        text: "ok".to_string(),
                        usage: None,
                    })
                }
            }
        })
    }
}

struct Ping;

#[async_trait::async_trait]
impl superglue::tools::Tool for Ping {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new("ping", serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::json!({"ok": true}))
    }
}

struct PingPlugin;

impl TurnPlugin for PingPlugin {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("ping")
    }

    fn tools(&self) -> Vec<Arc<dyn superglue::tools::Tool>> {
        vec![Arc::new(Ping)]
    }
}

struct Steps;

impl Completer for Steps {
    fn complete<'a>(
        &'a self,
        request: CompletionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelReply, CompleterError>> + Send + 'a>> {
        if chooser_messages(&request) {
            return Box::pin(async {
                Ok(ModelReply {
                    text: r#"{"workflow_id":"chat","lane":"tool_loop"}"#.to_string(),
                    usage: None,
                })
            });
        }
        let CompletionRequest { tools, lane, .. } = request;
        Box::pin(async move {
            lane.push(StreamPiece::Reasoning("Think".to_string()));
            lane.push(StreamPiece::Text("I will look".to_string()));
            if let Err(err) = tools.invoke("ping", serde_json::json!({})).await {
                return Err(CompleterError::Failed(crate::fault::safe_error(&err)));
            }
            lane.push(StreamPiece::Reasoning("Next".to_string()));
            lane.push(StreamPiece::Text("Done".to_string()));
            Ok(ModelReply {
                text: "Done".to_string(),
                usage: None,
            })
        })
    }
}

struct AskInput;

struct ToolNameProbe {
    calls: Arc<AtomicUsize>,
    last_names: Arc<Mutex<Vec<String>>>,
    last_prompt: Arc<Mutex<String>>,
    chooser_reply: &'static str,
    reply: String,
}
