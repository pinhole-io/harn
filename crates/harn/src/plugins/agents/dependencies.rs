//! Checks for the `depends_on` entries of newly spawned swarm tasks.
//!
//! The queue waits without limit on a dependency that can never finish, so a
//! spawn must name real tasks and must not form a cycle.

use super::swarm::{SwarmRun, SwarmTask, TaskStatus, is_judge, names_task};

pub(super) const UNKNOWN_DEPENDENCY: &str =
    "depends_on names no task in this run or this spawn. Use a task id or label";
pub(super) const FAILED_DEPENDENCY: &str =
    "depends_on names a failed task. Spawn that work again or wait on another task";
pub(super) const DEPENDENCY_CYCLE: &str =
    "depends_on forms a cycle. Each task must wait on earlier work";

/// Store each `depends_on` entry of the `new_ids` tasks as a task id.
///
/// A task id outlives the agent id, which a retry clears.
pub(super) fn bind(run: &mut SwarmRun, new_ids: &[String]) -> Result<(), &'static str> {
    let new: Vec<usize> = run
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| new_ids.contains(&task.id))
        .map(|(index, _)| index)
        .collect();
    for &index in &new {
        let mut bound: Vec<String> = Vec::with_capacity(run.tasks[index].brief.depends_on.len());
        for token in &run.tasks[index].brief.depends_on {
            let target = resolve(&run.tasks, token).ok_or(UNKNOWN_DEPENDENCY)?;
            if matches!(target.status, TaskStatus::Failed | TaskStatus::Stopped) {
                return Err(FAILED_DEPENDENCY);
            }
            if !bound.contains(&target.id) {
                bound.push(target.id.clone());
            }
        }
        run.tasks[index].brief.depends_on = bound;
    }
    let waits: Vec<Vec<usize>> = run
        .tasks
        .iter()
        .map(|task| waits_for(&run.tasks, task))
        .collect();
    if new.iter().any(|&start| reaches(&waits, start)) {
        return Err(DEPENDENCY_CYCLE);
    }
    Ok(())
}

/// The task that `token` names. The newest task with a reused label wins.
fn resolve<'a>(tasks: &'a [SwarmTask], token: &str) -> Option<&'a SwarmTask> {
    tasks
        .iter()
        .find(|task| task.id == token || (!task.agent_id.is_empty() && task.agent_id == token))
        .or_else(|| tasks.iter().rev().find(|task| task.brief.label == token))
}

/// Indexes of the open tasks that must finish before `task` starts.
fn waits_for(tasks: &[SwarmTask], task: &SwarmTask) -> Vec<usize> {
    let mut waits = Vec::new();
    for token in &task.brief.depends_on {
        let Some(index) = resolve(tasks, token)
            .and_then(|target| tasks.iter().position(|other| other.id == target.id))
        else {
            continue;
        };
        let target = &tasks[index];
        if target.status.terminal() {
            continue;
        }
        waits.push(index);
        // An implementer waits until its implementer predecessor is verified.
        if task.brief.role.spec().awaits_verify && target.brief.role.spec().awaits_verify {
            waits.extend(tasks.iter().enumerate().filter_map(|(judge_index, judge)| {
                (is_judge(judge.brief.role)
                    && !judge.status.terminal()
                    && judge
                        .brief
                        .depends_on
                        .iter()
                        .any(|dep| names_task(target, dep)))
                .then_some(judge_index)
            }));
        }
    }
    waits
}

/// True when following `waits` from `start` returns to `start`.
fn reaches(waits: &[Vec<usize>], start: usize) -> bool {
    let mut seen = vec![false; waits.len()];
    let mut stack = waits[start].clone();
    while let Some(index) = stack.pop() {
        if index == start {
            return true;
        }
        if !std::mem::replace(&mut seen[index], true) {
            stack.extend(&waits[index]);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agents::swarm::{Brief, Dependency, Role, WorktreeMode, new_run, new_task};

    fn task(id: &str, role: Role, deps: &[&str]) -> SwarmTask {
        new_task(
            id.to_string(),
            Brief {
                label: id.to_uppercase(),
                role,
                objective: "Do the task.".to_string(),
                context: String::new(),
                scope: vec![".".to_string()],
                allowed_tools: Vec::new(),
                output_format: "text".to_string(),
                definition_of_done: "done".to_string(),
                dependency: if deps.is_empty() {
                    Dependency::Independent
                } else {
                    Dependency::Dependent
                },
                depends_on: deps.iter().map(|dep| (*dep).to_string()).collect(),
                worktree: WorktreeMode::Shared,
            },
        )
    }

    fn bind_all(tasks: Vec<SwarmTask>) -> Result<SwarmRun, &'static str> {
        let mut run = new_run("run".to_string(), "request");
        run.tasks = tasks;
        let ids: Vec<String> = run.tasks.iter().map(|task| task.id.clone()).collect();
        bind(&mut run, &ids).map(|()| run)
    }

    #[test]
    fn a_chain_with_judges_binds_to_task_ids() {
        let run = bind_all(vec![
            task("a", Role::Implementer, &[]),
            task("b", Role::Implementer, &["A"]),
            task("t", Role::Tester, &["A", "a"]),
            task("r", Role::Reviewer, &["A", "T"]),
            task("u", Role::Tester, &["B"]),
        ])
        .unwrap_or_else(|error| panic!("bind: {error}"));
        assert_eq!(run.tasks[2].brief.depends_on, vec!["a"]);
        assert_eq!(run.tasks[3].brief.depends_on, vec!["a", "t"]);
    }

    #[test]
    fn a_judge_cannot_wait_on_a_later_implementer() {
        let result = bind_all(vec![
            task("a", Role::Implementer, &[]),
            task("b", Role::Implementer, &["a"]),
            task("t", Role::Tester, &["a", "b"]),
        ]);
        assert_eq!(result.err(), Some(DEPENDENCY_CYCLE));
    }

    #[test]
    fn a_failed_predecessor_is_refused() {
        let mut run = new_run("run".to_string(), "request");
        let mut failed = task("a", Role::Generic, &[]);
        failed.status = TaskStatus::Failed;
        run.tasks = vec![failed, task("b", Role::Generic, &["a"])];
        assert_eq!(bind(&mut run, &["b".to_string()]), Err(FAILED_DEPENDENCY));
    }

    #[test]
    fn a_reused_label_names_the_newest_task() {
        let mut run = new_run("run".to_string(), "request");
        let mut old = task("old", Role::Generic, &[]);
        old.brief.label = "Build".to_string();
        old.status = TaskStatus::Failed;
        let mut new = task("new", Role::Generic, &[]);
        new.brief.label = "Build".to_string();
        run.tasks = vec![old, new, task("next", Role::Generic, &["Build"])];
        bind(&mut run, &["new".to_string(), "next".to_string()])
            .unwrap_or_else(|error| panic!("bind: {error}"));
        assert_eq!(run.tasks[2].brief.depends_on, vec!["new"]);
    }
}
