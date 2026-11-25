pub(crate) const MAX_PROMPT_BYTES: usize = 16 * 1024;
pub(crate) const MAX_IMAGE_COUNT: usize = 4;
pub(crate) const MAX_IMAGE_BYTES: usize = 900 * 1024;
pub(crate) const MAX_IMAGE_PIXELS: usize = 16_000_000;
/// Flush a short pending delta when the model pauses (for example before a tool call).
pub(crate) const DELTA_IDLE_MS: u64 = 48;
pub(crate) const COMPACT_PASSES: usize = 4;
pub(crate) const SUMMARY_SYSTEM: &str = "Summarize the earlier conversation. Keep decisions, names, and open work. Reply with the summary only.";

pub(crate) const TURN_IN_PROGRESS: &str = "turn in progress";
pub(crate) const INVALID_MODEL: &str = "invalid model";
pub(crate) const INVALID_THINKING: &str = "invalid thinking level";
pub(crate) const INVALID_SKILL: &str = "unknown skill";
pub(crate) const INVALID_IMAGE: &str = "invalid image";
pub(crate) const NO_TURN: &str = "no turn";
pub(crate) const TURN_CANCELLED: &str = "turn cancelled";
pub(crate) const CODE_GRAPH_FAILED: &str = "code graph failed";
pub(crate) const PLAN_GRAPH_FAILED: &str = "plan graph failed";
pub(crate) const TURN_FAILED: &str = "turn failed";
pub(crate) const ENCODE_FAILED: &str = "failed to encode event";
pub(crate) const COMPACT_FAILED: &str = "compaction failed";
pub(crate) const CONTEXT_TOO_LARGE: &str = "context too large";
pub(crate) const NOTHING_TO_COMPACT: &str = "nothing to compact";
pub(crate) const SESSIONS_DISABLED: &str = "sessions plugin is disabled";

pub(crate) use jig::{ContextWindows, ModelBudget, model_budget};
