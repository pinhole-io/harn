//! Build cache-aware system prompt blocks for one model turn.

mod builder;
mod rules;
mod skills;
pub(crate) use builder::{PromptBlocks, PromptBuilder, PromptContext, PromptSlot, PromptSlots};
pub(crate) use rules::{harn_home, workspace_root};
pub(crate) use skills::{load_skills, skill_prompt};

#[cfg(test)]
pub(super) use builder::{MAX_PROMPT_BYTES, PROMPT_TOO_LARGE};

#[cfg(test)]
mod tests;
