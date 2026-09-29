pub(super) const MAX_PROMPT_BYTES: usize = 16 * 1024;
pub(super) const MAX_REPLY_BYTES: usize = 64 * 1024;
pub(super) const DELTA_CHARS: usize = 32;
pub(super) const COMPACT_PASSES: usize = 4;
pub(super) const SUMMARY_SYSTEM: &str = "Summarize the earlier conversation. Keep decisions, names, and open work. Reply with the summary only.";

pub(super) const TURN_IN_PROGRESS: &str = "turn in progress";
pub(super) const INVALID_MODEL: &str = "invalid model";
pub(super) const INVALID_THINKING: &str = "invalid thinking level";
pub(super) const NO_TURN: &str = "no turn";
pub(super) const TURN_CANCELLED: &str = "turn cancelled";
pub(super) const TURN_FAILED: &str = "turn failed";
pub(super) const REPLY_TOO_LARGE: &str = "reply too large";
pub(super) const ENCODE_FAILED: &str = "failed to encode event";
pub(super) const COMPACT_FAILED: &str = "compaction failed";
pub(super) const CONTEXT_TOO_LARGE: &str = "context too large";
pub(super) const NOTHING_TO_COMPACT: &str = "nothing to compact";
pub(super) const SESSIONS_DISABLED: &str = "sessions plugin is disabled";
