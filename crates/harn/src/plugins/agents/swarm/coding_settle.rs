use super::child_git::clip_chars_ellipsis;
use super::fail::{
    is_stuck_judge, reset_judges, retry_implementer, retry_rejected, role_tools_error,
};
use super::failure::LOOPED_PREFIX;
use super::report::{MAX_STOP_REASON_CHARS, is_submit_rejection};
use super::scope::{MAX_SCOPE_CHARS, clip_chars, optional_text, required_text, string_list};
use super::*;

pub(super) const DEFAULT_DEFINITION_OF_DONE: &str = "The objective is done.";

pub(crate) fn parse_brief_with(
    value: &serde_json::Value,
    policy: &harn_lua::PolicySpec,
) -> Result<Brief, &'static str> {
    let label = required_text(value, "label")?;
    let role = match value.get("role").or_else(|| value.get("profile")) {
        None => Role::Generic,
        Some(raw) => {
            let text = raw
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or("role must be generic, explorer, implementer, tester, or reviewer")?;
            Role::parse(text)
                .ok_or("role must be generic, explorer, implementer, tester, or reviewer")?
        }
    };
    let prompt = optional_text(value, "prompt");
    if prompt.is_some_and(|text| text.len() > MAX_PROMPT_BYTES) {
        return Err("brief field is too long");
    }
    let objective = match optional_text(value, "objective") {
        Some(obj) => match prompt {
            Some(prm) if prm != obj && !obj.contains(prm) => {
                if obj.len() > MAX_OBJECTIVE_BYTES {
                    return Err("brief field is too long");
                }
                clip_utf8_bytes(&format!("{obj}\n\n{prm}"), MAX_OBJECTIVE_BYTES)
            }
            _ => {
                if obj.len() > MAX_OBJECTIVE_BYTES {
                    return Err("brief field is too long");
                }
                obj.to_string()
            }
        },
        None => {
            let prm = prompt.ok_or("prompt is required")?;
            clip_utf8_bytes(prm, MAX_OBJECTIVE_BYTES)
        }
    };
    let context = match optional_text(value, "context") {
        Some(text) => {
            if text.len() > MAX_CONTEXT_BYTES {
                return Err("brief field is too long");
            }
            text.to_string()
        }
        None => match prompt {
            Some(prm) if prm.len() > objective.len() => clip_utf8_bytes(prm, MAX_CONTEXT_BYTES),
            _ => String::new(),
        },
    };
    let output_format = optional_text(value, "output_format")
        .unwrap_or("A short report.")
        .to_string();
    let definition_of_done = optional_text(value, "definition_of_done")
        .unwrap_or(DEFAULT_DEFINITION_OF_DONE)
        .to_string();
    let scope = string_list(value, "scope")?;
    let scope = if scope.is_empty() {
        vec![".".to_string()]
    } else {
        scope
    };
    let depends_on = string_list(value, "depends_on").unwrap_or_default();
    let dependency = match value.get("dependency") {
        None if !depends_on.is_empty() => Dependency::Dependent,
        None => Dependency::Independent,
        Some(raw) => {
            let text = raw
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or("dependency must be independent or dependent")?;
            Dependency::parse(text).ok_or("dependency must be independent or dependent")?
        }
    };
    let worktree = match value.get("worktree") {
        None => WorktreeMode::Shared,
        Some(raw) => {
            let text = raw
                .as_str()
                .ok_or("worktree must be 'shared', 'isolated', or a safe branch slug")?;
            WorktreeMode::parse(text)?
        }
    };
    let supplied = string_list(value, "allowed_tools").unwrap_or_default();
    let launch = role.launch();
    let spec = role.spec();
    let lua_tools = policy.role(role.as_str()).map(|overlay| &overlay.tools);
    let in_ceiling = |name: &str| {
        if launch.tools.is_empty() {
            spec.tools.single_attended.allows(name)
        } else {
            launch.tools.contains(&name)
        }
    };
    let allowed_tools: Vec<String> = if supplied.is_empty() {
        match lua_tools {
            Some(tools) => {
                let kept: Vec<String> = tools
                    .iter()
                    .filter(|name| in_ceiling(name))
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    return Err(role_tools_error(role));
                }
                kept
            }
            None => launch
                .tools
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
        }
    } else {
        let kept: Vec<String> = supplied
            .into_iter()
            .filter(|name| {
                let in_lua = lua_tools
                    .map(|tools| tools.iter().any(|tool| tool == name))
                    .unwrap_or(true);
                in_ceiling(name) && in_lua
            })
            .collect();
        if kept.is_empty() {
            return Err(role_tools_error(role));
        }
        kept
    };
    match dependency {
        Dependency::Independent if !depends_on.is_empty() => {
            return Err("an independent task waits on nothing");
        }
        Dependency::Dependent if depends_on.is_empty() => {
            return Err("a dependent task names the tasks it waits on");
        }
        _ => {}
    }
    if objective.len() > 4_096
        || output_format.len() > 1_024
        || definition_of_done.len() > 1_024
        || label.chars().count() > 32
    {
        return Err("brief field is too long");
    }
    Ok(Brief {
        label: label.to_string(),
        role,
        objective: objective.to_string(),
        context: context.to_string(),
        scope: scope
            .into_iter()
            .map(|item| clip_chars(&item, MAX_SCOPE_CHARS))
            .collect(),
        allowed_tools,
        output_format: output_format.to_string(),
        definition_of_done: definition_of_done.to_string(),
        dependency,
        depends_on,
        worktree,
    })
}

/// Where one child runs.
pub(crate) struct ChildPlace {
    pub(crate) worktree: String,
    pub(crate) branch: String,
    pub(crate) worktree_key: Option<String>,
    pub(crate) needs_worktree: bool,
}

pub(super) fn settle_coding(run: &mut SwarmRun, updated_task_id: &str, limits: &SwarmLimits) {
    let implementers: Vec<String> = run
        .tasks
        .iter()
        .filter(|task| task.brief.role.spec().awaits_verify)
        .map(|task| task.id.clone())
        .collect();
    // Pre-compute how many implementers each judge covers so multi-impl wave
    // failures escalate directly to the Lead instead of retrying every sibling.
    let judge_coverage: Vec<(String, usize)> = run
        .tasks
        .iter()
        .filter(|task| is_judge(task.brief.role))
        .map(|judge| {
            let count = run
                .tasks
                .iter()
                .filter(|other| {
                    other.brief.role.spec().awaits_verify
                        && judge
                            .brief
                            .depends_on
                            .iter()
                            .any(|dep| names_task(other, dep))
                })
                .count();
            (judge.id.clone(), count)
        })
        .collect();
    for id in implementers {
        let named = run.tasks.iter().find(|task| task.id == id).map(|task| {
            (
                task.id.clone(),
                task.brief.label.clone(),
                task.agent_id.clone(),
            )
        });
        let judge_stuck = named.as_ref().is_some_and(|(task_id, label, agent_id)| {
            run.tasks.iter().any(|task| {
                is_stuck_judge(task)
                    && task
                        .brief
                        .depends_on
                        .iter()
                        .any(|dep| names_saved(task_id, label, agent_id, dep))
            })
        });
        let judges: Vec<(Role, TaskStatus, String, u32, u32, usize)> = run
            .tasks
            .iter()
            .filter(|task| {
                let Some((task_id, label, agent_id)) = &named else {
                    return false;
                };
                task.brief
                    .depends_on
                    .iter()
                    .any(|dep| names_saved(task_id, label, agent_id, dep))
            })
            .filter(|task| is_judge(task.brief.role))
            .map(|task| {
                let covered = judge_coverage
                    .iter()
                    .find(|(jid, _)| jid == &task.id)
                    .map(|(_, count)| *count)
                    .unwrap_or(1);
                (
                    task.brief.role,
                    task.status,
                    task.failure.clone(),
                    task.steps,
                    task.tokens,
                    covered,
                )
            })
            .collect();
        let tester_ok = judges.iter().any(|(role, status, _, _, _, _)| {
            role.spec().done_check == DoneCheck::ShellOk && *status == TaskStatus::Verified
        });
        let reviewer_ok = judges.iter().any(|(role, status, _, _, _, _)| {
            role.spec().done_check == DoneCheck::VerdictAccept && *status == TaskStatus::Verified
        });
        let judge_cancelled = judges.iter().any(|(_, status, failure, _, _, _)| {
            *status == TaskStatus::Stopped && failure.trim() == "cancelled"
        });
        let judge_failed = judges.iter().any(|(_, status, failure, _, _, _)| {
            *status == TaskStatus::Failed
                || (*status == TaskStatus::Stopped && failure.trim() != "cancelled")
        });
        let judge_submit_rejected = judges
            .iter()
            .find(|(_, status, failure, steps, tokens, _)| {
                *status == TaskStatus::Failed && is_submit_rejection(*steps, *tokens, failure)
            });
        let multi_impl_failure = judges.iter().any(|(_, status, failure, _, _, covered)| {
            *covered > 1
                && (*status == TaskStatus::Failed
                    || (*status == TaskStatus::Stopped && failure.trim() != "cancelled"))
        });
        // A sibling judge can still be in the worktree. Retry only after it settles.
        let judge_running = judges
            .iter()
            .any(|(_, status, _, _, _, _)| *status == TaskStatus::Running);
        let submit_reject_msg =
            judge_submit_rejected.map(|(_, _, failure, _, _, _)| failure.clone());
        let Some(task) = run.tasks.iter_mut().find(|task| task.id == id) else {
            continue;
        };
        if task.status == TaskStatus::Failed {
            if task.id == updated_task_id && !task.failure.starts_with(LOOPED_PREFIX) {
                let failure = task.failure.clone();
                retry_implementer(task, &failure, limits);
            }
            continue;
        }
        if tester_ok && reviewer_ok && task.status == TaskStatus::AwaitingVerify {
            task.status = TaskStatus::Verified;
            task.consecutive_same_failure = 0;
            task.last_failure_key.clear();
            continue;
        }
        if judge_cancelled && !judge_running {
            continue;
        }
        if judge_failed && !judge_running && task.status == TaskStatus::AwaitingVerify {
            if let Some(reason) = submit_reject_msg {
                task.status = TaskStatus::Failed;
                task.failure = format!("judge rejected before running: {reason}");
                continue;
            }
            let failure = judges
                .iter()
                .filter(|(_, status, failure, _, _, _)| {
                    *status == TaskStatus::Failed
                        || (*status == TaskStatus::Stopped && failure.trim() != "cancelled")
                })
                .map(|(_, _, failure, _, _, _)| failure.clone())
                .collect::<Vec<_>>()
                .join("\n");
            if multi_impl_failure || judge_stuck {
                task.status = TaskStatus::Failed;
                task.failure = failure;
            } else {
                retry_rejected(task, &failure, limits);
            }
        }
    }
    fail_dependents_of_failed_tasks(run);
    let has_cancelled = run.tasks.iter().any(|task| {
        task.status == TaskStatus::Stopped
            && (task.failure.trim() == "cancelled" || task.result.trim() == "cancelled")
    });
    let stopped_other = run
        .tasks
        .iter()
        .find(|task| task.status == TaskStatus::Stopped);
    if has_cancelled {
        run.status = RunStatus::Stopped;
        if run.report.is_empty() {
            run.report = "Stopped: cancelled.".to_string();
        }
    } else if let Some(task) = stopped_other {
        run.status = RunStatus::Stopped;
        if run.report.is_empty() {
            let raw = if task.failure.is_empty() {
                task.result.as_str()
            } else {
                task.failure.as_str()
            };
            let clipped = clip_chars_ellipsis(raw.trim(), MAX_STOP_REASON_CHARS);
            run.report = format!("Stopped: retry cap. {clipped}");
        }
    }
    reset_judges(run);
}

#[derive(Serialize, Deserialize)]
pub(super) struct LeaseFile {
    pub(super) owner: String,
    pub(super) expires_unix: u64,
}

pub(crate) struct Worktree {
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
}

pub(super) fn repo_slug(canonical_repo: &Path) -> String {
    let raw_name = canonical_repo
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let sanitized: String = raw_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(|ch| ch == '_' || ch == '-');
    let stem: String = if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.chars().take(24).collect()
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical_repo.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{stem}-{:08x}", (hash as u32))
}
