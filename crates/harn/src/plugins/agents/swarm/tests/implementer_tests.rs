use super::*;

#[test]
fn implementer_is_done_only_after_tester_and_reviewer() {
    let limits = SwarmLimits {
        task_retries: 1,
        ..SwarmLimits::default()
    };
    let mut run = new_run("run".to_string(), "fix");
    run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks
        .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
    run.tasks.push(task(
        "rev",
        Role::Reviewer,
        Dependency::Dependent,
        &["impl"],
    ));
    let wrote = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "edited the parser".to_string(),
        tools: vec!["write".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 10,
        steps: 1,
    };
    assert!(matches!(
        apply_report(&mut run, "impl", &wrote, &limits),
        GateEffect::Continue
    ));
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
    let pushed = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "edited the parser".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: false,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "impl", &pushed, &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
    let failed = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "tests failed".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: false,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "test", &failed, &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].retries, 1);
    run.tasks[0].status = TaskStatus::AwaitingVerify;
    let tested = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "tests passed\nverdict: accept".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: true,
        shell_failed: false,
        last_shell_ok: true,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "test", &tested, &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
    let rejected = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "verdict: reject".to_string(),
        tools: vec!["read".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "rev", &rejected, &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.status, RunStatus::Active);
    assert!(run.tasks[0].failure.contains("verdict: reject"));
}

#[test]
fn a_judge_reviewer_reject_retries_the_implementer() {
    let limits = SwarmLimits {
        task_retries: 2,
        ..SwarmLimits::default()
    };
    let mut run = new_run("run".to_string(), "fix");
    run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks
        .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
    run.tasks.push(task(
        "rev",
        Role::Reviewer,
        Dependency::Dependent,
        &["impl"],
    ));
    apply_report(
        &mut run,
        "impl",
        &ChildReport {
            outcome: ChildOutcome::Completed,
            text: "edited the parser".to_string(),
            tools: vec!["write".to_string()],
            shell_ok: false,
            shell_failed: false,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 4,
            steps: 1,
        },
        &limits,
    );
    apply_report(
        &mut run,
        "test",
        &ChildReport {
            outcome: ChildOutcome::Completed,
            text: "tests passed\nverdict: accept".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: true,
            shell_failed: false,
            last_shell_ok: true,
            shell_failures: Vec::new(),
            prompt_tokens: 4,
            steps: 1,
        },
        &limits,
    );
    apply_report(&mut run, "rev", &review_report("verdict: reject"), &limits);
    assert_eq!(run.tasks[2].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].retries, 1);
}

#[test]
fn cancelled_and_failed_implementers_never_enter_awaiting_verify() {
    let limits = SwarmLimits::default();
    let mut cancelled_run = new_run("run-cancel".to_string(), "edit");
    cancelled_run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    let effect = apply_report(
        &mut cancelled_run,
        "impl",
        &ChildReport {
            outcome: ChildOutcome::Cancelled,
            text: "cancelled".to_string(),
            tools: Vec::new(),
            shell_ok: false,
            shell_failed: true,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 0,
            steps: 0,
        },
        &limits,
    );
    assert!(matches!(effect, GateEffect::Stopped { .. }));
    assert_eq!(cancelled_run.tasks[0].status, TaskStatus::Stopped);
    assert_eq!(cancelled_run.status, RunStatus::Stopped);

    let mut failed_run = new_run("run-fail".to_string(), "edit");
    failed_run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    apply_report(
        &mut failed_run,
        "impl",
        &ChildReport {
            outcome: ChildOutcome::Failed,
            text: "provider error".to_string(),
            tools: Vec::new(),
            shell_ok: false,
            shell_failed: true,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 0,
            steps: 0,
        },
        &limits,
    );
    assert_ne!(failed_run.tasks[0].status, TaskStatus::AwaitingVerify);
    assert_eq!(failed_run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(failed_run.tasks[0].retries, 1);

    let mut timed_out_run = new_run("run-timeout".to_string(), "edit");
    timed_out_run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    apply_report(
        &mut timed_out_run,
        "impl",
        &ChildReport {
            outcome: ChildOutcome::TimedOut,
            text: "agent timed out".to_string(),
            tools: Vec::new(),
            shell_ok: false,
            shell_failed: true,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 0,
            steps: 0,
        },
        &SwarmLimits {
            task_retries: 0,
            ..limits
        },
    );
    assert_eq!(timed_out_run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(timed_out_run.status, RunStatus::Active);
}

#[test]
fn dependent_implementer_waits_for_verified_upstream_and_does_not_auto_verify_it() {
    let limits = SwarmLimits::default();
    let mut run = new_run("run".to_string(), "pair");
    run.tasks.push(task(
        "parse",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks.push(task(
        "format",
        Role::Implementer,
        Dependency::Dependent,
        &["parse"],
    ));
    run.tasks.push(task(
        "test",
        Role::Tester,
        Dependency::Dependent,
        &["format"],
    ));
    run.tasks.push(task(
        "rev",
        Role::Reviewer,
        Dependency::Dependent,
        &["format"],
    ));
    run.tasks[0].branch = "harn/parse".to_string();
    run.tasks[1].branch = "harn/format".to_string();
    run.tasks[0].status = TaskStatus::AwaitingVerify;
    assert!(ready_ids(&run, 4).is_empty());
    run.tasks[0].status = TaskStatus::Verified;
    assert_eq!(ready_ids(&run, 4), vec!["format".to_string()]);

    run.tasks[0].status = TaskStatus::AwaitingVerify;
    run.tasks[1].status = TaskStatus::AwaitingVerify;
    let tested = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "tests passed\nverdict: accept".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: true,
        shell_failed: false,
        last_shell_ok: true,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    let accepted = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "verdict: accept".to_string(),
        tools: vec!["read".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "test", &tested, &limits);
    apply_report(&mut run, "rev", &accepted, &limits);
    assert_eq!(run.tasks[1].status, TaskStatus::Verified);
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
}

#[test]
fn reviewer_accept_verifies_the_implementer() {
    let limits = SwarmLimits::default();
    let mut run = new_run("run".to_string(), "fix");
    run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks[0].status = TaskStatus::AwaitingVerify;
    run.tasks
        .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
    run.tasks.push(task(
        "rev",
        Role::Reviewer,
        Dependency::Dependent,
        &["impl"],
    ));
    apply_report(
        &mut run,
        "test",
        &ChildReport {
            outcome: ChildOutcome::Completed,
            text: "ok\nverdict: accept".to_string(),
            tools: vec!["shell".to_string()],
            shell_ok: true,
            shell_failed: false,
            last_shell_ok: true,
            shell_failures: Vec::new(),
            prompt_tokens: 1,
            steps: 1,
        },
        &limits,
    );
    apply_report(
        &mut run,
        "rev",
        &ChildReport {
            outcome: ChildOutcome::Completed,
            text: "looks right\nverdict: accept".to_string(),
            tools: vec!["read".to_string()],
            shell_ok: false,
            shell_failed: false,
            last_shell_ok: false,
            shell_failures: Vec::new(),
            prompt_tokens: 1,
            steps: 1,
        },
        &limits,
    );
    assert_eq!(run.tasks[0].status, TaskStatus::Verified);
    assert_eq!(run.status, RunStatus::Done);
}
