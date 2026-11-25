//! Protobuf codec and length-prefixed event frames.

mod frame;
mod messages;
mod seq;

pub use frame::{FrameDecoder, MAX_FRAME_LEN, ProtocolError, decode_message, encode_frame};
pub use messages::{
    EVENT_STREAM_CONTENT_TYPE, PROTOBUF_CONTENT_TYPE, ToolEventParts, answer_boolean_command,
    answer_cancelled_command, answer_select_command, answer_text_command, assistant_event,
    assistant_with_usage, branch_command, cancel_command, client_request_event, compact_command,
    conversation_envelope, delta_event, envelope, error_event, error_event_for_command,
    fork_command, hello_command, hello_event, input_request_event, invoke_skill_command,
    new_session_command, ping_command, pong_event, prompt_cancelled_event, prompt_queued_event,
    prompt_started_event, reasoning_event, send_command, server_ready, session_changed_event,
    set_model_command, set_thinking_command, sub_agent_cancel_command, sub_agent_resume_command,
    sub_agent_update_event, submit_command, tool_event, unattended_submit_command, user_event,
    user_prompt_event, user_prompt_event_with_images,
};
pub use seq::SeqCounter;

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/harn.v1.rs"));
}

impl std::fmt::Debug for v1::AcpMcpServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpMcpServer")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &"[REDACTED]")
            .field("url", &self.url)
            .field("headers", &"[REDACTED]")
            .finish()
    }
}
