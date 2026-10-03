use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use porque::turn::{TurnContextPacket, TurnEngine};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{Hook, TurnError, TurnPlugin};

pub(crate) const ID: &str = "porque";

const MAX_PORQUE_PROMPT_BYTES: usize = 64 * 1024;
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
    ) -> PorqueFuture<'a, ()>;
}

struct LivePorqueTurns {
    engine: Arc<TurnEngine>,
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
                .prepare_turn_context(session_id, input, "text", None, &[], &[])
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
    ) -> PorqueFuture<'a, ()> {
        Box::pin(async move {
            let context = prepared
                .context
                .downcast_ref::<TurnContextPacket>()
                .ok_or_else(|| PorqueTurnsError("invalid prepared turn".to_string()))?;
            self.engine
                .persist_external_turn(session_id, input, response, "text", context)
                .await?;
            Ok(())
        })
    }
}

#[derive(Default)]
struct RuntimeState {
    session_ready: bool,
    pending: Option<PreparedTurn>,
}

struct PorqueRuntime {
    harn_conversation_id: String,
    session_id: Uuid,
    state: Mutex<RuntimeState>,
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
                state: Mutex::new(RuntimeState::default()),
            }),
        }
    }
}

impl TurnPlugin for Porque {
    fn id(&self) -> &'static str {
        ID
    }

    fn for_runtime(&self, parent_id: &str) -> Option<Arc<dyn TurnPlugin>> {
        self.turns
            .as_ref()
            .map(|_| Arc::new(self.for_conversation(parent_id)) as Arc<dyn TurnPlugin>)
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

            let mut state = runtime.state.lock().await;
            state.pending = None;
            if !state.session_ready {
                if let Err(error) = turns
                    .ensure_session(runtime.session_id, &runtime.harn_conversation_id)
                    .await
                {
                    let error = crate::fault::safe_error(&error);
                    tracing::warn!(plugin = ID, %error, "porque session unavailable");
                    return Ok(());
                }
                state.session_ready = true;
            }
            drop(state);

            let prepared = match turns.prepare(runtime.session_id, context.user_text).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    let error = crate::fault::safe_error(&error);
                    tracing::warn!(plugin = ID, %error, "porque retrieval unavailable");
                    return Ok(());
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
        let (Some(runtime), Hook::AfterModel(done)) = (&self.runtime, hook) else {
            return Box::pin(async { Ok(()) });
        };
        let Some(turns) = &self.turns else {
            return Box::pin(async { Ok(()) });
        };

        Box::pin(async move {
            let Some(prepared) = runtime.state.lock().await.pending.take() else {
                return Ok(());
            };
            if let Err(error) = turns
                .persist(
                    runtime.session_id,
                    done.user_text,
                    done.assistant_text,
                    &prepared,
                )
                .await
            {
                let error = crate::fault::safe_error(&error);
                tracing::warn!(plugin = ID, %error, "porque persistence unavailable");
            }
            Ok(())
        })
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
