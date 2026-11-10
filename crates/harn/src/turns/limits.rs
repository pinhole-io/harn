use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(super) const MAX_PROMPT_BYTES: usize = 16 * 1024;
pub(super) const MAX_IMAGE_COUNT: usize = 4;
pub(super) const MAX_IMAGE_BYTES: usize = 900 * 1024;
pub(super) const MAX_IMAGE_PIXELS: usize = 16_000_000;
pub(super) const DELTA_CHARS: usize = 32;
/// Flush a short pending delta when the model pauses (for example before a tool call).
pub(super) const DELTA_IDLE_MS: u64 = 48;
pub(super) const COMPACT_PASSES: usize = 4;
pub(super) const SUMMARY_SYSTEM: &str = "Summarize the earlier conversation. Keep decisions, names, and open work. Reply with the summary only.";

pub(super) const TURN_IN_PROGRESS: &str = "turn in progress";
pub(super) const INVALID_MODEL: &str = "invalid model";
pub(super) const INVALID_THINKING: &str = "invalid thinking level";
pub(super) const INVALID_SKILL: &str = "unknown skill";
pub(super) const INVALID_IMAGE: &str = "invalid image";
pub(super) const NO_TURN: &str = "no turn";
pub(super) const TURN_CANCELLED: &str = "turn cancelled";
pub(super) const CODE_GRAPH_FAILED: &str = "code graph failed";
pub(super) const PLAN_GRAPH_FAILED: &str = "plan graph failed";
pub(super) const TURN_FAILED: &str = "turn failed";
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

/// Published context windows from the model catalog.
#[derive(Clone, Default)]
pub(crate) struct ContextWindows {
    inner: Arc<Mutex<HashMap<String, u32>>>,
}

impl ContextWindows {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Replace the map with the latest catalog windows.
    pub(crate) fn replace(&self, windows: HashMap<String, u32>) {
        match self.inner.lock() {
            Ok(mut guard) => *guard = windows,
            Err(poisoned) => *poisoned.into_inner() = windows,
        }
    }

    /// Known window for `model`, when the catalog published one.
    pub(crate) fn get(&self, model: &str) -> Option<u32> {
        let guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(model).copied().filter(|n| *n > 0)
    }
}

/// Budget for compaction. A known catalog window replaces the name guess.
pub(crate) fn model_budget(model: &str, known: Option<u32>) -> ModelBudget {
    let context_tokens = known
        .filter(|n| *n > 0)
        .unwrap_or_else(|| guess_context(model));
    ModelBudget {
        context_tokens,
        output_reserve: context_tokens.min(16_384),
    }
}

/// Name-based window when the catalog omits `context_length`.
pub(crate) fn guess_context(model: &str) -> u32 {
    let name = model
        .rsplit(':')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    if name.contains("claude") {
        200_000
    } else if name.contains("gemini") {
        1_000_000
    } else if name.contains("gpt-4") || name.contains("gpt-5") || name.contains("gpt-6") {
        128_000
    } else {
        64_000
    }
}

#[cfg(test)]
mod tests {
    use super::model_budget;

    #[test]
    fn known_window_wins_over_name_guess() {
        let budget = model_budget("openrouter:deepseek/deepseek-v4.1-flash", Some(1_048_576));
        assert_eq!(budget.context_tokens, 1_048_576);
        assert_eq!(budget.output_reserve, 16_384);
    }

    #[test]
    fn missing_window_uses_name_guess() {
        let budget = model_budget("openrouter:deepseek/deepseek-v4.1-flash", None);
        assert_eq!(budget.context_tokens, 64_000);
        let gpt = model_budget("openai:gpt-6-luna", None);
        assert_eq!(gpt.context_tokens, 128_000);
    }
}
