use super::*;

#[test]
fn retry_cap_report_names_reviewer_reject_without_dumping_implementer_result() {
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
    let dump = "IMPLEMENTER_DUMP_MARKER";
    let wrote = ChildReport {
        outcome: ChildOutcome::Completed,
        text: dump.to_string(),
        tools: vec!["write".to_string()],
        shell_ok: true,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 10,
        steps: 1,
    };
    apply_report(&mut run, "impl", &wrote, &limits);
    run.tasks[0].retries = 1;
    let tested = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "ok\nverdict: accept".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: true,
        shell_failed: false,
        last_shell_ok: true,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "test", &tested, &limits);
    let rejected = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "Missing diff excerpt.\nverdict: reject".to_string(),
        tools: vec!["read".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    };
    apply_report(&mut run, "rev", &rejected, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert!(
        run.tasks[0].failure.contains("reviewer rejected"),
        "{}",
        run.tasks[0].failure
    );
    assert!(
        run.tasks[0].failure.contains("unmerged"),
        "{}",
        run.tasks[0].failure
    );
    assert!(
        run.tasks[0].failure.contains("verdict: reject"),
        "{}",
        run.tasks[0].failure
    );
    assert!(
        !run.tasks[0].failure.contains(dump),
        "{}",
        run.tasks[0].failure
    );
}

#[test]
fn chunk_scope_for_role_allows_missing_safe_implementer_paths_only() {
    let work = std::env::temp_dir().join(format!("harn-missing-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap_or_else(|error| panic!("workspace: {error:?}"));

    assert!(chunk_scope_for_role(&work, "scripts/", Role::Implementer).is_ok());
    assert!(chunk_scope_for_role(&work, "fixtures/a/", Role::Implementer).is_ok());
    assert!(chunk_scope_for_role(&work, "fixtures/a/a01.json", Role::Implementer).is_ok());
    assert_eq!(
        chunk_scope_for_role(&work, "scripts/", Role::Explorer),
        Err(CHUNK_SCOPE)
    );
    assert_eq!(
        chunk_scope_for_role(
            &work,
            "Interpret only the user input and conversation context",
            Role::Implementer,
        ),
        Err(CHUNK_SCOPE)
    );
    assert_eq!(
        chunk_scope_for_role(&work, ".git/config", Role::Implementer),
        Err(CHUNK_SCOPE)
    );
    assert_eq!(
        chunk_scope_for_role(&work, "../escape", Role::Implementer),
        Err(CHUNK_SCOPE)
    );
    assert_eq!(
        chunk_scope_for_role(&work, "src/*.rs", Role::Implementer),
        Err(CHUNK_SCOPE)
    );
    assert!(!scopes_overlap(
        &["fixtures/a/".to_string()],
        &["fixtures/b/".to_string()],
    ));
    assert!(scopes_overlap(
        &["fixtures/".to_string()],
        &["fixtures/a/".to_string()],
    ));

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn terminal_failed_implementer_fails_pending_dependents_only() {
    let limits = SwarmLimits {
        task_retries: 0,
        ..SwarmLimits::default()
    };
    let mut run = new_run("run-deps".to_string(), "fix");
    run.tasks
        .push(task("a", Role::Implementer, Dependency::Independent, &[]));
    run.tasks
        .push(task("b", Role::Implementer, Dependency::Dependent, &["a"]));
    run.tasks
        .push(task("c", Role::Implementer, Dependency::Independent, &[]));
    let fail = ChildReport {
        outcome: ChildOutcome::Failed,
        text: "compile error".to_string(),
        tools: Vec::new(),
        shell_ok: false,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 1,
        steps: 1,
    };
    apply_report(&mut run, "a", &fail, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[1].status, TaskStatus::Failed);
    assert!(
        run.tasks[1]
            .failure
            .contains("blocked by failed dependency Task"),
        "{}",
        run.tasks[1].failure
    );
    assert_eq!(run.tasks[2].status, TaskStatus::Pending);
}

#[test]
fn zero_step_judge_submit_rejection_does_not_retry_implementer() {
    let limits = SwarmLimits::default();
    let mut run = new_run("run-rej".to_string(), "feature");
    let mut imp = task("impl-a", Role::Implementer, Dependency::Independent, &[]);
    imp.status = TaskStatus::AwaitingVerify;
    let reviewer = task("r1", Role::Reviewer, Dependency::Dependent, &["impl-a"]);
    run.tasks = vec![imp, reviewer];
    let rejected = ChildReport {
        outcome: ChildOutcome::Failed,
        text: "child turn was rejected: prompt exceeds 16384 bytes".to_string(),
        tools: Vec::new(),
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 0,
        steps: 0,
    };
    apply_report(&mut run, "r1", &rejected, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[0].retries, 0);
    assert!(
        run.tasks[0]
            .failure
            .contains("judge rejected before running"),
        "{}",
        run.tasks[0].failure
    );
}

fn implementer_report(tools: &[&str]) -> ChildReport {
    ChildReport {
        outcome: ChildOutcome::Completed,
        text: "checked the wiring".to_string(),
        tools: tools.iter().map(|name| (*name).to_string()).collect(),
        shell_ok: true,
        shell_failed: false,
        last_shell_ok: true,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    }
}

fn judged_run() -> SwarmRun {
    let mut run = new_run("run-idle".to_string(), "fix");
    run.tasks.push(task(
        "impl",
        Role::Implementer,
        Dependency::Independent,
        &[],
    ));
    run.tasks
        .push(task("test", Role::Tester, Dependency::Dependent, &["impl"]));
    run
}

fn reject_attempt(run: &mut SwarmRun, tools: &[&str], reason: &str, limits: &SwarmLimits) {
    apply_report(run, "impl", &implementer_report(tools), limits);
    let mut rejected = implementer_report(&["shell"]);
    rejected.text = format!("{reason}\nverdict: reject");
    apply_report(run, "test", &rejected, limits);
}

#[test]
fn two_idle_retries_stop_the_implementer() {
    let limits = SwarmLimits::default();
    let mut run = judged_run();
    reject_attempt(&mut run, &["write"], "first rejection", &limits);
    reject_attempt(&mut run, &["read", "shell"], "second rejection", &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].retries, 2);

    reject_attempt(&mut run, &["read", "shell"], "third rejection", &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[0].retries, 2);
    assert!(
        run.tasks[0].failure.contains("third rejection"),
        "{}",
        run.tasks[0].failure
    );
}

#[test]
fn an_edit_resets_the_idle_retry_count() {
    let limits = SwarmLimits::default();
    let mut run = judged_run();
    reject_attempt(&mut run, &["write"], "first rejection", &limits);
    reject_attempt(&mut run, &["read"], "second rejection", &limits);
    reject_attempt(&mut run, &["apply_patch"], "third rejection", &limits);
    reject_attempt(&mut run, &["read"], "fourth rejection", &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].retries, 4);
}

#[test]
fn a_reset_judge_drops_its_old_failure() {
    let limits = SwarmLimits::default();
    let mut run = judged_run();
    reject_attempt(&mut run, &["write"], "first rejection", &limits);
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    assert!(run.tasks[1].failure.is_empty(), "{}", run.tasks[1].failure);
    assert!(run.tasks[0].failure.contains("first rejection"));
}

#[test]
fn a_retry_prompt_carries_the_earlier_result() {
    let limits = SwarmLimits::default();
    let mut run = judged_run();
    reject_attempt(&mut run, &["write"], "first rejection", &limits);
    let prompt = child_prompt(&run, &run.tasks[0], &harn_lua::PolicySpec::default());
    assert!(prompt.contains("checked the wiring"), "{prompt}");
    assert!(prompt.contains("one-time steps"), "{prompt}");
}
