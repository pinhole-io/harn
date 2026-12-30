use super::*;

#[tokio::test]
async fn ensure_auto_judges_chains_reviewer_after_tester() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-seq-judges-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    let parent = "parent-seq";
    let run_id = "run-seq";
    let dir = run_dir(&sessions, parent, run_id);

    let impl_brief = swarm::parse_brief(&serde_json::json!({
        "label": "README updates",
        "role": "implementer",
        "objective": "Update README",
        "context": "Use the known task facts.",
        "scope": ["README.md"],
        "output_format": "Diff",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    let mut run = new_run(run_id.to_string(), "docs");
    let mut impl_task = new_task("impl1".to_string(), impl_brief);
    impl_task.status = TaskStatus::AwaitingVerify;
    impl_task.branch = "harn/impl1".to_string();
    impl_task.worktree = "/tmp/wt-impl1".to_string();
    run.tasks.push(impl_task);
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let _ = coordinator
        .ensure_auto_judges(parent, &["impl1".to_string()])
        .await;
    let mut run = load_run(&dir).unwrap_or_else(|| panic!("load"));
    let tester_idx = run
        .tasks
        .iter()
        .position(|task| task.brief.role == Role::Tester)
        .unwrap_or_else(|| panic!("tester"));
    let reviewer_idx = run
        .tasks
        .iter()
        .position(|task| task.brief.role == Role::Reviewer)
        .unwrap_or_else(|| panic!("reviewer"));
    let tester_id = run.tasks[tester_idx].id.clone();

    assert_eq!(run.tasks[tester_idx].brief.depends_on, vec!["impl1"]);
    assert_eq!(
        run.tasks[reviewer_idx].brief.depends_on,
        vec!["impl1".to_string(), tester_id]
    );
    assert!(swarm::deps_met(&run, &run.tasks[tester_idx]));
    assert!(!swarm::deps_met(&run, &run.tasks[reviewer_idx]));

    run.tasks[tester_idx].status = TaskStatus::Verified;
    run.tasks[tester_idx].result = "4 passed, 0 failed\nverdict: accept".to_string();
    assert!(swarm::deps_met(&run, &run.tasks[reviewer_idx]));
    let prompt = swarm::child_prompt(
        &run,
        &run.tasks[reviewer_idx],
        &harn_lua::PolicySpec::default(),
    );
    assert!(prompt.contains("4 passed, 0 failed"), "{prompt}");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ensure_auto_judges_groups_shared_wave_and_separates_isolated() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-group-judges-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    let parent = "parent-grp";
    let run_id = "run-grp";
    let dir = run_dir(&sessions, parent, run_id);

    let mk_brief = |label: &str, scope: &str, worktree: &str| {
        swarm::parse_brief(&serde_json::json!({
            "label": label,
            "role": "implementer",
            "objective": format!("Edit {scope}"),
        "context": "Use the known task facts.",
            "scope": [scope],
            "output_format": "Diff",
            "definition_of_done": "Tests pass",
            "worktree": worktree
        }))
        .unwrap_or_else(|error| panic!("brief: {error:?}"))
    };
    let mut run = new_run(run_id.to_string(), "group test");
    let mut s1 = new_task("s1".to_string(), mk_brief("Shared A", "src/a.rs", "shared"));
    s1.status = TaskStatus::AwaitingVerify;
    let mut s2 = new_task("s2".to_string(), mk_brief("Shared B", "src/b.rs", "shared"));
    s2.status = TaskStatus::AwaitingVerify;
    let mut i1 = new_task("i1".to_string(), mk_brief("Iso A", "src/c.rs", "isolated"));
    i1.status = TaskStatus::AwaitingVerify;
    i1.branch = "harn/i1".to_string();
    i1.worktree = "/tmp/wt-i1".to_string();
    let mut i2 = new_task("i2".to_string(), mk_brief("Iso B", "src/d.rs", "isolated"));
    i2.status = TaskStatus::AwaitingVerify;
    i2.branch = "harn/i2".to_string();
    i2.worktree = "/tmp/wt-i2".to_string();
    run.tasks = vec![s1, s2, i1, i2];
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let _ = coordinator
        .ensure_auto_judges(
            parent,
            &[
                "s1".to_string(),
                "s2".to_string(),
                "i1".to_string(),
                "i2".to_string(),
            ],
        )
        .await;
    let run = load_run(&dir).unwrap_or_else(|| panic!("load"));
    let testers: Vec<_> = run
        .tasks
        .iter()
        .filter(|t| t.brief.role == Role::Tester)
        .collect();
    let reviewers: Vec<_> = run
        .tasks
        .iter()
        .filter(|t| t.brief.role == Role::Reviewer)
        .collect();
    // 1 shared group + 2 isolated tasks = 3 testers + 3 reviewers.
    assert_eq!(testers.len(), 3, "{testers:?}");
    assert_eq!(reviewers.len(), 3, "{reviewers:?}");
    let shared_tester = testers
        .iter()
        .find(|t| t.brief.depends_on.contains(&"s1".to_string()))
        .unwrap_or_else(|| panic!("shared tester"));
    assert!(shared_tester.brief.depends_on.contains(&"s2".to_string()));
    let shared_reviewer = reviewers
        .iter()
        .find(|t| t.brief.depends_on.contains(&"s1".to_string()))
        .unwrap_or_else(|| panic!("shared reviewer"));
    assert!(shared_reviewer.brief.depends_on.contains(&"s2".to_string()));
    assert!(shared_reviewer.brief.depends_on.contains(&shared_tester.id));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn judge_prompts_carry_criteria_and_downstream_work() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("harn-judge-scope-{stamp}"));
    let sessions = root.join("sessions");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("sessions: {error:?}"));

    let coordinator = Arc::new(AgentCoordinator::new(sessions.clone()));
    let parent = "parent-scope";
    let run_id = "run-scope";
    let dir = run_dir(&sessions, parent, run_id);
    let mk_task = |id: &str, scope: &str, done: &str, deps: &[&str]| {
        let brief = swarm::parse_brief(&serde_json::json!({
            "label": id,
            "role": "implementer",
            "objective": format!("Edit {scope}"),
            "scope": [scope],
            "definition_of_done": done,
            "depends_on": deps,
        }))
        .unwrap_or_else(|error| panic!("brief: {error:?}"));
        new_task(id.to_string(), brief)
    };
    let mut run = new_run(run_id.to_string(), "wire auth");
    let mut wiring = mk_task("wiring", "config", "manage.py check exits 0", &[]);
    wiring.status = TaskStatus::AwaitingVerify;
    run.tasks = vec![
        wiring,
        mk_task("refs", "api", "refs are fixed", &["wiring"]),
        mk_task("auth-tests", "tests", "pytest passes", &["refs"]),
        mk_task("unrelated", "docs", "docs exist", &[]),
    ];
    save_run(&dir, &run).unwrap_or_else(|error| panic!("save: {error:?}"));
    set_open_run(&sessions, parent, run_id).unwrap_or_else(|error| panic!("open: {error:?}"));

    let _ = coordinator
        .ensure_auto_judges(parent, &["wiring".to_string()])
        .await;
    let run = load_run(&dir).unwrap_or_else(|| panic!("load"));
    for role in [Role::Tester, Role::Reviewer] {
        let judge = run
            .tasks
            .iter()
            .find(|task| task.brief.role == role)
            .unwrap_or_else(|| panic!("missing {role:?}"));
        let prompt = swarm::child_prompt(&run, judge, &harn_lua::PolicySpec::default());
        let criteria = prompt
            .find("wiring: manage.py check exits 0")
            .unwrap_or_else(|| panic!("criteria: {prompt}"));
        let context = prompt
            .find("Task context:")
            .unwrap_or_else(|| panic!("context: {prompt}"));
        assert!(criteria < context, "{prompt}");
        assert!(prompt.contains("refs (api)"), "{prompt}");
        assert!(prompt.contains("auth-tests (tests)"), "{prompt}");
        assert!(!prompt.contains("unrelated"), "{prompt}");
        if role == Role::Reviewer {
            assert!(!judge.brief.objective.contains("diff"), "{prompt}");
            assert!(!judge.brief.definition_of_done.contains("Diff"), "{prompt}");
        }
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn predecessor_headings_name_the_role() {
    let brief = |label: &str, role: &str, deps: &[&str]| {
        swarm::parse_brief(&serde_json::json!({
            "label": label,
            "role": role,
            "objective": "Rebuild the database",
            "depends_on": deps,
        }))
        .unwrap_or_else(|error| panic!("brief: {error:?}"))
    };
    let mut run = new_run("run-roles".to_string(), "reset db");
    let mut writer = new_task("impl1".to_string(), brief("reset", "implementer", &[]));
    writer.status = TaskStatus::AwaitingVerify;
    writer.result = "rebuilt".to_string();
    let tester = new_task("test1".to_string(), brief("check", "tester", &["impl1"]));
    run.tasks = vec![writer, tester];
    let prompt = swarm::child_prompt(&run, &run.tasks[1], &harn_lua::PolicySpec::default());
    assert!(prompt.contains("[impl1] (reset, implementer):"), "{prompt}");
    assert!(
        !prompt.contains("reset: The objective is done."),
        "{prompt}"
    );
    assert!(
        prompt.contains("reset: the state that its objective asks for"),
        "{prompt}"
    );
}
