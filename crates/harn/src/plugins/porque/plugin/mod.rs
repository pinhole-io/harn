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

mod setting;

#[cfg(test)]
pub(super) use setting::bounded_prompt;
pub(super) use setting::porque_session_id;
use setting::{
    embedding_model_setting, openai_model_setting, signal_request, text_setting, u64_setting,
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
