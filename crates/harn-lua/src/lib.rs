//! Sandboxed Lua for Harn config, permissions, middleware, and automations.
//!
//! One Lua state lives on a dedicated thread. The state loads `coroutine`,
//! `table`, `string`, `utf8`, and `math` only. `load`, `loadfile`, and `dofile`
//! are removed. A hook stops a callback that exceeds its time budget.

mod automations;
mod behavior;
mod error;
mod overlay;
mod permissions;
mod policy;
mod runtime;

#[cfg(test)]
mod tests;

pub use automations::{AutomationSpec, FireReport, Schedule, When};
pub use behavior::{
    EVAL_SUITE, FailureRecord, ProposalSummary, ProposerView, accept_behavior, list_proposals,
    proposal_dir, read_proposer, record_eval, require_behavior, store_failure, write_behavior,
};
pub use error::LuaError;
pub use overlay::{ConfigOverlay, SettingValue, Snapshot};
pub use permissions::{
    Outcome, PROMPT_BUDGET, PermissionSpec, Permissions, Place, Preset, Query, RuleSpec,
    TOOL_BUDGET, TURN_BUDGET, Verdict,
};
pub use policy::{CheckSpec, PolicySpec, RoleOverlay, ceiling_allows};
pub use runtime::{
    HookNote, LuaTestResult, LuaToolSpec, PromptEffect, Reload, Runtime, ToolEffect, UpdateEffect,
    has_sources,
};

use std::path::{Path, PathBuf};

/// Load `dir` when it contains Lua files. `Ok(None)` when it does not.
pub fn load_snapshot(dir: &Path) -> Result<Option<Snapshot>, LuaError> {
    if !has_sources(dir) {
        return Ok(None);
    }
    let runtime = Runtime::open(dir.to_path_buf())?;
    Ok(Some(Snapshot {
        overlay: runtime.config()?,
        permissions: runtime.permission_spec()?,
        package_permissions: PermissionSpec::default(),
        policy: runtime.policy_spec()?,
        package_policy: PolicySpec::default(),
    }))
}

/// Run `tests/*.lua` from each directory inside the sealed VM.
pub fn run_tests(dirs: &[PathBuf]) -> Result<Vec<LuaTestResult>, LuaError> {
    if dirs.is_empty() {
        return Ok(Vec::new());
    }
    let runtime = Runtime::open_dirs(dirs.to_vec())?;
    runtime.run_tests()
}

/// Load the user directory, then each opted-in package, in one VM.
pub fn load_tree(dirs: &[PathBuf]) -> Result<Option<Snapshot>, LuaError> {
    if !dirs.iter().any(|dir| has_sources(dir)) {
        return Ok(None);
    }
    let runtime = Runtime::open_dirs(dirs.iter().map(|dir| dir.to_path_buf()).collect())?;
    Ok(Some(Snapshot {
        overlay: runtime.config()?,
        permissions: runtime.permission_spec()?,
        package_permissions: runtime.package_permission_spec()?,
        policy: runtime.policy_spec()?,
        package_policy: runtime.package_policy_spec()?,
    }))
}
