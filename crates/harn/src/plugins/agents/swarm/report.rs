use super::child_git::clip_chars_ellipsis;
use super::coding_settle::settle_coding;
use super::fail::rerun_inconclusive_tester;
use super::failure::{failure_text, has_line};
use super::*;

/// Record one child result. An implementer cannot verify itself.
pub(crate) fn apply_report(
    run: &mut SwarmRun,
    task_id: &str,
    report: &ChildReport,
    limits: &SwarmLimits,
) -> GateEffect {
    let Some(index) = run.tasks.iter().position(|task| task.id == task_id) else {
        return GateEffect::Continue;
    };
    run.tasks[index].result = report.text.chars().take(8_000).collect();
    run.tasks[index].tokens = run.tasks[index].tokens.saturating_add(report.prompt_tokens);
    run.tasks[index].steps = run.tasks[index].steps.saturating_add(report.steps);
    run.tokens = run.tokens.saturating_add(report.prompt_tokens);
    run.steps = run.steps.saturating_add(report.steps);
    let already_stopped = run.status == RunStatus::Stopped;
    run.tasks[index].shell_ok = report.shell_ok;
    run.tasks[index].shell_failed = report.shell_failed;
    run.tasks[index].last_shell_ok = report.last_shell_ok;
    let role = run.tasks[index].brief.role;
    let spec = role.spec();
    if spec.awaits_verify
        && let Some(task) = run.tasks.get_mut(index)
        && task.retries > 0
    {
        let edited = report
            .tools
            .iter()
            .any(|name| matches!(name.as_str(), "write" | "apply_patch" | "delete"));
        task.idle_retries = if edited {
            0
        } else {
            task.idle_retries.saturating_add(1)
        };
    }
    match report.outcome {
        ChildOutcome::Cancelled => {
            run.tasks[index].status = TaskStatus::Stopped;
            run.tasks[index].failure = failure_text(report);
        }
        ChildOutcome::Failed | ChildOutcome::TimedOut => {
            run.tasks[index].status = TaskStatus::Failed;
            run.tasks[index].failure = failure_text(report);
        }
        ChildOutcome::Looped => {
            if let Some(task) = run.tasks.get_mut(index) {
                task.status = TaskStatus::Failed;
                task.failure = report.text.clone();
            }
        }
        ChildOutcome::Completed => {
            let passed = report_passed(run, index, spec, report);
            if passed {
                run.tasks[index].status = if spec.awaits_verify {
                    TaskStatus::AwaitingVerify
                } else {
                    TaskStatus::Verified
                };
                run.tasks[index].failure.clear();
            } else {
                run.tasks[index].status = TaskStatus::Failed;
                run.tasks[index].failure = failure_text(report);
                if !already_stopped {
                    rerun_inconclusive_tester(run, index);
                }
            }
        }
    }
    if already_stopped {
        return GateEffect::Stopped {
            reason: run.report.clone(),
        };
    }
    settle_coding(run, task_id, limits);
    if let Some(reason) = budget_block(run, limits) {
        run.status = RunStatus::Stopped;
        run.report = format!("Stopped: {reason}.");
        return GateEffect::Stopped { reason };
    }
    if run.status == RunStatus::Stopped {
        return GateEffect::Stopped {
            reason: run.report.clone(),
        };
    }
    if !run.tasks.is_empty()
        && run
            .tasks
            .iter()
            .all(|task| task.status == TaskStatus::Verified)
    {
        run.status = RunStatus::Done;
        if run.report.is_empty() {
            run.report = finished_report(run);
        }
    }
    GateEffect::Continue
}

pub(in super::super) fn is_judge(role: Role) -> bool {
    matches!(
        role.spec().done_check,
        DoneCheck::ShellOk | DoneCheck::VerdictAccept
    )
}

pub(super) fn done_passed(spec: &AgentSpec, report: &ChildReport) -> bool {
    match spec.done_check {
        DoneCheck::None | DoneCheck::NonEmpty => !report.text.is_empty(),
        DoneCheck::EvidenceLine => {
            report
                .tools
                .iter()
                .any(|name| spec.tools.single_attended.allows(name))
                && has_line(&report.text, "done: yes")
        }
        // Testers may recover from an earlier shell error if the final shell check exited 0
        // and they emit an explicit acceptance verdict.
        DoneCheck::ShellOk => {
            report.shell_ok && report.last_shell_ok && has_line(&report.text, "verdict: accept")
        }
        DoneCheck::VerdictAccept => has_line(&report.text, "verdict: accept"),
    }
}

pub(super) fn report_passed(
    run: &SwarmRun,
    index: usize,
    spec: &AgentSpec,
    report: &ChildReport,
) -> bool {
    let task = &run.tasks[index];
    if task.brief.role == Role::Reviewer && !reviews_implementer(run, task) {
        return has_verdict(&report.text);
    }
    done_passed(spec, report)
}

/// True when this reviewer judges an implementer in the same run.
pub(super) fn reviews_implementer(run: &SwarmRun, task: &SwarmTask) -> bool {
    task.brief.role == Role::Reviewer
        && task.brief.depends_on.iter().any(|dep| {
            run.tasks
                .iter()
                .any(|other| other.brief.role == Role::Implementer && names_task(other, dep))
        })
}

pub(super) fn has_verdict(text: &str) -> bool {
    has_line(text, "verdict: accept") || has_line(text, "verdict: reject")
}

pub(super) fn finished_report(run: &SwarmRun) -> String {
    let review_only = run
        .tasks
        .iter()
        .all(|task| task.brief.role != Role::Implementer);
    let rejected = run
        .tasks
        .iter()
        .any(|task| task.brief.role == Role::Reviewer && has_line(&task.result, "verdict: reject"));
    if review_only && rejected {
        "Wave complete.".to_string()
    } else {
        "Verified.".to_string()
    }
}

pub(super) const MAX_STOP_REASON_CHARS: usize = 800;

pub(super) fn retry_cap_report(failure: &str) -> String {
    let trimmed = failure.trim();
    if trimmed.is_empty() {
        return "Stopped: retry cap reached; branch is unmerged.".to_string();
    }
    let is_reject = has_line(trimmed, "verdict: reject");
    let focused = if is_reject && trimmed.chars().count() > MAX_STOP_REASON_CHARS {
        reviewer_reject_excerpt(trimmed)
    } else {
        trimmed
    };
    let mut clipped = clip_chars_ellipsis(focused, MAX_STOP_REASON_CHARS);
    if is_reject && !has_line(&clipped, "verdict: reject") {
        clipped.push_str("\nverdict: reject");
    }
    if is_reject {
        format!(
            "Stopped: reviewer rejected the change after retries; branch is unmerged.\n\n{clipped}"
        )
    } else {
        format!("Stopped: retry cap reached; branch is unmerged.\n\n{clipped}")
    }
}

/// When a tester and reviewer report are joined together, prefer the reviewer section.
pub(super) fn reviewer_reject_excerpt(text: &str) -> &str {
    if let Some(idx) = text.find("**Findings**") {
        return text[idx..].trim();
    }
    if let Some(idx) = text.find("## Review:") {
        return text[idx..].trim();
    }
    if let Some(idx) = text.find("verdict: reject") {
        let after = text[idx + "verdict: reject".len()..].trim();
        if !after.is_empty() && has_line(after, "verdict: reject") {
            return after;
        }
    }
    text
}

pub(super) fn repeated_failure_report(failure: &str) -> String {
    let trimmed = failure.trim();
    if trimmed.is_empty() {
        return "Failed: repeated identical failure; branch is unmerged.".to_string();
    }
    let clipped = clip_chars_ellipsis(trimmed, MAX_STOP_REASON_CHARS);
    format!("Failed: repeated identical failure; branch is unmerged.\n\n{clipped}")
}

pub(super) fn idle_retry_report(failure: &str) -> String {
    let clipped = clip_chars_ellipsis(failure.trim(), MAX_STOP_REASON_CHARS);
    format!(
        "Stopped: retries made no file edits and the judges still rejected the work.\n\n{clipped}"
    )
}

pub(super) fn is_submit_rejection(steps: u32, tokens: u32, failure: &str) -> bool {
    steps == 0 && tokens == 0 && failure.starts_with("child turn was rejected")
}
