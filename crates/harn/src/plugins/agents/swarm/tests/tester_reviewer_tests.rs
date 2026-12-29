use super::*;

#[test]
fn a_running_tester_blocks_retry_until_it_settles() {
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
        text: "edited the parser".to_string(),
        tools: vec!["write".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 10,
        steps: 1,
    };
    apply_report(&mut run, "impl", &wrote, &limits);
    run.tasks[1].status = TaskStatus::Running;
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
    assert_eq!(run.tasks[0].status, TaskStatus::AwaitingVerify);
    assert_eq!(run.tasks[0].retries, 0);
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
}

#[test]
fn an_independent_reviewer_reject_is_a_finished_review() {
    let limits = SwarmLimits::default();
    let mut run = new_run("run".to_string(), "review");
    run.tasks
        .push(task("rev", Role::Reviewer, Dependency::Independent, &[]));
    apply_report(
        &mut run,
        "rev",
        &review_report("found a defect\nverdict: reject"),
        &limits,
    );
    assert_eq!(run.tasks[0].status, TaskStatus::Verified);
    assert_eq!(run.status, RunStatus::Done);
    assert_eq!(run.report, "Wave complete.");
}

#[test]
fn an_independent_reviewer_without_a_verdict_fails() {
    let limits = SwarmLimits::default();
    let mut run = new_run("run".to_string(), "review");
    run.tasks
        .push(task("rev", Role::Reviewer, Dependency::Independent, &[]));
    apply_report(&mut run, "rev", &review_report("looked around"), &limits);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_ne!(run.status, RunStatus::Done);
}

#[test]
fn extra_brief_tools_are_dropped_and_an_unusable_list_is_rejected() {
    let mixed = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "allowed_tools": ["read", "shell", "plan"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let brief = parse_brief(&mixed).unwrap_or_else(|error| panic!("brief: {error:?}"));
    assert_eq!(brief.allowed_tools, vec!["read".to_string()]);
    let omitted = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let brief = parse_brief(&omitted).unwrap_or_else(|error| panic!("brief: {error:?}"));
    assert_eq!(
        brief.allowed_tools,
        vec!["read".to_string(), "ls".to_string(), "grep".to_string()]
    );
    let none = serde_json::json!({
        "label": "Look",
        "role": "reviewer",
        "objective": "Read the diff.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "allowed_tools": ["shell", "write"],
        "output_format": "text",
        "definition_of_done": "a verdict line"
    });
    assert_eq!(parse_brief(&none), Err("reviewer tools are read, ls, grep"));
    let parent_tool = serde_json::json!({
        "label": "List trees",
        "role": "generic",
        "objective": "List the task worktrees.",
        "context": "Use the known task facts.",
        "scope": ["."],
        "allowed_tools": ["manage_worktrees"],
        "output_format": "text",
        "definition_of_done": "the list is returned"
    });
    assert_eq!(
        parse_brief(&parent_tool),
        Err(
            "generic tools are workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules"
        )
    );
}

#[test]
fn a_lua_overlay_narrows_the_catalog_and_replaces_the_role_text() {
    let brief = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let mut policy = harn_lua::PolicySpec::default();
    policy.roles.insert(
        "explorer".to_string(),
        harn_lua::RoleOverlay {
            tools: vec![
                "shell".to_string(),
                "read".to_string(),
                "ls".to_string(),
                "grep".to_string(),
            ],
            instructions: Some("Look only.".to_string()),
        },
    );
    let parsed = match parse_brief_with(&brief, &policy) {
        Ok(brief) => brief,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(
        parsed.allowed_tools,
        vec!["read".to_string(), "ls".to_string(), "grep".to_string()]
    );
    let task = new_task("look".to_string(), parsed.clone());
    let mut run = new_run("run-1".to_string(), "inspect");
    run.tasks.push(task.clone());
    let prompt = child_prompt(&run, &task, &policy);
    assert!(prompt.contains("Look only."));
    policy.roles.insert(
        "explorer".to_string(),
        harn_lua::RoleOverlay {
            tools: vec!["read".to_string()],
            instructions: None,
        },
    );
    let parsed = match parse_brief_with(&brief, &policy) {
        Ok(brief) => brief,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(parsed.allowed_tools, vec!["read".to_string()]);
}

#[test]
fn the_lua_tool_ceiling_matches_the_catalog() {
    let probes = [
        "read",
        "ls",
        "grep",
        "write",
        "apply_patch",
        "delete",
        "shell",
        "agents",
        "manage_worktrees",
        "ask_user",
        "dispatch",
        "schedules",
        "fetch",
    ];
    for role in ["generic", "explorer", "implementer", "tester", "reviewer"] {
        let spec = crate::plugins::coding::spec_for_disk_role(role)
            .unwrap_or_else(|| panic!("missing {role}"));
        for tool in probes {
            assert_eq!(
                spec.tools.single_attended.allows(tool),
                harn_lua::ceiling_allows(role, tool),
                "{role} {tool}"
            );
        }
    }
}

#[test]
fn brief_accepts_list_fields_as_json_strings() {
    let brief = parse_brief(&serde_json::json!({
        "label": "Project Scout",
        "role": "explorer",
        "objective": "Identify the project.",
        "context": "Use the known task facts.",
        "output_format": "Markdown report",
        "definition_of_done": "The report names the project.",
        "dependency": "independent",
        "depends_on": "[]",
        "scope": "[\"README\", \"Cargo.toml\"]"
    }))
    .unwrap_or_else(|error| panic!("string lists: {error:?}"));
    assert_eq!(
        brief.scope,
        vec!["README".to_string(), "Cargo.toml".to_string()]
    );
    assert!(brief.depends_on.is_empty());
    let one = parse_brief(&serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": "src/lib.rs",
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    }))
    .unwrap_or_else(|error| panic!("plain scope: {error:?}"));
    assert_eq!(one.scope, vec!["src/lib.rs".to_string()]);
    let aliased = parse_brief(&serde_json::json!({
        "label": "Project survey",
        "profile": "explorer",
        "prompt": "Identify the project and cite the files you read.",
        "context": "Use the known task facts.",
        "output_format": "Markdown report",
        "definition_of_done": "The report names the project.",
        "dependency": "independent",
        "depends_on": "[]",
        "scope": "[\"workspace root\"]"
    }))
    .unwrap_or_else(|error| panic!("prompt and profile: {error:?}"));
    assert_eq!(aliased.role, Role::Explorer);
    assert_eq!(
        aliased.objective,
        "Identify the project and cite the files you read."
    );
    assert_eq!(aliased.scope, vec!["workspace root".to_string()]);
}

#[test]
fn parse_brief_preserves_distinct_prompt_alongside_objective() {
    let brief = parse_brief(&serde_json::json!({
        "label": "Implement fixes",
        "role": "implementer",
        "objective": "Fix the review findings.",
        "context": "Use the known task facts.",
        "prompt": "Fix finding 1 at src/host.rs:42 and add a regression test.",
        "scope": ["."],
        "output_format": "Diff and tests",
        "definition_of_done": "Tests pass"
    }))
    .unwrap_or_else(|error| panic!("brief: {error:?}"));
    assert!(brief.objective.contains("Fix the review findings."));
    assert!(
        brief
            .objective
            .contains("Fix finding 1 at src/host.rs:42 and add a regression test.")
    );

    let same = parse_brief(&serde_json::json!({
        "label": "Same",
        "role": "explorer",
        "objective": "Read src/lib.rs.",
        "context": "Use the known task facts.",
        "prompt": "Read src/lib.rs.",
        "scope": ["src/lib.rs"],
        "output_format": "Notes",
        "definition_of_done": "Done"
    }))
    .unwrap_or_else(|error| panic!("same: {error:?}"));
    assert_eq!(same.objective, "Read src/lib.rs.");
}

#[test]
fn tester_shell_ok_allows_recovered_errors_with_verdict_accept() {
    let recovered = ChildReport {
        outcome: ChildOutcome::Completed,
        text: "All tests pass.\nverdict: accept".to_string(),
        tools: vec!["shell".to_string()],
        shell_ok: true,
        shell_failed: true,
        last_shell_ok: true,
        shell_failures: vec!["sh: Bad substitution".to_string()],
        prompt_tokens: 1,
        steps: 2,
    };
    assert!(done_passed(Role::Tester.spec(), &recovered));

    let unrecovered = ChildReport {
        last_shell_ok: false,
        ..recovered.clone()
    };
    assert!(!done_passed(Role::Tester.spec(), &unrecovered));

    let missing_verdict = ChildReport {
        text: "All tests pass.".to_string(),
        ..recovered.clone()
    };
    assert!(!done_passed(Role::Tester.spec(), &missing_verdict));

    let rejected = ChildReport {
        text: "Missing script.\nverdict: reject".to_string(),
        ..recovered
    };
    assert!(!done_passed(Role::Tester.spec(), &rejected));
    assert_eq!(failure_text(&rejected), "Missing script.\nverdict: reject");
}

#[test]
fn path_in_scope_checks_exact_dirs_dot_empty_and_traversal() {
    assert!(super::super::path_in_scope("src/main.rs", &[]));
    assert!(super::super::path_in_scope(
        "src/main.rs",
        &[".".to_string()]
    ));
    assert!(super::super::path_in_scope(
        "src/main.rs",
        &["./".to_string()]
    ));
    assert!(super::super::path_in_scope(
        "README.md",
        &["README.md".to_string()]
    ));
    assert!(!super::super::path_in_scope(
        "swarm/fixtures/failing.txt",
        &["README.md".to_string()]
    ));
    assert!(super::super::path_in_scope(
        "src/a/file.rs",
        &["src/a".to_string()]
    ));
    assert!(!super::super::path_in_scope(
        "src/ab.rs",
        &["src/a".to_string()]
    ));
    assert!(!super::super::path_in_scope(
        "../outside.txt",
        &[".".to_string()]
    ));
    assert!(!super::super::path_in_scope(
        "anything.txt",
        &["../escape".to_string()]
    ));
}

#[test]
fn retry_cap_report_clips_at_boundary_and_keeps_reviewer_rejection() {
    let tester_noise = "Command results:\n".to_string() + &"check output line\n".repeat(60);
    let reviewer = "**Findings**\n1. Wrong repo.\n\nverdict: reject";
    let combined = format!("{tester_noise}\n{reviewer}");
    let report = retry_cap_report(&combined);
    assert!(
        report.starts_with(
            "Stopped: reviewer rejected the change after retries; branch is unmerged.\n\n"
        ),
        "{report}"
    );
    assert!(report.contains("Wrong repo."), "{report}");
    assert!(report.contains("verdict: reject"), "{report}");

    let long_word_clip = clip_chars_ellipsis(&format!("{} tailword", "alpha ".repeat(20)), 25);
    assert!(long_word_clip.ends_with("..."), "{long_word_clip}");
    assert!(!long_word_clip.contains("alph..."), "{long_word_clip}");
}
