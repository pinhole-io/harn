use super::*;

pub(super) fn u64_setting(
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

pub(super) fn text_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
    key: &str,
) -> Result<String, &'static str> {
    match settings.get(key).map(|setting| &setting.value) {
        Some(crate::turns::PluginSettingValue::Text(value)) => Ok(value.clone()),
        _ => Err("porque text setting is invalid"),
    }
}

pub(super) fn openai_model_setting(
    settings: &std::collections::BTreeMap<String, crate::turns::ResolvedPluginSetting>,
) -> Result<String, &'static str> {
    let value = text_setting(settings, "openai_model")?;
    Ok(value
        .strip_prefix("openai:")
        .unwrap_or(value.as_str())
        .to_string())
}

pub(super) fn embedding_model_setting(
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

pub(super) fn signal_request(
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

pub(super) fn command_kind(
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

pub(in super::super) fn porque_session_id(harn_conversation_id: &str) -> Uuid {
    Uuid::new_v5(&HARN_PORQUE_NAMESPACE, harn_conversation_id.as_bytes())
}

pub(in super::super) fn bounded_prompt(input: &str, max_bytes: usize) -> String {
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
