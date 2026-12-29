use super::*;

#[tokio::test]
async fn tool_loop_records_the_workflow_budget() {
    let model = EvalModel::new("tool_loop", Script::Reply(PLANS_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "show the saved plans",
    )
    .await;
    let rounds = model.rounds.load(Ordering::SeqCst);
    assert_eq!(*model.lane.lock().await, Some("tool_loop".to_string()));
    assert_eq!(rounds, WORKFLOW_ROUNDS);
    assert!(rounds <= HUB_CAP);
    assert_eq!(text, PLANS_REPLY);
}

#[tokio::test]
async fn code_runs_the_completer_once() {
    let model = EvalModel::new("code", Script::Reply(CODE_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "fix the failing test",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("code".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(text.contains(CODE_REPLY));
}

#[tokio::test]
async fn research_keeps_lookup_tools_and_cites_a_source() {
    let model = EvalModel::new("research", Script::Reply(RESEARCH_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "cite the config default for tool rounds",
    )
    .await;
    let names = offered(&model).await;
    assert_eq!(*model.lane.lock().await, Some("research".to_string()));
    assert!(!has(&names, "write"));
    assert!(text.contains("Source:"));
}

#[tokio::test]
async fn plan_execute_drafts_steps_and_summarizes() {
    let model = EvalModel::new(
        "plan_execute",
        Script::Draft {
            body: PLAN_DRAFT,
            step: STEP_REPLY,
        },
    );
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "List the workspace root, read README.md, and write notes/plan-lane-check.md.",
    )
    .await;
    assert_eq!(*model.lane.lock().await, Some("plan_execute".to_string()));
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert!(text.contains("Plan summary:"));
}

#[tokio::test]
async fn plan_commit_requires_an_overview_then_returns_an_id() {
    let model = EvalModel::new("tool_loop", Script::PlanCommit);
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Single,
        "save this plan, then stop",
    )
    .await;
    assert!(text.contains("missing overview"));
    assert!(text.contains("plan_id"));
}

#[tokio::test]
async fn agents_brief_rejects_a_dependent_task_without_waits() {
    let model = EvalModel::new("tool_loop", Script::AgentBrief);
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "Write the note with a dependent worker.",
    )
    .await;
    assert!(
        text.contains("a dependent task names the tasks it waits on"),
        "{text}"
    );
}

#[tokio::test]
async fn orchestrate_lead_records_the_hub_cap() {
    let model = EvalModel::new("tool_loop", Script::Reply(LEAD_REPLY));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "Check the lead round cap.",
    )
    .await;
    assert_eq!(model.rounds.load(Ordering::SeqCst), HUB_CAP);
    assert_eq!(text, LEAD_REPLY);
    let tools = model.tools.lock().await.clone();
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
    assert!(
        tools.iter().any(|name| name == "agents"),
        "the lead can spawn a child: {tools:?}"
    );
}

#[tokio::test]
async fn orchestrate_lead_keeps_client_mcp_tools() {
    let model = EvalModel::new("tool_loop", Script::Reply(LEAD_REPLY));
    let scratch = scratch();
    let mut session = open_eval(
        model.clone(),
        CoordinationMode::Orchestrate,
        &scratch.0,
        HUB_CAP,
        WORKFLOW_ROUNDS,
    )
    .await;
    model.bind(&session.hub);
    for name in ["mancer_services", "mcp__other__ping"] {
        session
            .hub
            .tools
            .register(Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register {name}: {error:?}"));
        session
            .hub
            .unattended_tools
            .register(Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register unattended {name}: {error:?}"));
    }
    let hub = &session.hub;
    let live = &mut session.live;
    let ack = ack_of(
        hub.handle(submit_command("c1", "Check the lead desk tools.", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    let text = assistant_text(&wait_kind(live, "assistant").await);
    assert_eq!(text, LEAD_REPLY);
    let tools = model.tools.lock().await.clone();
    assert!(
        tools.iter().any(|name| name == "mancer_services"),
        "the lead keeps desk tools: {tools:?}"
    );
    assert!(
        tools.iter().any(|name| name == "mcp__other__ping"),
        "the lead keeps other client MCP tools: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "shell"),
        "the lead has no shell: {tools:?}"
    );
}

#[tokio::test]
async fn orchestrate_answer_lane_does_not_spawn() {
    let model = EvalModel::new("answer", Script::Reply("Hi! How can I help?"));
    let text = run_prompt(
        Arc::clone(&model),
        CoordinationMode::Orchestrate,
        "What is the meaning of life?",
    )
    .await;
    assert_eq!(text, "Hi! How can I help?");
    let tools = model.tools.lock().await.clone();
    assert!(
        tools.iter().any(|name| name == "agents"),
        "the lead can spawn when the reply needs work: {tools:?}"
    );
    assert!(
        !tools.iter().any(|name| name == "read"),
        "the lead has no workspace tools: {tools:?}"
    );
}

#[tokio::test]
async fn cancel_stops_the_waiting_turn() {
    let entered = Arc::new(Notify::new());
    let model = EvalModel::new(
        "answer",
        Script::Cancel {
            entered: Arc::clone(&entered),
        },
    );
    let scratch = scratch();
    let mut session = open_eval(
        model.clone(),
        CoordinationMode::Single,
        &scratch.0,
        HUB_CAP,
        WORKFLOW_ROUNDS,
    )
    .await;
    model.bind(&session.hub);
    let hub = &session.hub;
    let live = &mut session.live;
    let ack = ack_of(
        hub.handle(submit_command("c1", "hold this turn", "cli"))
            .await,
    );
    assert!(ack.accepted, "{}", ack.error);
    entered.notified().await;
    let stop = ack_of(hub.handle(cancel_command("c2", "cli")).await);
    assert!(stop.accepted, "{}", stop.error);
    let error = wait_kind(live, "error").await;
    match error.event.and_then(|event| event.event) {
        Some(v1::agent_event::Event::Error(event)) => {
            assert_eq!(event.message, TURN_CANCELLED);
        }
        _ => panic!("expected error"),
    }
}
