use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use porque::AgentScope;
use porque::turn::{FeedbackHandler, TurnContextPacket, TurnEngine};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{
    Hook, PluginModelCapability, PluginSettingDefault, PluginSettingKind, PluginSettingSpec,
    PluginSpec, StartedRuntime, TurnError, TurnPlugin,
};

pub(crate) const ID: &str = "porque";

const MAX_PORQUE_PROMPT_BYTES: usize = 64 * 1024;
const EMBEDDER_OPTIONS: &[&str] = &["openai", "lexical"];
pub(crate) const SETTINGS: &[PluginSettingSpec] = &[
    PluginSettingSpec {
        key: "consolidation_enabled",
        label: "Consolidation",
        description: "Run background memory consolidation.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(false),
        environment: &["PORQUE_CONSOLIDATION_ENABLED"],
    },
    PluginSettingSpec {
        key: "graphiti_ingest_enabled",
        label: "Graphiti ingest",
        description: "Send distilled facts to Graphiti.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(true),
        environment: &["PORQUE_GRAPHITI_INGEST_ENABLED"],
    },
    PluginSettingSpec {
        key: "graphiti_max_facts",
        label: "Graphiti fact limit",
        description: "Maximum Graphiti facts added to one turn.",
        kind: PluginSettingKind::Integer { min: 1, max: 1000 },
        default: PluginSettingDefault::Integer(10),
        environment: &["PORQUE_GRAPHITI_MAX_FACTS"],
    },
    PluginSettingSpec {
        key: "graphiti_read_timeout_ms",
        label: "Graphiti read timeout",
        description: "Graphiti read timeout in milliseconds.",
        kind: PluginSettingKind::Integer {
            min: 100,
            max: 120_000,
        },
        default: PluginSettingDefault::Integer(5000),
        environment: &["PORQUE_GRAPHITI_TIMEOUT_MS"],
    },
    PluginSettingSpec {
        key: "graphiti_ingest_timeout_ms",
        label: "Graphiti ingest timeout",
        description: "Graphiti ingest timeout in milliseconds.",
        kind: PluginSettingKind::Integer {
            min: 100,
            max: 300_000,
        },
        default: PluginSettingDefault::Integer(15_000),
        environment: &["PORQUE_GRAPHITI_INGEST_TIMEOUT_MS"],
    },
    PluginSettingSpec {
        key: "openai_model",
        label: "Distillation model",
        description: "Model used to distill turns into memories.",
        kind: PluginSettingKind::Model {
            provider: None,
            capability: None,
        },
        default: PluginSettingDefault::Text("openai:gpt-4o-mini"),
        environment: &["PORQUE_OPENAI_MODEL", "OPENAI_MODEL"],
    },
    PluginSettingSpec {
        key: "embedding_model",
        label: "Embedding model",
        description: "Model used to embed memory and retrieval text.",
        kind: PluginSettingKind::Model {
            provider: Some("openai"),
            capability: Some(PluginModelCapability::Embedding),
        },
        default: PluginSettingDefault::Text("openai:text-embedding-3-small"),
        environment: &["PORQUE_EMBEDDING_MODEL"],
    },
    PluginSettingSpec {
        key: "embedder_kind",
        label: "Embedder",
        description: "Semantic or lexical memory retrieval.",
        kind: PluginSettingKind::Choice {
            options: EMBEDDER_OPTIONS,
        },
        default: PluginSettingDefault::Text("openai"),
        environment: &["PORQUE_EMBEDDER"],
    },
    PluginSettingSpec {
        key: "system_one_model",
        label: "System One model",
        description: "TypeSafe model used for structured judgments.",
        kind: PluginSettingKind::Model {
            provider: Some("typesafe"),
            capability: None,
        },
        default: PluginSettingDefault::Text("typesafe:jev-latest"),
        environment: &["PORQUE_SYSTEM_ONE_MODEL"],
    },
];
const SPEC: PluginSpec =
    PluginSpec::new(ID, "Store and recall memory for the agent.").with_settings(SETTINGS);
const HARN_PORQUE_NAMESPACE: Uuid = Uuid::from_bytes([
    0x09, 0xf9, 0xb6, 0xdf, 0x19, 0xa2, 0x52, 0x84, 0x8f, 0xea, 0x3d, 0x23, 0x80, 0xda, 0xe4, 0x97,
]);

pub(super) type PorqueFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, PorqueTurnsError>> + Send + 'a>>;

pub(super) struct PreparedTurn {
    pub(super) dynamic_prompt_md: String,
    pub(super) context: Arc<dyn Any + Send + Sync>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct PorqueTurnsError(pub(super) String);

impl From<porque::PorqueError> for PorqueTurnsError {
    fn from(error: porque::PorqueError) -> Self {
        Self(error.to_string())
    }
}

pub(super) trait PorqueTurns: Send + Sync {
    fn ensure_session<'a>(
        &'a self,
        session_id: Uuid,
        harn_conversation_id: &'a str,
    ) -> PorqueFuture<'a, ()>;

    fn prepare<'a>(&'a self, session_id: Uuid, input: &'a str) -> PorqueFuture<'a, PreparedTurn>;

    fn persist<'a>(
        &'a self,
        session_id: Uuid,
        input: &'a str,
        response: &'a str,
        prepared: &'a PreparedTurn,
    ) -> PorqueFuture<'a, Uuid>;

    fn record_signal<'a>(
        &'a self,
        session_id: Uuid,
        turn_id: Option<Uuid>,
        event: &'a crate::turns::InteractionEvent,
    ) -> PorqueFuture<'a, ()>;
}

struct LivePorqueTurns {
    engine: Arc<TurnEngine>,
    feedback: Arc<FeedbackHandler>,
}

impl PorqueTurns for LivePorqueTurns {
    fn ensure_session<'a>(
        &'a self,
        session_id: Uuid,
        harn_conversation_id: &'a str,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async move {
            self.engine
                .ensure_session(
                    &AgentScope::Owner,
                    session_id,
                    serde_json::json!({"harn_conversation_id": harn_conversation_id}),
                )
                .await?;
            Ok(())
        })
    }

    fn prepare<'a>(&'a self, session_id: Uuid, input: &'a str) -> PorqueFuture<'a, PreparedTurn> {
        Box::pin(async move {
            let context = self
                .engine
                .prepare_turn_context(
                    &AgentScope::Owner,
                    session_id,
                    input,
                    "text",
                    None,
                    &[],
                    &[],
                )
                .await?;
            Ok(PreparedTurn {
                dynamic_prompt_md: context.dynamic_prompt_md.clone(),
                context: Arc::new(context),
            })
        })
    }

    fn persist<'a>(
        &'a self,
        session_id: Uuid,
        input: &'a str,
        response: &'a str,
        prepared: &'a PreparedTurn,
    ) -> PorqueFuture<'a, Uuid> {
        Box::pin(async move {
            let context = prepared
                .context
                .downcast_ref::<TurnContextPacket>()
                .ok_or_else(|| PorqueTurnsError("invalid prepared turn".to_string()))?;
            let turn = self
                .engine
                .persist_external_turn(
                    &AgentScope::Owner,
                    session_id,
                    "harn",
                    input,
                    response,
                    "text",
                    context,
                )
                .await
                .map_err(PorqueTurnsError::from)?;
            Ok(turn.id)
        })
    }

    fn record_signal<'a>(
        &'a self,
        session_id: Uuid,
        turn_id: Option<Uuid>,
        event: &'a crate::turns::InteractionEvent,
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async move {
            self.engine
                .ensure_session(&AgentScope::Owner, session_id, serde_json::json!({}))
                .await?;
            let Some(request) = signal_request(session_id, turn_id, event) else {
                return Ok(());
            };
            self.feedback
                .record_signal(&AgentScope::Owner, request)
                .await
                .map(|_| ())
                .map_err(|error| PorqueTurnsError(error.to_string()))
        })
    }
}

#[derive(Default)]
struct RuntimeState {
    session_ready: bool,
    pending: Option<PreparedTurn>,
    last_turn_id: Option<Uuid>,
}

struct PrimedPrepare {
    user_text: String,
    task: JoinHandle<Result<PreparedTurn, PorqueTurnsError>>,
}

struct PorqueRuntime {
    harn_conversation_id: String,
    session_id: Uuid,
    state: Arc<Mutex<RuntimeState>>,
    prepare: std::sync::Mutex<Option<PrimedPrepare>>,
}

/// Harn adapter for Porque retrieval and turn persistence.
pub(crate) struct Porque {
    turns: Option<Arc<dyn PorqueTurns>>,
    runtime: Option<PorqueRuntime>,
}

impl Porque {
    pub(crate) fn new(state: Option<Arc<porque::AppState>>) -> Self {
        Self {
            turns: state.map(|state| {
                Arc::new(LivePorqueTurns {
                    feedback: Arc::clone(&state.feedback_handler),
                    engine: Arc::clone(&state.turn_engine),
                }) as Arc<dyn PorqueTurns>
            }),
            runtime: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_turns(turns: Arc<dyn PorqueTurns>) -> Self {
        Self {
            turns: Some(turns),
            runtime: None,
        }
    }

    fn for_conversation(&self, harn_conversation_id: &str) -> Self {
        Self {
            turns: self.turns.as_ref().map(Arc::clone),
            runtime: Some(PorqueRuntime {
                harn_conversation_id: harn_conversation_id.to_string(),
                session_id: porque_session_id(harn_conversation_id),
                state: Arc::new(Mutex::new(RuntimeState::default())),
                prepare: std::sync::Mutex::new(None),
            }),
        }
    }
}

pub(crate) fn external_agent_overrides(
    settings: &crate::turns::ResolvedPluginSettings,
) -> Result<porque::config::ExternalAgentOverrides, &'static str> {
    let settings = settings.get(ID).ok_or("porque settings are missing")?;
    Ok(porque::config::ExternalAgentOverrides {
        consolidation_enabled: boolean_setting(settings, "consolidation_enabled")?,
        graphiti_ingest_enabled: boolean_setting(settings, "graphiti_ingest_enabled")?,
        graphiti_max_facts: usize_setting(settings, "graphiti_max_facts")?,
        graphiti_read_timeout_ms: u64_setting(settings, "graphiti_read_timeout_ms")?,
        graphiti_ingest_timeout_ms: u64_setting(settings, "graphiti_ingest_timeout_ms")?,
        openai_model: openai_model_setting(settings)?,
        embedding_model: embedding_model_setting(settings)?,
        embedder_kind: text_setting(settings, "embedder_kind")?,
        system_one_model: text_setting(settings, "system_one_model")?,
    })
}

fn boolean_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
    key: &str,
) -> Result<bool, &'static str> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(crate::turns::PluginSettingValue::Boolean(value)) => Ok(*value),
        _ => Err("porque boolean setting is invalid"),
    }
}

fn usize_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
    key: &str,
) -> Result<usize, &'static str> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(crate::turns::PluginSettingValue::Integer(value)) => {
            usize::try_from(*value).map_err(|_| "porque integer setting is invalid")
        }
        _ => Err("porque integer setting is invalid"),
    }
}

fn u64_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
    key: &str,
) -> Result<u64, &'static str> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(crate::turns::PluginSettingValue::Integer(value)) => {
            u64::try_from(*value).map_err(|_| "porque integer setting is invalid")
        }
        _ => Err("porque integer setting is invalid"),
    }
}

fn text_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
    key: &str,
) -> Result<String, &'static str> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(crate::turns::PluginSettingValue::Text(value)) => Ok(value.clone()),
        _ => Err("porque text setting is invalid"),
    }
}

fn openai_model_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
) -> Result<String, &'static str> {
    let value = text_setting(settings, "openai_model")?;
    Ok(value
        .strip_prefix("openai:")
        .unwrap_or(value.as_str())
        .to_string())
}

fn embedding_model_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
) -> Result<String, &'static str> {
    let value = text_setting(settings, "embedding_model")?;
    if value.starts_with("openai:embedding:") {
        return Err("porque embedding model is invalid");
    }
    if value.starts_with("openai:") {
        return Ok(value);
    }
    if !value.contains(':') {
        return Ok(format!("openai:{value}"));
    }
    Err("porque embedding model is invalid")
}

impl TurnPlugin for Porque {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn for_runtime(&self, parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        self.turns
            .as_ref()
            .map(|_| Arc::new(self.for_conversation(parent_id)) as Arc<dyn TurnPlugin>)
    }

    fn start_runtime<'a>(
        &'a self,
        context: &'a crate::turns::RuntimePluginContext,
    ) -> Pin<Box<dyn Future<Output = Result<StartedRuntime, TurnError>> + Send + 'a>> {
        Box::pin(async move {
            if context.client.external_host {
                return Ok(StartedRuntime::Skip);
            }
            Ok(match self.for_runtime(&context.parent_id) {
                Some(plugin) => StartedRuntime::Replace(plugin),
                None => StartedRuntime::Keep,
            })
        })
    }

    fn prime_prompt(&self, user_text: &str) {
        let (Some(runtime), Some(turns)) = (&self.runtime, &self.turns) else {
            return;
        };
        if user_text.is_empty() {
            self.cancel_prompt();
            return;
        }
        let turns = Arc::clone(turns);
        let state = Arc::clone(&runtime.state);
        let session_id = runtime.session_id;
        let conversation_id = runtime.harn_conversation_id.clone();
        let input = user_text.to_string();
        let task = tokio::spawn(async move {
            let needs_session = {
                let guard = state.lock().await;
                !guard.session_ready
            };
            if needs_session {
                turns.ensure_session(session_id, &conversation_id).await?;
                state.lock().await.session_ready = true;
            }
            turns.prepare(session_id, &input).await
        });
        let mut slot = match runtime.prepare.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(previous) = slot.replace(PrimedPrepare {
            user_text: user_text.to_string(),
            task,
        }) {
            previous.task.abort();
        }
    }

    fn cancel_prompt(&self) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let mut slot = match runtime.prepare.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(primed) = slot.take() {
            primed.task.abort();
        }
    }

    fn contribute_prompt<'a>(
        &'a self,
        context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move {
            let Some(runtime) = &self.runtime else {
                return Ok(());
            };
            let Some(turns) = &self.turns else {
                return Ok(());
            };

            let primed = {
                let mut slot = match runtime.prepare.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                slot.take()
            };
            let prepared = match primed {
                Some(primed)
                    if !context.user_text.is_empty() && primed.user_text == context.user_text =>
                {
                    match primed.task.await {
                        Ok(Ok(prepared)) => prepared,
                        Ok(Err(error)) => {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque retrieval unavailable");
                            return Ok(());
                        }
                        Err(error) => {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque retrieval unavailable");
                            return Ok(());
                        }
                    }
                }
                other => {
                    if let Some(primed) = other {
                        primed.task.abort();
                    }
                    let needs_session = {
                        let mut state = runtime.state.lock().await;
                        state.pending = None;
                        !state.session_ready
                    };
                    if needs_session {
                        if let Err(error) = turns
                            .ensure_session(runtime.session_id, &runtime.harn_conversation_id)
                            .await
                        {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque session unavailable");
                            return Ok(());
                        }
                        runtime.state.lock().await.session_ready = true;
                    }
                    match turns.prepare(runtime.session_id, context.user_text).await {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque retrieval unavailable");
                            return Ok(());
                        }
                    }
                }
            };

            let prompt = bounded_prompt(
                &prepared.dynamic_prompt_md,
                slots.remaining_bytes().min(MAX_PORQUE_PROMPT_BYTES),
            );
            if let Err(error) = slots.add(PromptSlot::DynamicPlugin, &prompt) {
                tracing::warn!(plugin = ID, error, "porque prompt omitted");
                return Ok(());
            }
            runtime.state.lock().await.pending = Some(prepared);
            Ok(())
        })
    }

    fn on<'a>(
        &'a self,
        hook: Hook<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
        let Some(runtime) = &self.runtime else {
            return Box::pin(async { Ok(()) });
        };
        let Some(turns) = &self.turns else {
            return Box::pin(async { Ok(()) });
        };
        match hook {
            Hook::AfterModel(done) => {
                let turns = Arc::clone(turns);
                let state = Arc::clone(&runtime.state);
                let session_id = runtime.session_id;
                let user_text = done.user_text.clone();
                let assistant_text = done.assistant_text.clone();
                Box::pin(async move {
                    let Some(prepared) = state.lock().await.pending.take() else {
                        return Ok(());
                    };
                    match turns
                        .persist(session_id, &user_text, &assistant_text, &prepared)
                        .await
                    {
                        Ok(turn_id) => {
                            state.lock().await.last_turn_id = Some(turn_id);
                        }
                        Err(error) => {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque persistence unavailable");
                        }
                    }
                    Ok(())
                })
            }
            Hook::Interaction(event) => {
                let turns = Arc::clone(turns);
                let state = Arc::clone(&runtime.state);
                let session_id = runtime.session_id;
                let event = event.clone();
                Box::pin(async move {
                    let turn_id = state.lock().await.last_turn_id;
                    tokio::spawn(async move {
                        if let Err(error) = turns.record_signal(session_id, turn_id, &event).await {
                            let error = crate::fault::safe_error(&error);
                            tracing::warn!(plugin = ID, %error, "porque signal skipped");
                        }
                    });
                    Ok(())
                })
            }
            _ => Box::pin(async { Ok(()) }),
        }
    }
}

impl Drop for PorqueRuntime {
    fn drop(&mut self) {
        let primed = match self.prepare.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(primed) = primed {
            primed.task.abort();
        }
    }
}

fn signal_request(
    session_id: Uuid,
    turn_id: Option<Uuid>,
    event: &crate::turns::InteractionEvent,
) -> Option<porque::turn::RecordSignalRequest> {
    use crate::plugins::user_input::ApprovalScope;
    use crate::turns::InteractionEvent;
    use porque::turn::{CommandScope, InteractionSignalKind, RecordSignalRequest, SignalDetector};

    let kind = match event {
        InteractionEvent::ToolApproval {
            tool,
            resources,
            decision,
            scope,
        } => command_kind(
            tool,
            resources.first().cloned(),
            *decision,
            match scope {
                ApprovalScope::Once => CommandScope::Once,
                ApprovalScope::Session => CommandScope::Session,
                ApprovalScope::Project => CommandScope::Project,
            },
        ),
        InteractionEvent::PlanStepApproval {
            step_id,
            risk,
            decision,
        } => command_kind(
            "plan-step",
            Some(format!("{step_id}:{risk}")),
            *decision,
            CommandScope::Once,
        ),
        InteractionEvent::TurnCancelled { stage } => InteractionSignalKind::TurnCancelled {
            stage: Some(stage.clone()),
        },
        InteractionEvent::QuestionUnanswered { kind } => InteractionSignalKind::MessageIgnored {
            note: Some(kind.clone()),
        },
    };
    Some(RecordSignalRequest {
        session_id,
        turn_id,
        kind,
        detector: SignalDetector::Runtime,
        source: "harn".into(),
        target: "runtime".into(),
        confidence: 1.0,
        severity: 0.8,
        domain: None,
    })
}

fn command_kind(
    tool: &str,
    resource: Option<String>,
    decision: crate::plugins::user_input::ApprovalDecision,
    scope: porque::turn::CommandScope,
) -> porque::turn::InteractionSignalKind {
    use crate::plugins::user_input::ApprovalDecision;
    use porque::turn::InteractionSignalKind;
    match decision {
        ApprovalDecision::Allow => InteractionSignalKind::CommandApproved {
            tool: tool.to_string(),
            resource,
            scope,
        },
        ApprovalDecision::Deny => InteractionSignalKind::CommandDenied {
            tool: tool.to_string(),
            resource,
            scope,
            reason: None,
        },
    }
}

pub(super) fn porque_session_id(harn_conversation_id: &str) -> Uuid {
    Uuid::new_v5(&HARN_PORQUE_NAMESPACE, harn_conversation_id.as_bytes())
}

pub(super) fn bounded_prompt(input: &str, max_bytes: usize) -> String {
    let mut output = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        if ch == '\0' {
            continue;
        }
        if output.len().saturating_add(ch.len_utf8()) > max_bytes {
            break;
        }
        output.push(ch);
    }
    output
}
