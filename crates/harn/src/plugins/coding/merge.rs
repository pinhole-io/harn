//! Merge approval for a child branch. Push stays denied.

use crate::plugins::user_input::{ApprovalDecision, InputAnswer, InputQuestion};
use crate::turns::TurnHub;

impl TurnHub {
    /// Ask the user before the lead merges a child branch.
    pub(crate) async fn approve_merge(&self, branch: &str) -> Result<bool, &'static str> {
        if branch == "main" || branch == "master" {
            return Ok(false);
        }
        if self.skip_approvals {
            return Ok(true);
        }
        let question = InputQuestion::Approval {
            tool: "swarm-merge".to_string(),
            resources: vec![format!("git://{branch}")],
            detail: format!("Merge branch {branch}. Push stays denied."),
        };
        match self
            .ask(question)
            .await
            .map_err(|_| "merge approval unavailable")?
        {
            InputAnswer::Approval {
                decision: ApprovalDecision::Allow,
                ..
            } => Ok(true),
            InputAnswer::Approval {
                decision: ApprovalDecision::Deny,
                ..
            } => Ok(false),
            _ => Err("invalid merge approval"),
        }
    }

    /// Ask the user before a task worktree or its branch is removed.
    pub(crate) async fn approve_worktree(&self, detail: &str) -> Result<bool, &'static str> {
        if self.skip_approvals {
            return Ok(true);
        }
        let question = InputQuestion::Approval {
            tool: "manage_worktrees".to_string(),
            resources: vec![detail.to_string()],
            detail: format!("Remove {detail}. Push stays denied."),
        };
        match self
            .ask(question)
            .await
            .map_err(|_| "worktree approval unavailable")?
        {
            InputAnswer::Approval {
                decision: ApprovalDecision::Allow,
                ..
            } => Ok(true),
            InputAnswer::Approval {
                decision: ApprovalDecision::Deny,
                ..
            } => Ok(false),
            _ => Err("invalid worktree approval"),
        }
    }
}
