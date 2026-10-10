pub(super) const MAX_PROMPT_BYTES: usize = 16 * 1024;
pub(super) const MAX_IMAGE_COUNT: usize = 4;
pub(super) const MAX_IMAGE_BYTES: usize = 900 * 1024;
pub(super) const MAX_IMAGE_PIXELS: usize = 16_000_000;
pub(super) const MAX_REPLY_BYTES: usize = 64 * 1024;
pub(super) const DELTA_CHARS: usize = 32;
/// Flush a short pending delta when the model pauses (for example before a tool call).
pub(super) const DELTA_IDLE_MS: u64 = 48;
pub(super) const COMPACT_PASSES: usize = 4;
pub(super) const SUMMARY_SYSTEM: &str = "Summarize the earlier conversation. Keep decisions, names, and open work. Reply with the summary only.";

pub(super) const TURN_IN_PROGRESS: &str = "turn in progress";
pub(super) const INVALID_MODEL: &str = "invalid model";
pub(super) const INVALID_THINKING: &str = "invalid thinking level";
pub(super) const INVALID_IMAGE: &str = "invalid image";
pub(super) const NO_TURN: &str = "no turn";
pub(super) const TURN_CANCELLED: &str = "turn cancelled";
pub(super) const TURN_FAILED: &str = "turn failed";
pub(super) const REPLY_TOO_LARGE: &str = "reply too large";
pub(super) const ENCODE_FAILED: &str = "failed to encode event";
pub(super) const COMPACT_FAILED: &str = "compaction failed";
pub(super) const CONTEXT_TOO_LARGE: &str = "context too large";
pub(super) const NOTHING_TO_COMPACT: &str = "nothing to compact";
pub(super) const SESSIONS_DISABLED: &str = "sessions plugin is disabled";

/// Context and output limits used when the provider does not expose metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModelBudget {
    pub(crate) context_tokens: u32,
    pub(crate) output_reserve: u32,
}

pub(crate) fn model_budget(model: &str) -> ModelBudget {
    let name = model
        .rsplit(':')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let context_tokens = if name.contains("claude") {
        200_000
    } else if name.contains("gemini") {
        1_000_000
    } else if name.contains("gpt-4") || name.contains("gpt-5") || name.contains("gpt-6") {
        128_000
    } else {
        64_000
    };
    ModelBudget {
        context_tokens,
        output_reserve: context_tokens.min(16_384),
    }
}
