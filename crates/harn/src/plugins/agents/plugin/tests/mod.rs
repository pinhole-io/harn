use super::*;

mod blocking_tests;
mod spawn_tests;
mod task_tests;

#[test]
fn single_schema_keeps_label_as_the_only_task_requirement() {
    let coordinator = AgentCoordinator::new(std::env::temp_dir());
    let tool = AgentsTool::new(coordinator, "aa".to_string());
    let schema = tool.spec().parameters_schema;
    assert_eq!(
        schema["properties"]["tasks"]["items"]["required"],
        json!(["label"])
    );
    assert!(schema.get("allOf").is_none());
    assert!(schema["properties"].get("dependency").is_some());
    assert!(schema["properties"].get("role").is_some());
    assert_eq!(
        schema["properties"]["tasks"]["maxItems"].as_u64(),
        Some(u64::from(crate::config::DEFAULT_MAX_PARALLEL_AGENTS))
    );
}

#[tokio::test]
async fn orchestrate_schema_accepts_a_short_spawn() {
    let coordinator = AgentCoordinator::new(std::env::temp_dir());
    let limits = crate::config::SwarmLimits {
        max_parallel_agents: 16,
        ..crate::config::SwarmLimits::default()
    };
    coordinator
        .configure(
            crate::config::CoordinationMode::Orchestrate,
            limits,
            std::path::PathBuf::from("."),
        )
        .await;
    let tool = AgentsTool::new(coordinator, "aa".to_string());
    let spec = tool.spec();
    let schema = spec.parameters_schema;
    let task_required = schema["properties"]["tasks"]["items"]["required"]
        .as_array()
        .unwrap_or_else(|| panic!("task required"));
    assert_eq!(task_required, &vec![json!("label")]);
    assert!(!task_required.iter().any(|item| item == "role"));
    let role_description = schema["properties"]["role"]["description"]
        .as_str()
        .unwrap_or_else(|| panic!("role description"));
    assert!(role_description.contains(
        "Generic uses workspace tools except agents, manage_worktrees, ask_user, dispatch, and schedules."
    ));
    assert!(role_description.contains("Explorer is read-only: read, ls, and grep."));
    assert!(schema.get("allOf").is_none());
    assert!(schema.get("oneOf").is_none());
    assert_eq!(schema["type"], "object");
    let description = spec.description.unwrap_or_else(|| panic!("description"));
    assert!(description.contains("`label`, `role`, and `prompt`"));
    assert!(!description.contains("brief is required"));
    assert_eq!(
        schema["properties"]["tasks"]["items"]["required"],
        json!(["label"])
    );
    let scope = schema["properties"]["scope"]["description"]
        .as_str()
        .unwrap_or_else(|| panic!("scope description"));
    assert!(scope.contains("Existing file or directory"));
    assert!(scope.contains("sentence"));
    assert!(description.contains("one to 16"));
    assert_eq!(schema["properties"]["tasks"]["maxItems"].as_u64(), Some(16));
}

#[test]
fn description_keeps_public_web_search_on_the_parent() {
    let cap = crate::config::DEFAULT_MAX_PARALLEL_AGENTS as usize;
    let text = agents_description(cap, false);
    assert!(text.contains("`read`, `ls`, and `grep`"));
    assert!(text.contains("headed browser"));
    assert!(text.contains("web_search"));
    assert!(text.contains("agentic_crawl"));
    assert!(text.contains("Charlotte is off"));
    assert!(text.contains("tasks"));
    assert!(text.contains("singular"));
    assert!(text.contains("Spawn a child only for a chunk of work."));
    assert!(text.contains("Do the rest of the turn yourself."));
    assert!(text.contains(&format!("one to {cap}")));
    let orchestrate = agents_description(cap, true);
    assert!(orchestrate.contains("Spawn a child for workspace, shell, or web work."));
    assert!(orchestrate.contains("Client MCP tools stay on this lead. Call them yourself."));
    assert!(orchestrate.contains("A child has no desk tools."));
    assert!(
        orchestrate.contains("You do not read, edit, search, run commands, or look up the web.")
    );
    assert!(!orchestrate.contains("Do the rest of the turn yourself."));
    assert!(orchestrate.contains("`graph` returns `{mermaid}`"));
}

#[tokio::test]
async fn graph_action_returns_the_header_when_no_run_is_open() {
    let root = std::env::temp_dir().join(format!("harn-agents-graph-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let coordinator = AgentCoordinator::new(root);
    let tool = AgentsTool::new(coordinator, "parent".to_string());
    let spec = tool.spec();
    let actions = spec.parameters_schema["properties"]["action"]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("enum"));
    assert!(actions.iter().any(|item| item == "graph"));
    let value = tool
        .call(json!({"action": "graph"}))
        .await
        .unwrap_or_else(|error| panic!("graph: {error:?}"));
    assert_eq!(value["mermaid"], "flowchart TD");
}

#[test]
fn parses_batch_with_human_readable_labels() {
    let arguments = json!({
        "action": "spawn",
        "tasks": [
            {
                "label": "Project structure",
                "profile": "explorer",
                "prompt": "Map the project."
            },
            {
                "label": "Runtime paths",
                "profile": "explorer",
                "prompt": "Inspect runtime paths."
            },
            {
                "label": "Test coverage",
                "profile": "generic",
                "prompt": "Review test coverage."
            }
        ]
    });

    let Ok(tasks) = spawn_tasks(&arguments, 16) else {
        panic!("valid batch was rejected");
    };
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].label, "Project structure");
    assert_eq!(tasks[2].profile, AgentProfile::Generic);
}

#[test]
fn omitted_profile_defaults_to_generic() {
    let arguments = json!({
        "action": "spawn",
        "label": "Inventory",
        "prompt": "Map the files."
    });
    let tasks = spawn_tasks(&arguments, 16).unwrap_or_else(|error| panic!("spawn: {error:?}"));
    assert_eq!(tasks[0].profile, AgentProfile::Generic);
}

#[test]
fn keeps_singular_spawn_compatible() {
    let arguments = json!({
        "action": "spawn",
        "label": "Project structure",
        "profile": "explorer",
        "prompt": "Map the project."
    });

    let Ok(tasks) = spawn_tasks(&arguments, 16) else {
        panic!("valid singular spawn was rejected");
    };
    assert_eq!(tasks.len(), 1);
}

#[test]
fn rejects_duplicate_batch_labels() {
    let arguments = json!({
        "action": "spawn",
        "tasks": [
            {"label": "Explore", "profile": "explorer", "prompt": "First."},
            {"label": "Explore", "profile": "explorer", "prompt": "Second."}
        ]
    });

    assert!(spawn_tasks(&arguments, 16).is_err());
}

#[test]
fn rejects_control_characters_in_labels() {
    let arguments = json!({
        "action": "spawn",
        "label": "Explore\nproject",
        "profile": "explorer",
        "prompt": "Map the project."
    });

    assert!(spawn_tasks(&arguments, 16).is_err());
}

#[tokio::test]
async fn wait_without_an_id_names_the_missing_field() {
    let coordinator = AgentCoordinator::new(std::env::temp_dir());
    let tool = AgentsTool::new(coordinator, "aa".to_string());
    let error = tool
        .call(json!({"action": "wait"}))
        .await
        .map_or_else(|error| error, |_| panic!("wait"));
    assert!(
        error
            .to_string()
            .contains("status, wait, cancel, and resume need `id` or `ids`"),
        "{error}"
    );
}

#[test]
fn a_second_finished_read_does_not_poll() {
    let told = AtomicBool::new(false);
    assert!(!repeated_terminal_read(&told, false, true));
    assert!(!repeated_terminal_read(&told, true, false));
    assert!(!repeated_terminal_read(&told, true, true));
    told.store(true, Ordering::Release);
    assert!(repeated_terminal_read(&told, true, true));
    assert_eq!(finished_agents()["close_tools"], json!(true));
    assert!(!repeated_terminal_read(&told, true, false));
    assert!(!repeated_terminal_read(&told, false, true));
}

#[test]
fn agents_registration_returns_handler_errors_to_the_model() {
    let coordinator = AgentCoordinator::new(std::env::temp_dir());
    let plugin = Agents::new(coordinator);
    let runtime = TurnPlugin::for_runtime(&plugin, "aa").unwrap_or_else(|| panic!("runtime"));
    let registrations = runtime.tool_registrations();
    assert_eq!(registrations.len(), 2);
    assert!(
        registrations
            .iter()
            .all(|registration| registration.retry_policy.on_error == OnToolError::Skip)
    );
}

#[test]
fn wait_accepts_id_or_ids_array_or_json_string() {
    assert_eq!(
        agent_ids(&json!({"id": "agent-1"})).unwrap_or_else(|error| panic!("id: {error:?}")),
        vec!["agent-1".to_string()]
    );
    assert_eq!(
        agent_ids(&json!({"ids": ["a", "b", "c"]}))
            .unwrap_or_else(|error| panic!("ids: {error:?}")),
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
    assert_eq!(
        agent_ids(&json!({"ids": "[\"a\", \"b\"]"}))
            .unwrap_or_else(|error| panic!("ids string: {error:?}")),
        vec!["a".to_string(), "b".to_string()]
    );
    assert!(agent_ids(&json!({})).is_err());
    assert!(agent_ids(&json!({"id": "a", "ids": ["b"]})).is_err());
}

#[test]
fn wait_handles_strict_schema_fields_alongside_ids() {
    let with_label = agent_ids(&json!({
        "action": "wait",
        "id": "",
        "label": "wait",
        "ids": ["a", "b"]
    }));
    assert_eq!(
        with_label.ok(),
        Some(vec!["a".to_string(), "b".to_string()])
    );

    let with_overlap = agent_ids(&json!({
        "action": "wait",
        "id": "a",
        "label": "wait",
        "ids": ["a", "b"]
    }));
    assert_eq!(
        with_overlap.ok(),
        Some(vec!["a".to_string(), "b".to_string()])
    );

    let empty_ids = agent_ids(&json!({
        "action": "wait",
        "id": "a",
        "ids": []
    }));
    assert_eq!(empty_ids.ok(), Some(vec!["a".to_string()]));
}

#[test]
fn spawn_accepts_tasks_as_a_json_string() {
    let tasks = r#"[{"label":"project-survey","role":"explorer","objective":"Identify the project.","context":"Read README and name the project.","scope":["README"],"output_format":"Markdown","definition_of_done":"The report names the project.","dependency":"independent","depends_on":[]}]"#;
    let briefs = swarm_briefs(
        &json!({"action": "spawn", "tasks": tasks}),
        16,
        &harn_lua::PolicySpec::default(),
    )
    .unwrap_or_else(|error| panic!("stringified tasks: {error:?}"));
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].label, "project-survey");
    assert_eq!(briefs[0].scope, vec!["README".to_string()]);
    let err = swarm_briefs(
        &json!({"action": "spawn", "tasks": "not-json"}),
        16,
        &harn_lua::PolicySpec::default(),
    )
    .map_or_else(|error| error, |_| panic!("prose tasks"));
    assert!(err.to_string().contains("tasks must be an array"));
}

fn completed_record(
    parent_id: &str,
    id: &str,
    label: &str,
) -> super::super::coordinator::AgentRecord {
    super::super::coordinator::AgentRecord {
        id: id.to_string(),
        parent_id: parent_id.to_string(),
        child_id: format!("child-{id}"),
        label: label.to_string(),
        profile: AgentProfile::Generic,
        state: super::super::coordinator::AgentState::Completed,
        run_number: 1,
        current_step: "completed".to_string(),
        result: "done".to_string(),
        error: String::new(),
        created_at: "1".to_string(),
        updated_at: "1".to_string(),
        delivered: false,
    }
}

struct QuietCompleter;

impl crate::turns::Completer for QuietCompleter {
    fn complete<'a>(
        &'a self,
        _request: crate::turns::CompletionRequest<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::turns::ModelReply, crate::turns::CompleterError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async {
            Ok(crate::turns::ModelReply {
                text: "ok".to_string(),
                usage: None,
            })
        })
    }
}

fn review_brief(label: &str, role: &str) -> Value {
    json!({
        "label": label,
        "role": role,
        "objective": "Review the crate.",
        "context": "Review the crate and end with a verdict.",
        "scope": ["."],
        "output_format": "findings",
        "definition_of_done": "the review ends with a verdict",
        "dependency": "independent",
        "depends_on": []
    })
}
