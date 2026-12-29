use super::*;

#[test]
fn a_task_id_resolves_to_the_current_agent() {
    let mut run = new_run("run".to_string(), "look");
    run.tasks
        .push(task("task-1", Role::Explorer, Dependency::Independent, &[]));
    assert_eq!(lookup_agent_id(&run, "task-1"), "task-1");
    run.tasks[0].agent_id = "agent-9".to_string();
    assert_eq!(lookup_agent_id(&run, "task-1"), "agent-9");
    assert_eq!(lookup_agent_id(&run, "agent-9"), "agent-9");
}

#[test]
fn a_full_step_budget_does_not_stop_the_run() {
    let limits = SwarmLimits {
        task_max_steps: 32,
        ..SwarmLimits::default()
    };
    let mut run = new_run("run".to_string(), "look");
    run.tasks
        .push(task("a", Role::Explorer, Dependency::Independent, &[]));
    run.tasks
        .push(task("b", Role::Explorer, Dependency::Independent, &[]));
    let effect = apply_report(
        &mut run,
        "a",
        &ChildReport {
            outcome: ChildOutcome::Completed,
            text: "done: yes".to_string(),
            tools: vec!["read".to_string()],
            shell_ok: false,
            shell_failed: false,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 5,
            steps: 32,
        },
        &limits,
    );
    assert!(matches!(effect, GateEffect::Continue));
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Verified);
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
}

#[test]
fn a_failed_start_fails_the_waiting_dependent() {
    let mut run = new_run("run".to_string(), "copy");
    run.tasks.push(task(
        "writer",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks.push(task(
        "copier",
        Role::Generic,
        Dependency::Dependent,
        &["writer"],
    ));
    fail_unstarted(
        &mut run,
        &["writer".to_string()],
        "workspace is not a git root",
    );
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[1].status, TaskStatus::Failed);
    assert_eq!(run.tasks[1].failure, "workspace is not a git root");
}

#[test]
fn git_error_message_redacts_and_bounds_stderr() {
    let noisy = format!(
        "fatal: could not read https://user:secretpass@example.com/repo.git token=ghp_12345678901234567890123456 {}",
        "x".repeat(500)
    );
    let msg = git_error_message("git worktree add failed", noisy.as_bytes());
    assert!(msg.starts_with("git worktree add failed: "), "{msg}");
    assert!(!msg.contains("secretpass"), "{msg}");
    assert!(!msg.contains("ghp_12345678901234567890123456"), "{msg}");
    assert!(msg.len() <= "git worktree add failed: ".len() + MAX_GIT_ERROR_BYTES);
}
