//! Prompt blocks live in `jig`. This wrapper adds Harn rule files.

use jig::prompt::PromptBuilder as EngineBuilder;

#[cfg(test)]
pub(crate) use jig::prompt::{MAX_PROMPT_BYTES, PROMPT_TOO_LARGE};
pub(crate) use jig::prompt::{PromptBlocks, PromptContext, PromptSlot, PromptSlots};

use super::rules;
#[cfg(test)]
use super::rules::RuleBlocks;

/// Renders prompt slots, then Harn rule files, then the clock.
pub(crate) struct PromptBuilder<'a> {
    inner: EngineBuilder<'a>,
}

impl<'a> PromptBuilder<'a> {
    pub(crate) fn new(context: PromptContext<'a>, slots: PromptSlots) -> Self {
        Self {
            inner: EngineBuilder::new(context, slots),
        }
    }

    /// Render explicit rule blocks. Tests use this to avoid the process rule directories.
    #[cfg(test)]
    pub(super) fn build_with_rules(self, rules: RuleBlocks) -> Result<PromptBlocks, &'static str> {
        self.inner.build_with_rules(
            rules.stable.as_deref(),
            rules.choice.as_deref(),
            rules.matched.as_deref(),
        )
    }

    /// Render stable blocks for the system message and volatile blocks for the current user message.
    pub(crate) fn build(self) -> Result<PromptBlocks, &'static str> {
        let rules = rules::active_rules(self.inner.user_text());
        self.inner.build_with_rules(
            rules.stable.as_deref(),
            rules.choice.as_deref(),
            rules.matched.as_deref(),
        )
    }
}
