//! `UiCommand` builders shared by ACP handlers.

use std::sync::atomic::{AtomicU64, Ordering};

use agent_client_protocol::v1::schema::{SessionId, TerminalId};
use harn_protocol::v1;

use super::mapping::SOURCE;

pub(super) fn ui(command_id: &str, command: v1::ui_command::Command) -> v1::UiCommand {
    v1::UiCommand {
        command_id: command_id.to_string(),
        source: SOURCE.to_string(),
        conversation_id: String::new(),
        command: Some(command),
    }
}

pub(super) fn sid(id: &str) -> SessionId {
    SessionId::new(id)
}

pub(super) fn tid(id: &str) -> TerminalId {
    TerminalId::new(id)
}

pub(super) fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "acp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub(super) fn mode_command(mode: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetSessionMode(v1::SetSessionMode {
            mode: match mode {
                "trusted" => v1::SessionMode::Trusted as i32,
                "ask" => v1::SessionMode::Ask as i32,
                _ => v1::SessionMode::Unspecified as i32,
            },
        }),
    )
}

pub(super) fn model_command(model: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetModel(v1::SetModel {
            model: model.to_string(),
        }),
    )
}

pub(super) fn thinking_command(level: &str) -> v1::UiCommand {
    ui(
        &next_id(),
        v1::ui_command::Command::SetThinking(v1::SetThinking {
            level: level.to_string(),
        }),
    )
}

pub(super) fn cancel_command() -> v1::UiCommand {
    ui(&next_id(), v1::ui_command::Command::Cancel(v1::Cancel {}))
}
