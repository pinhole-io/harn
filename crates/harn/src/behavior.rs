//! Behavior proposals for the Lua the model reads.
//!
//! The loop writes prompt, role, and middleware files here.
//! `accept_behavior` copies them into the user Lua directory after `turns/evals` passes.

pub use harn_lua::{
    FailureRecord, ProposalSummary, ProposerView, accept_behavior, list_proposals, proposal_dir,
    read_proposer, record_eval, store_failure, write_behavior,
};

/// `$HARN_HOME`, or `~/.harn`.
pub fn home() -> std::path::PathBuf {
    crate::prompting::harn_home()
}
