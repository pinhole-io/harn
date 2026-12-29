use super::*;

#[tokio::test]
async fn parallel_independent_implementers_reject_overlapping_scopes() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-overlap-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(repo.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    fs::write(repo.join("src/a.rs"), "").unwrap_or_else(|error| panic!("a: {error:?}"));
    fs::write(repo.join("src/b.rs"), "").unwrap_or_else(|error| panic!("b: {error:?}"));
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["init", "-q", "-b", "dev"])
        .status()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(status.success());

    let coordinator = AgentCoordinator::new(sessions);
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits {
                max_parallel_agents: 4,
                ..SwarmLimits::default()
            },
            repo,
        )
        .await;

    let make_impl = |label: &str, scope: &str, worktree: swarm::WorktreeMode| Brief {
        label: label.to_string(),
        role: Role::Implementer,
        objective: "Edit file.".to_string(),
        context: "Edit only the named file.".to_string(),
        scope: vec![scope.to_string()],
        allowed_tools: Vec::new(),
        output_format: "summary".to_string(),
        definition_of_done: "tests pass".to_string(),
        dependency: Dependency::Independent,
        depends_on: Vec::new(),
        worktree,
    };

    let err = coordinator
        .enqueue(
            "parent",
            vec![
                make_impl("Impl A", "src/a.rs", swarm::WorktreeMode::Shared),
                make_impl("Impl B", "src/a.rs", swarm::WorktreeMode::Shared),
            ],
        )
        .await
        .map_or_else(
            |error| error,
            |_| panic!("overlapping scopes in shared workspace must fail"),
        );
    assert!(err.contains("overlapping scopes"), "{err}");

    let err = coordinator
        .enqueue(
            "parent",
            vec![
                make_impl(
                    "Named A",
                    "src/a.rs",
                    swarm::WorktreeMode::Named("auth".to_string()),
                ),
                make_impl(
                    "Named B",
                    "src/a.rs",
                    swarm::WorktreeMode::Named("auth".to_string()),
                ),
            ],
        )
        .await
        .map_or_else(
            |error| error,
            |_| panic!("overlapping scopes in same named worktree must fail"),
        );
    assert!(err.contains("overlapping scopes"), "{err}");

    let err = coordinator
        .enqueue(
            "parent",
            vec![
                make_impl("Iso A", "src/a.rs", swarm::WorktreeMode::Isolated),
                make_impl("Iso B", "src/a.rs", swarm::WorktreeMode::Isolated),
                make_impl(
                    "Feat X",
                    "src/a.rs",
                    swarm::WorktreeMode::Named("feat-x".to_string()),
                ),
                make_impl(
                    "Feat Y",
                    "src/a.rs",
                    swarm::WorktreeMode::Named("feat-y".to_string()),
                ),
            ],
        )
        .await
        .map_or_else(
            |error| error,
            |_| panic!("no manager attached in unit test"),
        );
    assert_eq!(err, "agent manager unavailable");
    let saved = coordinator
        .wave_snapshot("parent")
        .await
        .unwrap_or_else(|| panic!("enqueued run saved"));
    assert_eq!(saved.tasks.len(), 4);

    assert!(swarm::scopes_overlap(
        &["src".to_string()],
        &["src/a.rs".to_string()]
    ));
    assert!(!swarm::scopes_overlap(
        &["src/a".to_string()],
        &["src/ab".to_string()]
    ));
    assert!(!swarm::scopes_overlap(
        &["src/a.rs".to_string()],
        &["src/b.rs".to_string()]
    ));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn note_swarm_commits_completed_implementer_even_when_shell_failed() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-commit-shell-fail-{stamp}"));
    let repo = root.join("repo");
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&repo).unwrap_or_else(|error| panic!("repo: {error:?}"));
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));
    let repo = repo
        .canonicalize()
        .unwrap_or_else(|error| panic!("repo: {error:?}"));
    for args in [
        vec!["init", "-q", "-b", "dev"],
        vec!["config", "user.name", "Harn Test"],
        vec!["config", "user.email", "harn@example.com"],
        vec![
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "base",
        ],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(&args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    }
    let tree =
        swarm::add_worktree(&repo, "impl1").unwrap_or_else(|error| panic!("worktree: {error:?}"));
    fs::write(
        tree.path.join("fix.rs"),
        "pub fn fixed() -> bool { true }\n",
    )
    .unwrap_or_else(|error| panic!("write: {error:?}"));

    let coordinator = AgentCoordinator::new(sessions.clone());
    coordinator
        .configure(
            CoordinationMode::Orchestrate,
            SwarmLimits::default(),
            repo.clone(),
        )
        .await;
    let parent = "parent-commit";
    let run_id = "run-1";
    let dir = run_dir(&sessions, parent, run_id);
    let brief = swarm::parse_brief(&serde_json::json!({
        "label": "implementer",
        "role": "implementer",
        "objective": "Fix it.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "output_format": "Diff",
        "definition_of_done": "Tests pass",
        "worktree": "isolated"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run(run_id.to_string(), "fix");
    let mut task = new_task("impl1".to_string(), brief);
    task.status = TaskStatus::Running;
    task.worktree = tree.path.display().to_string();
    task.branch = tree.branch.clone();
    run.tasks.push(task);
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let report = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "Fixed after an initial failed check.".to_string(),
        tools: vec!["apply_patch".to_string(), "shell".to_string()],
        shell_ok: true,
        shell_failed: true,
        last_shell_ok: true,
        shell_failures: Vec::new(),
        prompt_tokens: 10,
        steps: 2,
    };
    coordinator
        .note_swarm(parent, "impl1", Some(report), ChildOutcome::Completed, "")
        .await;

    let diff = swarm::branch_diff_context(&repo, &tree.branch, Role::Reviewer);
    assert!(diff.contains("Branch diff excerpt."), "{diff}");
    assert!(diff.contains("+pub fn fixed() -> bool { true }"), "{diff}");
    let saved = load_run(&dir).unwrap_or_else(|| panic!("reload"));
    assert_eq!(saved.tasks[0].status, TaskStatus::AwaitingVerify);

    let _ = fs::remove_dir_all(&root);
}
