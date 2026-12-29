use super::*;
use crate::config::SwarmLimits;

mod branch_child_tests;
mod full_tests;
mod implementer_retry_tests;
mod implementer_tests;
mod judge_tests;
mod tester_reviewer_tests;
mod worktree_deps_tests;
mod worktree_tests;

fn brief(role: Role, dependency: Dependency, depends_on: &[&str]) -> Brief {
    Brief {
        label: "Task".to_string(),
        role,
        objective: "Do the task.".to_string(),
        context: "Use the known task facts.".to_string(),
        scope: vec!["src".to_string()],
        allowed_tools: Vec::new(),
        output_format: "text".to_string(),
        definition_of_done: "the check passes".to_string(),
        dependency,
        depends_on: depends_on.iter().map(|id| (*id).to_string()).collect(),
        worktree: WorktreeMode::Shared,
    }
}

fn task(id: &str, role: Role, dependency: Dependency, depends_on: &[&str]) -> SwarmTask {
    new_task(id.to_string(), brief(role, dependency, depends_on))
}

#[test]
fn brief_rejects_a_missing_field_and_an_escaping_scope() {
    let missing = serde_json::json!({
        "label": "Look",
        "role": "explorer"
    });
    assert_eq!(parse_brief(&missing), Err("prompt is required"));
    let short = serde_json::json!({
        "label": "build weather site",
        "role": "implementer",
        "prompt": "Implement the site.",
        "worktree": "shared"
    });
    let short = parse_brief(&short).unwrap_or_else(|error| panic!("short spawn: {error:?}"));
    assert_eq!(short.objective, "Implement the site.");
    assert_eq!(short.scope, vec![".".to_string()]);
    assert!(short.context.is_empty());
    assert_eq!(short.dependency, Dependency::Independent);
    assert!(short.depends_on.is_empty());
    let missing_context = serde_json::json!({
        "label": "Look",
        "objective": "Read the crate.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let filled = parse_brief(&missing_context)
        .unwrap_or_else(|error| panic!("objective without context: {error:?}"));
    assert_eq!(filled.objective, "Read the crate.");
    assert!(filled.context.is_empty());
    let generic = serde_json::json!({
        "label": "Look",
        "objective": "Read the crate.",
        "context": "Read src/lib.rs and cite the path.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let brief = parse_brief(&generic).unwrap_or_else(|error| panic!("generic default: {error:?}"));
    assert_eq!(brief.role, Role::Generic);
    assert!(brief.allowed_tools.is_empty());
    let unknown_role = serde_json::json!({
        "label": "Look",
        "role": "both",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    assert_eq!(
        parse_brief(&unknown_role),
        Err("role must be generic, explorer, implementer, tester, or reviewer")
    );
    let escaped = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["../etc"],
        "allowed_tools": ["read"],
        "output_format": "paths",
        "definition_of_done": "the path is cited",
        "dependency": "independent",
        "depends_on": []
    });
    let work = std::env::temp_dir().join(format!("harn-scope-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap_or_else(|error| panic!("workspace: {error:?}"));
    let brief = parse_brief(&escaped).unwrap_or_else(|error| panic!("shape: {error:?}"));
    assert!(!scope_within(&work, &brief.scope[0]));
    let inside = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "output_format": "paths",
        "definition_of_done": "the path is cited",
        "dependency": "independent",
        "allowed_tools": ["read"]
    });
    assert!(parse_brief(&inside).is_ok());
    assert!(scope_within(&work, "src/lib.rs"));
    std::fs::create_dir_all(work.join("src")).unwrap_or_else(|error| panic!("src: {error:?}"));
    std::fs::write(work.join("src/lib.rs"), "fn main() {}\n")
        .unwrap_or_else(|error| panic!("file: {error:?}"));
    assert!(chunk_scope(&work, "src/lib.rs").is_ok());
    assert!(chunk_scope(&work, "src").is_ok());
    assert!(chunk_scope(&work, ".").is_ok());
    assert_eq!(
        chunk_scope(
            &work,
            "Interpret only the user input and conversation context"
        ),
        Err(CHUNK_SCOPE)
    );
    assert_eq!(chunk_scope(&work, "src/missing.rs"), Err(CHUNK_SCOPE));
    let long = "Read the checkout service. ".repeat(40);
    assert!(scope_within(&work, &long));
    let _ = std::fs::remove_dir_all(work);
    let wide = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": [long],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let brief = parse_brief(&wide).unwrap_or_else(|error| panic!("long scope: {error:?}"));
    assert!(brief.scope[0].chars().count() <= 2_048);
    assert!(!brief.scope[0].is_empty());
}

#[test]
fn omitted_dependency_is_independent_and_an_unknown_value_is_rejected() {
    let omitted = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "allowed_tools": ["read"],
        "output_format": "paths",
        "definition_of_done": "the path is cited"
    });
    let brief = parse_brief(&omitted).unwrap_or_else(|error| panic!("brief: {error:?}"));
    assert_eq!(brief.dependency, Dependency::Independent);
    assert!(brief.depends_on.is_empty());
    let unknown = serde_json::json!({
        "label": "Look",
        "role": "explorer",
        "objective": "Read the crate.",
        "context": "Use the known task facts.",
        "scope": ["src/lib.rs"],
        "allowed_tools": ["read"],
        "output_format": "paths",
        "definition_of_done": "the path is cited",
        "dependency": "both"
    });
    assert_eq!(
        parse_brief(&unknown),
        Err("dependency must be independent or dependent")
    );
}

#[test]
fn independent_tasks_run_together_and_dependent_tasks_wait() {
    let mut run = new_run("run".to_string(), "compare");
    run.tasks
        .push(task("a", Role::Explorer, Dependency::Independent, &[]));
    run.tasks
        .push(task("b", Role::Explorer, Dependency::Independent, &[]));
    run.tasks
        .push(task("c", Role::Explorer, Dependency::Dependent, &["a"]));
    assert_eq!(ready_ids(&run, 3), vec!["a".to_string(), "b".to_string()]);
    run.tasks[0].status = TaskStatus::Verified;
    assert_eq!(ready_ids(&run, 1), vec!["b".to_string()]);
    run.tasks[1].status = TaskStatus::AwaitingVerify;
    assert_eq!(ready_ids(&run, 3), vec!["c".to_string()]);
}

#[test]
fn dag_mermaid_draws_edges_and_skips_a_missing_target() {
    let mut run = new_run("run".to_string(), "compare");
    run.tasks
        .push(task("a", Role::Explorer, Dependency::Independent, &[]));
    run.tasks
        .push(task("b", Role::Tester, Dependency::Independent, &[]));
    run.tasks.push(task(
        "c",
        Role::Implementer,
        Dependency::Dependent,
        &["a", "b", "missing"],
    ));
    let chart = dag_mermaid(&run);
    assert!(chart.starts_with("flowchart TD\n"));
    assert!(chart.contains("n0(\"a · explorer · pending\")"));
    assert!(chart.contains("n1(\"b · tester · pending\")"));
    assert!(chart.contains("n2(\"c · implementer · pending\")"));
    assert!(chart.contains("n0 --> n2"));
    assert!(chart.contains("n1 --> n2"));
    assert!(!chart.contains('['));
    assert!(!chart.contains("missing"));
    assert!(!chart.contains("Do the task."));
    assert!(!chart.contains("src"));
}

#[test]
fn dag_mermaid_empty_run_is_only_the_header() {
    let run = new_run("run".to_string(), "compare");
    assert_eq!(dag_mermaid(&run), "flowchart TD");
}

#[test]
fn dag_mermaid_strips_quotes_and_newlines_from_the_node_label() {
    let mut run = new_run("run".to_string(), "compare");
    let mut task = task(
        "say \"hi\"\n#now",
        Role::Explorer,
        Dependency::Independent,
        &[],
    );
    task.brief.objective = "SECRET_OBJECTIVE".to_string();
    task.brief.scope = vec!["SECRET_SCOPE".to_string()];
    task.result = "SECRET_RESULT".to_string();
    task.failure = "SECRET_ERROR".to_string();
    run.tasks.push(task);
    let chart = dag_mermaid(&run);
    let node = chart.lines().nth(1).unwrap_or_else(|| panic!("node"));
    assert_eq!(node.matches('"').count(), 2);
    assert_eq!(node.matches('(').count(), 1);
    assert_eq!(node.matches(')').count(), 1);
    assert!(node.contains("say  hi   now · explorer · pending"));
    assert!(!chart.contains("SECRET_OBJECTIVE"));
    assert!(!chart.contains("SECRET_SCOPE"));
    assert!(!chart.contains("SECRET_RESULT"));
    assert!(!chart.contains("SECRET_ERROR"));
    assert!(!chart.contains('#'));
}

#[test]
fn a_live_lease_blocks_a_second_owner() {
    let dir = std::env::temp_dir().join(format!("harn-lease-{}", unix_now()));
    let _ = fs::remove_dir_all(&dir);
    assert!(take_lease(&dir, "owner-a").is_ok());
    assert_eq!(take_lease(&dir, "owner-b"), Err("swarm run is active"));
    assert!(take_lease(&dir, "owner-a").is_ok());
    let path = dir.join("lease");
    let expired = LeaseFile {
        owner: "owner-a".to_string(),
        expires_unix: 1,
    };
    write_json(&path, &expired).unwrap_or_else(|error| panic!("lease: {error:?}"));
    assert!(take_lease(&dir, "owner-b").is_ok());
    release_lease(&dir, "owner-b");
    assert!(take_lease(&dir, "owner-c").is_ok());
    let _ = fs::remove_dir_all(&dir);
}

fn review_report(text: &str) -> ChildReport {
    ChildReport {
        outcome: ChildOutcome::Completed,
        text: text.to_string(),
        tools: vec!["read".to_string()],
        shell_ok: false,
        shell_failed: false,
        last_shell_ok: false,
        shell_failures: Vec::new(),
        prompt_tokens: 4,
        steps: 1,
    }
}

fn init_repo(root: &Path, branch: &str) {
    fs::create_dir_all(root).unwrap_or_else(|error| panic!("dir: {error:?}"));
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .status()
            .unwrap_or_else(|error| panic!("git: {error:?}"));
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-b", branch]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.email=test@example.com",
        "-c",
        "user.name=test",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
}

fn git_text(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git: {error:?}"));
    assert!(output.status.success(), "{args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}
