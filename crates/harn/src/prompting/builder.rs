use jiff::Timestamp;

use super::rules;

pub(crate) const MAX_PROMPT_BYTES: usize = 256 * 1024;
const MAX_CONTRIBUTIONS: usize = 64;
pub(crate) const PROMPT_TOO_LARGE: &str = "prompt too large";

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
    cached_core: Vec<String>,
    core_volatile: Vec<String>,
    contribution_count: usize,
    total_bytes: usize,
}

impl PromptSlots {
    /// Create empty slots. An empty identity adds no block.
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_identity("")
    }

    /// Create slots with `identity` as the first stable block.
    pub(crate) fn with_identity(identity: &str) -> Self {
        let mut slots = Self {
            stable_plugin: Vec::new(),
            dynamic_plugin: Vec::new(),
            cached_core: Vec::new(),
            core_volatile: Vec::new(),
            contribution_count: 0,
            total_bytes: 0,
        };
        if identity.is_empty() {
            return slots;
        }
        match slots.add(PromptSlot::StablePlugin, identity) {
            Ok(()) => slots,
            Err(_) => unreachable!("identity prompt fits the prompt limit"),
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

    /// Bytes still available under the total prompt contribution limit.
    #[cfg(feature = "porque")]
    pub(crate) fn remaining_bytes(&self) -> usize {
        MAX_PROMPT_BYTES.saturating_sub(self.total_bytes)
    }

    fn add_cached(&mut self, text: &str) -> Result<(), &'static str> {
        self.charge(text)?;
        if !text.is_empty() {
            self.cached_core.push(text.to_string());
        }
        Ok(())
    }

    fn add_core(&mut self, text: &str) -> Result<(), &'static str> {
        self.charge(text)?;
        if !text.is_empty() {
            self.core_volatile.push(text.to_string());
        }
        Ok(())
    }

    fn charge(&mut self, text: &str) -> Result<(), &'static str> {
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
        Ok(())
    }
}

/// Structured system prompt blocks for the model provider.
#[derive(Clone)]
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

    /// Render explicit rule blocks. Tests use this to avoid the process rule directories.
    #[cfg(test)]
    pub(super) fn build_with_rules(
        self,
        rules: rules::RuleBlocks,
    ) -> Result<PromptBlocks, &'static str> {
        self.finish(rules)
    }

    /// Render stable blocks before the conversation and volatile blocks after it.
    pub(crate) fn build(self) -> Result<PromptBlocks, &'static str> {
        let rules = rules::active_rules(self.context.user_text);
        self.finish(rules)
    }

    fn finish(mut self, rules: rules::RuleBlocks) -> Result<PromptBlocks, &'static str> {
        if let Some(stable) = rules.stable {
            self.slots.add_cached(&stable)?;
        }
        self.slots.add_cached(self.context.system_note)?;
        if let Some(matched) = rules.matched {
            self.slots.add_core(&matched)?;
        }
        let current_time =
            super::clock::clock_line(self.context.current_time, &jiff::tz::TimeZone::system());
        self.slots.add_core(&current_time)?;
        let mut cached = std::mem::take(&mut self.slots.stable_plugin);
        cached.extend(std::mem::take(&mut self.slots.cached_core));
        let mut volatile = std::mem::take(&mut self.slots.dynamic_plugin);
        volatile.extend(std::mem::take(&mut self.slots.core_volatile));
        Ok(PromptBlocks { cached, volatile })
    }
}
