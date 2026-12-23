//! Build cache-aware system prompt blocks for one model turn.

mod builder;
mod clock;
mod rules;
mod skills;
pub(crate) use builder::{PromptBlocks, PromptBuilder, PromptContext, PromptSlot, PromptSlots};
#[cfg(test)]
pub(crate) use rules::PathOverride;
pub use rules::{
    PromptRule, RuleMode, RuleWriteError, delete_prompt_rule, list_prompt_rules, put_prompt_rule,
};
pub(crate) use rules::{harn_home, workspace_root};
pub(crate) use skills::{
    SkillOrigin, SkillTier, SkillWriteError, delete_skill, load_skill_catalog, skill_detail,
    skill_display, skill_prompt, upsert_skill,
};

#[cfg(test)]
pub(super) use builder::{MAX_PROMPT_BYTES, PROMPT_TOO_LARGE};

#[cfg(test)]
mod tests;
