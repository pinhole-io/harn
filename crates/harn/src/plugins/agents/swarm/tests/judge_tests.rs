use super::*;

#[test]
fn a_spawn_id_dependency_starts_and_verifies_the_judges() {
    let limits = SwarmLimits {
        task_retries: 1,
        ..SwarmLimits::default()
    };
    let mut run = new_run("run".to_string(), "fix");
    let mut writer = task("impl", Role::Implementer, Dependency::Independent, &[]);
    writer.status = TaskStatus::AwaitingVerify;
    writer.agent_id = "agent-1".to_string();
    run.tasks.push(writer);
    run.tasks.push(task(
        "test",
        Role::Tester,
        Dependency::Dependent,
        &["agent-1"],
    ));
    run.tasks.push(task(
        "rev",
        Role::Reviewer,
        Dependency::Dependent,
        &["agent-1"],
    ));
    assert_eq!(
        ready_ids(&run, 4),
        vec!["test".to_string(), "rev".to_string()]
    );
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
    assert!(run.tasks[0].agent_id.is_empty());
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    run.tasks[0].status = TaskStatus::AwaitingVerify;
    run.tasks[0].agent_id = "agent-1".to_string();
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
    apply_report(&mut run, "rev", &accepted, &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Verified);
}

#[test]
fn branch_diff_context_supplies_stat_and_excerpt_to_judges() {
    let sandbox = std::env::temp_dir().join(format!("harn-diff-ctx-{}", unix_now()));
    let repo = sandbox.join("repo");
    let _ = fs::remove_dir_all(&sandbox);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    let git = |dir: &Path, args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&repo, &["init", "-q", "-b", "dev"]);
    fs::write(repo.join("lib.rs"), "pub fn one() -> i32 { 1 }\n")
        .unwrap_or_else(|error| panic!("write: {error:?}"));
    git(&repo, &["add", "lib.rs"]);
    git(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );

    let tree = add_worktree(&repo, "t1").unwrap_or_else(|error| panic!("wt: {error:?}"));
    fs::write(tree.path.join("lib.rs"), "pub fn one() -> i32 { 2 }\n")
        .unwrap_or_else(|error| panic!("edit: {error:?}"));
    git(&tree.path, &["add", "lib.rs"]);
    git(
        &tree.path,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-q",
            "-m",
            "change",
        ],
    );

    let rev = branch_diff_context(&repo, &tree.branch, Role::Reviewer);
    assert!(rev.contains("Branch diff summary."), "{rev}");
    assert!(rev.contains("Branch diff excerpt."), "{rev}");
    assert!(rev.contains("lib.rs"), "{rev}");
    assert!(rev.contains("+pub fn one() -> i32 { 2 }"), "{rev}");

    let tester = branch_diff_context(&repo, &tree.branch, Role::Tester);
    assert!(tester.contains("Branch diff summary."), "{tester}");
    assert!(!tester.contains("Branch diff excerpt."), "{tester}");

    let impl_ctx = branch_diff_context(&repo, &tree.branch, Role::Implementer);
    assert!(impl_ctx.is_empty());

    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn a_cancelled_judge_stops_with_cancelled_not_retry_cap() {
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
    let wrote = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "Full implementer writeup that should not become the cancel report.".to_string(),
        tools: vec!["write".to_string()],
        shell_ok: true,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 10,
        steps: 1,
    };
    apply_report(&mut run, "impl", &wrote, &limits);
    run.tasks[0].retries = 2;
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
    let cancelled = ChildReport {
        outcome: ChildOutcome::Cancelled,
        text: "cancelled".to_string(),
        tools: Vec::new(),
        shell_ok: false,
        shell_failed: true,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 0,
        steps: 0,
    };
    apply_report(&mut run, "rev", &cancelled, &limits);
    assert_eq!(run.status, RunStatus::Stopped);
    assert_eq!(run.report, "Stopped: cancelled.");
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
}

fn tester_report(text: &str, last_shell_ok: bool) -> ChildReport {
    ChildReport {
        outcome: ChildOutcome::Completed,
        text: text.to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: true,
        shell_failed: !last_shell_ok,
        last_shell_ok,
        shell_failures: if last_shell_ok {
            Vec::new()
        } else {
            vec!["git status: exit 128".to_string()]
        },
        prompt_tokens: 4,
        steps: 2,
    }
}

fn awaiting_run() -> SwarmRun {
    let mut run = new_run("run-inconclusive".to_string(), "reset db");
    let mut writer = task("impl", Role::Implementer, Dependency::Independent, &[]);
    writer.status = TaskStatus::AwaitingVerify;
    writer.result = "rebuilt the database".to_string();
    run.tasks = vec![
        writer,
        task("test", Role::Tester, Dependency::Dependent, &["impl"]),
        task(
            "rev",
            Role::Reviewer,
            Dependency::Dependent,
            &["impl", "test"],
        ),
    ];
    run
}

#[test]
fn an_inconclusive_tester_reruns_without_retrying_the_implementer() {
    let limits = SwarmLimits::default();
    let mut run = awaiting_run();
    apply_report(
        &mut run,
        "test",
        &tester_report("checks pass\nverdict: accept", false),
        &limits,
    );
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
    assert_eq!(run.tasks[0].retries, 0);
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    assert_eq!(run.tasks[1].retries, 1);
    assert!(run.tasks[1].failure.contains("git status: exit 128"));
    assert_eq!(ready_ids(&run, 4), vec!["test".to_string()]);

    apply_report(
        &mut run,
        "test",
        &tester_report("checks pass\nverdict: accept", true),
        &limits,
    );
    assert_eq!(run.tasks[1].status, TaskStatus::Verified);
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
}

#[test]
fn a_second_inconclusive_tester_fails_the_implementer() {
    let limits = SwarmLimits::default();
    let mut run = awaiting_run();
    let inconclusive = tester_report("checks pass\nverdict: accept", false);
    apply_report(&mut run, "test", &inconclusive, &limits);
    apply_report(&mut run, "test", &inconclusive, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[0].retries, 0);
    assert!(run.tasks[0].failure.contains("git status: exit 128"));
}

#[test]
fn a_rejection_clears_a_tester_waiting_for_its_rerun() {
    let limits = SwarmLimits::default();
    let mut run = awaiting_run();
    run.tasks[2].brief.depends_on = vec!["impl".to_string()];
    apply_report(
        &mut run,
        "test",
        &tester_report("checks pass\nverdict: accept", false),
        &limits,
    );
    apply_report(
        &mut run,
        "rev",
        &tester_report("defect\nverdict: reject", true),
        &limits,
    );
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    assert_eq!(run.tasks[1].retries, 0);
    assert!(run.tasks[1].failure.is_empty(), "{}", run.tasks[1].failure);
}

#[test]
fn a_looped_implementer_is_not_retried() {
    let limits = SwarmLimits::default();
    let mut run = awaiting_run();
    run.tasks[0].status = TaskStatus::Running;
    let mut looped = tester_report(&format_shell_loop(r#"{"command":"rm db.sqlite3"}"#), false);
    looped.outcome = ChildOutcome::Looped;
    apply_report(&mut run, "impl", &looped, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[0].retries, 0);
    assert!(run.tasks[0].failure.contains("rm db.sqlite3"));
}

#[test]
fn a_looped_judge_fails_its_implementer() {
    let limits = SwarmLimits::default();
    let mut run = awaiting_run();
    let mut looped = tester_report(&format_shell_loop(r#"{"command":"cargo test"}"#), true);
    looped.outcome = ChildOutcome::Looped;
    apply_report(&mut run, "test", &looped, &limits);
    assert_eq!(run.status, RunStatus::Active);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[0].retries, 0);
    assert!(run.tasks[0].failure.contains("cargo test"));
}
