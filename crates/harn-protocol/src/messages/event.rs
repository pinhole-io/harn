use super::*;

/// Build a command that cancels the active turn.
pub fn cancel_command(command_id: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Cancel(v1::Cancel {})),
    }
}

/// Build a parent-scoped child cancellation command.
pub fn sub_agent_cancel_command(
    command_id: &str,
    agent_id: &str,
    source: &str,
    conversation_id: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: conversation_id.to_string(),
        command: Some(v1::ui_command::Command::SubAgentCancel(
            v1::SubAgentCancel {
                agent_id: agent_id.to_string(),
            },
        )),
    }
}

/// Build a parent-scoped child resume command.
pub fn sub_agent_resume_command(
    command_id: &str,
    agent_id: &str,
    prompt: &str,
    source: &str,
    conversation_id: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: conversation_id.to_string(),
        command: Some(v1::ui_command::Command::SubAgentResume(
            v1::SubAgentResume {
                agent_id: agent_id.to_string(),
                prompt: prompt.to_string(),
            },
        )),
    }
}

/// Build the stored user prompt for [`submit_command`].
pub fn user_prompt_event(text: &str, command_id: &str) -> AgentEvent {
    user_prompt_event_with_images(text, command_id, &[])
}

/// Build the stored user prompt with validated image attachments.
pub fn user_prompt_event_with_images(
    text: &str,
    command_id: &str,
    images: &[v1::ImageAttachment],
) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::UserPrompt(v1::UserPrompt {
            text: text.to_string(),
            command_id: command_id.to_string(),
            images: images.to_vec(),
        })),
    }
}

/// Build one live text chunk. The log does not store this event.
pub fn delta_event(text: &str, command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Delta(v1::Delta {
            text: text.to_string(),
            command_id: command_id.to_string(),
        })),
    }
}

/// Build one live reasoning chunk. The log does not store this event.
pub fn reasoning_event(text: &str, command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Reasoning(v1::Reasoning {
            text: text.to_string(),
            command_id: command_id.to_string(),
        })),
    }
}

/// Fields for one stored tool event.
///
/// `error` is a short reason. `arguments` is the JSON object the model passed.
/// `result` is the return value. It is empty on a call or a block.
pub struct ToolEventParts<'a> {
    pub command_id: &'a str,
    pub name: &'a str,
    pub phase: v1::ToolPhase,
    pub ok: bool,
    pub error: &'a str,
    pub arguments: &'a str,
    pub call_id: &'a str,
    pub result: &'a str,
    pub owner: &'a str,
}

/// Build a stored tool event.
pub fn tool_event(parts: ToolEventParts<'_>) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Tool(v1::ToolEvent {
            command_id: parts.command_id.to_string(),
            name: parts.name.to_string(),
            phase: parts.phase as i32,
            ok: parts.ok,
            error: parts.error.to_string(),
            arguments: parts.arguments.to_string(),
            call_id: parts.call_id.to_string(),
            result: parts.result.to_string(),
            owner: parts.owner.to_string(),
        })),
    }
}

/// Build a pending editor filesystem or terminal request.
pub fn client_request_event(request: v1::ClientRequest) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::ClientRequest(request)),
    }
}

/// Build the stored assistant reply. Usage fields stay absent.
pub fn assistant_event(text: &str, command_id: &str) -> AgentEvent {
    assistant_with_usage(text, command_id, None, None)
}

/// Build the stored assistant reply with the provider's latest token counts.
///
/// `prompt_tokens` is the prompt size of the latest model call.
/// `cached_tokens` is the cache hit count from that same call.
pub fn assistant_with_usage(
    text: &str,
    command_id: &str,
    prompt_tokens: Option<u32>,
    cached_tokens: Option<u32>,
) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Assistant(v1::Assistant {
            text: text.to_string(),
            command_id: command_id.to_string(),
            prompt_tokens,
            cached_tokens,
        })),
    }
}

/// Tell clients to reload the session snapshot.
pub fn session_changed_event(session_id: &str, reason: v1::SessionChangeReason) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::SessionChanged(v1::SessionChanged {
            session_id: session_id.to_string(),
            reason: reason as i32,
        })),
    }
}

/// Build a pending user-input event.
pub fn input_request_event(request: v1::InputRequest) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::InputRequest(request)),
    }
}

/// Build the event emitted when a prompt enters the pending queue.
pub fn prompt_queued_event(command_id: &str, mode: v1::PromptMode) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::PromptQueued(v1::PromptQueued {
            command_id: command_id.to_string(),
            mode: mode as i32,
        })),
    }
}

/// Build the event emitted when a pending prompt starts.
pub fn prompt_started_event(command_id: &str, mode: v1::PromptMode) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::PromptStarted(v1::PromptStarted {
            command_id: command_id.to_string(),
            mode: mode as i32,
        })),
    }
}

/// Build the event emitted when a pending prompt is cancelled.
pub fn prompt_cancelled_event(command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::PromptCancelled(
            v1::PromptCancelled {
                command_id: command_id.to_string(),
            },
        )),
    }
}

/// Build a bounded background-agent status update.
pub fn sub_agent_update_event(summary: v1::SubAgentSummary) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::SubAgentUpdate(v1::SubAgentUpdate {
            summary: Some(summary),
        })),
    }
}

pub(super) fn meta_map(meta: &[(&str, &str)]) -> HashMap<String, String> {
    meta.iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}
