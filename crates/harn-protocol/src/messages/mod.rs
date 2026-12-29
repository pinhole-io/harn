//! Content types and small constructors for the wire messages.

use std::collections::HashMap;

use crate::v1::{self, AgentEvent, AgentEventEnvelope, UiCommand};

mod event;

use event::meta_map;
pub use event::{
    ToolEventParts, assistant_event, assistant_with_usage, cancel_command, client_request_event,
    delta_event, input_request_event, prompt_cancelled_event, prompt_queued_event,
    prompt_started_event, reasoning_event, session_changed_event, sub_agent_cancel_command,
    sub_agent_resume_command, sub_agent_update_event, tool_event, user_prompt_event,
    user_prompt_event_with_images,
};

/// HTTP body type for one protobuf message.
pub const PROTOBUF_CONTENT_TYPE: &str = "application/x-protobuf";

/// HTTP body type for the length-prefixed event stream.
pub const EVENT_STREAM_CONTENT_TYPE: &str = "application/x-harn-events";

/// Build a ready event.
pub fn server_ready(server_id: &str, version: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Ready(v1::ServerReady {
            server_id: server_id.to_string(),
            version: version.to_string(),
        })),
    }
}

/// Build a hello event.
pub fn hello_event(client_name: &str, client_version: &str, command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Hello(v1::HelloEvent {
            client_name: client_name.to_string(),
            client_version: client_version.to_string(),
            command_id: command_id.to_string(),
        })),
    }
}

/// Build a pong event.
pub fn pong_event(nonce: &str, command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Pong(v1::Pong {
            nonce: nonce.to_string(),
            command_id: command_id.to_string(),
        })),
    }
}

/// Build an error event.
pub fn error_event(message: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: message.to_string(),
            command_id: String::new(),
            code: v1::ErrorCode::Unspecified as i32,
        })),
    }
}

/// Wrap an event in an envelope.
///
/// `source` names who produced the event. The server uses `server` for
/// events it writes itself.
pub fn envelope(event_seq: u64, source: &str, event: AgentEvent) -> AgentEventEnvelope {
    AgentEventEnvelope {
        event_seq,
        source: source.to_string(),
        conversation_id: String::new(),
        event: Some(event),
    }
}

/// Wrap an event with its owning conversation.
pub fn conversation_envelope(
    event_seq: u64,
    source: &str,
    conversation_id: &str,
    event: AgentEvent,
) -> AgentEventEnvelope {
    AgentEventEnvelope {
        event_seq,
        source: source.to_string(),
        conversation_id: conversation_id.to_string(),
        event: Some(event),
    }
}

/// Build an error event for one command.
pub fn error_event_for_command(message: &str, command_id: &str) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::Error(v1::ErrorEvent {
            message: message.to_string(),
            command_id: command_id.to_string(),
            code: v1::ErrorCode::Unspecified as i32,
        })),
    }
}

/// Build a hello command.
pub fn hello_command(
    command_id: &str,
    client_name: &str,
    client_version: &str,
    source: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Hello(v1::ClientHello {
            client_name: client_name.to_string(),
            client_version: client_version.to_string(),
        })),
    }
}

/// Build a ping command.
pub fn ping_command(command_id: &str, nonce: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Ping(v1::Ping {
            nonce: nonce.to_string(),
        })),
    }
}

/// Build a command that appends one named event.
///
/// `meta` is copied onto the stored event. Duplicate keys keep one value.
pub fn send_command(
    command_id: &str,
    name: &str,
    source: &str,
    meta: &[(&str, &str)],
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Send(v1::SendEvent {
            name: name.to_string(),
            meta: meta_map(meta),
        })),
    }
}

/// Build the event recorded for [`send_command`].
pub fn user_event(name: &str, command_id: &str, meta: &HashMap<String, String>) -> AgentEvent {
    AgentEvent {
        event: Some(v1::agent_event::Event::User(v1::UserEvent {
            name: name.to_string(),
            command_id: command_id.to_string(),
            meta: meta.clone(),
        })),
    }
}

/// Build a command that starts one model turn.
pub fn submit_command(command_id: &str, text: &str, source: &str) -> UiCommand {
    submit_command_with_mode(command_id, text, source, false)
}

/// Build a command that expands a skill and starts one model turn.
pub fn invoke_skill_command(command_id: &str, id: &str, args: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::InvokeSkill(v1::InvokeSkill {
            id: id.to_string(),
            args: args.to_string(),
        })),
    }
}

/// Build a command that starts one unattended model turn.
pub fn unattended_submit_command(command_id: &str, text: &str, source: &str) -> UiCommand {
    submit_command_with_mode(command_id, text, source, true)
}

fn submit_command_with_mode(
    command_id: &str,
    text: &str,
    source: &str,
    unattended: bool,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Submit(v1::Submit {
            text: text.to_string(),
            unattended,
            images: Vec::new(),
        })),
    }
}

/// Build a command that selects the thinking level for the next turn.
pub fn set_thinking_command(command_id: &str, level: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::SetThinking(v1::SetThinking {
            level: level.to_string(),
        })),
    }
}

/// Build a command that selects the model for the next turn.
pub fn set_model_command(command_id: &str, model: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::SetModel(v1::SetModel {
            model: model.to_string(),
        })),
    }
}

/// Build a command that starts an empty session.
pub fn new_session_command(command_id: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::NewSession(v1::NewSession {})),
    }
}

/// Build a command that navigates to `entry_id`.
pub fn branch_command(command_id: &str, entry_id: &str, source: &str) -> UiCommand {
    branch_command_with_summary(command_id, entry_id, false, source)
}

/// Build a branch command with an optional abandoned-path summary.
pub fn branch_command_with_summary(
    command_id: &str,
    entry_id: &str,
    summarize: bool,
    source: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Branch(v1::Branch {
            entry_id: entry_id.to_string(),
            summarize,
        })),
    }
}

/// Build a command that copies a path into a new session file.
///
/// An empty `entry_id` uses the current leaf.
pub fn fork_command(command_id: &str, entry_id: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Fork(v1::Fork {
            entry_id: entry_id.to_string(),
        })),
    }
}

/// Build a command that summarizes older messages.
pub fn compact_command(command_id: &str, instructions: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::Compact(v1::Compact {
            instructions: instructions.to_string(),
        })),
    }
}

/// Build a text answer command.
pub fn answer_text_command(
    command_id: &str,
    request_id: &str,
    value: &str,
    source: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Text(value.to_string())),
            agent_id: String::new(),
        })),
    }
}

/// Build a boolean answer command.
pub fn answer_boolean_command(
    command_id: &str,
    request_id: &str,
    value: bool,
    source: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Boolean(value)),
            agent_id: String::new(),
        })),
    }
}

/// Build a select answer command.
pub fn answer_select_command(
    command_id: &str,
    request_id: &str,
    value: &str,
    source: &str,
) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Select(value.to_string())),
            agent_id: String::new(),
        })),
    }
}

/// Build a cancelled answer command.
pub fn answer_cancelled_command(command_id: &str, request_id: &str, source: &str) -> UiCommand {
    UiCommand {
        command_id: command_id.to_string(),
        source: source.to_string(),
        conversation_id: String::new(),
        command: Some(v1::ui_command::Command::AnswerInput(v1::AnswerInput {
            request_id: request_id.to_string(),
            answer: Some(v1::answer_input::Answer::Cancelled(true)),
            agent_id: String::new(),
        })),
    }
}

#[cfg(test)]
mod tests;
