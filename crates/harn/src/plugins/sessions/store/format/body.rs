use super::line::stored_image;
use super::*;

impl Entry {
    pub(in super::super) fn to_line(&self) -> JsonLine {
        let id = self.id.clone();
        let parent_id = self.parent_id.clone();
        let timestamp = self.timestamp.clone();
        match &self.body {
            Body::User {
                text,
                model_text,
                images,
                command_id,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::User {
                    text: text.clone(),
                    model_text: model_text.clone(),
                    images: images.iter().map(json_image).collect(),
                    command_id: command_id.clone(),
                },
            },
            Body::Assistant {
                text,
                model,
                thinking,
                reasoning,
                prompt_tokens,
                cached_tokens,
                command_id,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Assistant {
                    text: text.clone(),
                    model: model.clone(),
                    thinking: thinking.clone(),
                    reasoning: reasoning.clone(),
                    prompt_tokens: *prompt_tokens,
                    cached_tokens: *cached_tokens,
                    command_id: command_id.clone(),
                },
            },
            Body::Tool {
                name,
                phase,
                ok,
                error,
                arguments,
                command_id,
                call_id,
                result,
            } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Tool {
                    name: name.clone(),
                    phase: phase.clone(),
                    ok: *ok,
                    error: error.clone(),
                    arguments: arguments.clone(),
                    command_id: command_id.clone(),
                    call_id: call_id.clone(),
                    result: result.clone(),
                },
            },
            Body::Model { model } => JsonLine::ModelChange {
                id,
                parent_id,
                timestamp,
                model: model.clone(),
            },
            Body::Thinking { level } => JsonLine::ThinkingLevelChange {
                id,
                parent_id,
                timestamp,
                thinking_level: level.clone(),
            },
            Body::Compaction {
                summary,
                first_kept_id,
                tokens_before,
            } => JsonLine::Compaction {
                id,
                parent_id,
                timestamp,
                summary: summary.clone(),
                first_kept_entry_id: first_kept_id.clone(),
                tokens_before: *tokens_before,
            },
            Body::Branch { from_id, summary } => JsonLine::BranchSummary {
                id,
                parent_id,
                timestamp,
                from_id: from_id.clone(),
                summary: summary.clone(),
            },
            Body::Failure { text, command_id } => JsonLine::Message {
                id,
                parent_id,
                timestamp,
                message: JsonMessage::Error {
                    text: text.clone(),
                    command_id: command_id.clone(),
                },
            },
        }
    }
}

pub(super) fn body_from_message(message: JsonMessage) -> Result<Body, ()> {
    match message {
        JsonMessage::User {
            text,
            model_text,
            images,
            command_id,
        } => Ok(Body::User {
            text,
            model_text,
            images: if images.len() > MAX_STORED_IMAGE_COUNT {
                return Err(());
            } else {
                images
                    .into_iter()
                    .map(stored_image)
                    .collect::<Option<Vec<_>>>()
                    .ok_or(())?
            },
            command_id,
        }),
        JsonMessage::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
            command_id,
        } => Ok(Body::Assistant {
            text,
            model,
            thinking,
            reasoning,
            prompt_tokens,
            cached_tokens,
            command_id,
        }),
        JsonMessage::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
            command_id,
            call_id,
            result,
        } => Ok(Body::Tool {
            name,
            phase,
            ok,
            error,
            arguments,
            command_id,
            call_id,
            result,
        }),
        JsonMessage::Error { text, command_id } => Ok(Body::Failure { text, command_id }),
    }
}
