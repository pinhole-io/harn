use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Identical shell calls and results that mark a child as looping.
pub(super) const MAX_IDENTICAL_SHELL_CALLS: u32 = 5;

/// Counts how often one child runs the same shell call and gets the same result.
#[derive(Default)]
pub(super) struct ShellLoop {
    seen: HashMap<u64, u32>,
}

impl ShellLoop {
    /// Record one shell result. Return true when the child is looping.
    pub(super) fn observe(&mut self, arguments: &str, result: &str) -> bool {
        let mut hasher = DefaultHasher::new();
        arguments.hash(&mut hasher);
        result.hash(&mut hasher);
        let count = self.seen.entry(hasher.finish()).or_insert(0);
        *count = count.saturating_add(1);
        *count >= MAX_IDENTICAL_SHELL_CALLS
    }
}
