//! Build cache-aware system prompt blocks for one model turn.

use jiff::Timestamp;

mod rules;

const BASE_SYSTEM_PROMPT: &str = "You are Harn. Answer the user.";
const MAX_PROMPT_BYTES: usize = 256 * 1024;
const MAX_CONTRIBUTIONS: usize = 64;
const PROMPT_TOO_LARGE: &str = "prompt too large";

/// Values that shape one model turn's system prompt.
pub(crate) struct PromptContext<'a> {
    pub(crate) user_text: &'a str,
    pub(crate) system_note: &'a str,
    pub(crate) current_time: Timestamp,
}

/// A fixed prompt location that plugins can populate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptSlot {
    /// Stable instructions contributed by a plugin.
    StablePlugin,
    /// Turn-specific instructions contributed by a plugin.
    DynamicPlugin,
}

/// Bounded contributions collected before the prompt is rendered.
pub(crate) struct PromptSlots {
    stable_plugin: Vec<String>,
    dynamic_plugin: Vec<String>,
    core_volatile: Vec<String>,
    contribution_count: usize,
    total_bytes: usize,
}

impl PromptSlots {
    /// Create slots with the required core prompt as the first stable block.
    pub(crate) fn new() -> Self {
        let mut slots = Self {
            stable_plugin: Vec::new(),
            dynamic_plugin: Vec::new(),
            core_volatile: Vec::new(),
            contribution_count: 0,
            total_bytes: 0,
        };
        match slots.add(PromptSlot::StablePlugin, BASE_SYSTEM_PROMPT) {
            Ok(()) => slots,
            Err(_) => unreachable!("base system prompt fits the prompt limit"),
        }
    }

    /// Add bounded text to a fixed slot.
    pub(crate) fn add(&mut self, slot: PromptSlot, text: &str) -> Result<(), &'static str> {
        if text.is_empty() {
            return Ok(());
        }
        let next_bytes = self.total_bytes.saturating_add(text.len());
        if text.len() > MAX_PROMPT_BYTES
            || text.as_bytes().contains(&0)
            || self.contribution_count >= MAX_CONTRIBUTIONS
            || next_bytes > MAX_PROMPT_BYTES
        {
            return Err(PROMPT_TOO_LARGE);
        }
        self.contribution_count += 1;
        self.total_bytes = next_bytes;
        match slot {
            PromptSlot::StablePlugin => self.stable_plugin.push(text.to_string()),
            PromptSlot::DynamicPlugin => self.dynamic_plugin.push(text.to_string()),
        }
        Ok(())
    }

    fn add_core(&mut self, text: &str) -> Result<(), &'static str> {
        if text.is_empty() {
            return Ok(());
        }
        let next_bytes = self.total_bytes.saturating_add(text.len());
        if text.len() > MAX_PROMPT_BYTES
            || text.as_bytes().contains(&0)
            || next_bytes > MAX_PROMPT_BYTES
        {
            return Err(PROMPT_TOO_LARGE);
        }
        self.total_bytes = next_bytes;
        self.core_volatile.push(text.to_string());
        Ok(())
    }

    fn take(&mut self, slot: PromptSlot) -> Vec<String> {
        match slot {
            PromptSlot::StablePlugin => std::mem::take(&mut self.stable_plugin),
            PromptSlot::DynamicPlugin => std::mem::take(&mut self.dynamic_plugin),
        }
    }
}

/// Structured system prompt blocks for the model provider.
pub(crate) struct PromptBlocks {
    pub(crate) cached: Vec<String>,
    pub(crate) volatile: Vec<String>,
}

impl PromptBlocks {
    /// Build a prompt with one cached block.
    pub(crate) fn cached_only(text: &str) -> Self {
        Self {
            cached: vec![text.to_string()],
            volatile: Vec::new(),
        }
    }

    /// Join blocks for test completers and diagnostics.
    #[cfg(test)]
    pub(crate) fn joined(&self) -> String {
        self.cached
            .iter()
            .chain(self.volatile.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Renders prompt slots into stable and volatile provider blocks.
pub(crate) struct PromptBuilder<'a> {
    context: PromptContext<'a>,
    slots: PromptSlots,
}

impl<'a> PromptBuilder<'a> {
    /// Create a builder from core context and plugin contributions.
    pub(crate) fn new(context: PromptContext<'a>, slots: PromptSlots) -> Self {
        Self { context, slots }
    }

    /// Render stable blocks before the conversation and volatile blocks after it.
    pub(crate) fn build(mut self) -> Result<PromptBlocks, &'static str> {
        if let Some(rules) = rules::active_rules(self.context.user_text) {
            self.slots.add_core(&rules)?;
        }
        let current_time = format!("Current date and time: {}", self.context.current_time);
        self.slots.add_core(&current_time)?;
        self.slots.add_core(self.context.system_note)?;
        let cached = self.slots.take(PromptSlot::StablePlugin);
        let mut volatile = self.slots.take(PromptSlot::DynamicPlugin);
        volatile.extend(self.slots.core_volatile);
        Ok(PromptBlocks { cached, volatile })
    }
}

pub(crate) use rules::{harn_home, workspace_root};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_keep_cached_content_before_volatile_content() {
        let mut slots = PromptSlots::new();
        assert!(slots.add(PromptSlot::StablePlugin, "stable").is_ok());
        assert!(slots.add(PromptSlot::DynamicPlugin, "dynamic").is_ok());
        let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
            panic!("test timestamp must be valid");
        };
        let prompt = match PromptBuilder::new(
            PromptContext {
                user_text: "hello",
                system_note: "session",
                current_time,
            },
            slots,
        )
        .build()
        {
            Ok(prompt) => prompt,
            Err(err) => panic!("prompt: {err}"),
        };

        assert_eq!(prompt.cached, ["You are Harn. Answer the user.", "stable"]);
        assert_eq!(
            prompt.volatile,
            [
                "dynamic",
                "Current date and time: 2026-09-29T14:58:00Z",
                "session"
            ]
        );
    }

    #[test]
    fn contributions_are_bounded() {
        let mut slots = PromptSlots::new();
        let oversized = "x".repeat(MAX_PROMPT_BYTES);
        assert_eq!(
            slots.add(PromptSlot::DynamicPlugin, &oversized),
            Err(PROMPT_TOO_LARGE)
        );
        assert_eq!(
            slots.add(PromptSlot::DynamicPlugin, "contains\0nul"),
            Err(PROMPT_TOO_LARGE)
        );
    }

    #[test]
    fn core_context_stays_in_volatile_blocks() {
        let Ok(current_time) = "2026-09-29T14:58:00Z".parse::<Timestamp>() else {
            panic!("test timestamp must be valid");
        };
        let prompt = match PromptBuilder::new(
            PromptContext {
                user_text: "hello",
                system_note: "Session context.",
                current_time,
            },
            PromptSlots::new(),
        )
        .build()
        {
            Ok(prompt) => prompt,
            Err(err) => panic!("prompt: {err}"),
        };

        assert_eq!(prompt.cached, ["You are Harn. Answer the user."]);
        assert!(prompt.volatile[0].contains("Current date and time:"));
        assert_eq!(prompt.volatile[1], "Session context.");
    }
}
