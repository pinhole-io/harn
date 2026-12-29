use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use superglue::graph::{GraphCall, GraphError};

use super::{build_orchestrate_graph, lead_registry};

struct NamedTool(&'static str);

#[async_trait]
impl superglue::tools::Tool for NamedTool {
    fn spec(&self) -> superglue::tools::ToolSpec {
        superglue::tools::ToolSpec::new(self.0, serde_json::json!({}))
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
    ) -> Result<serde_json::Value, superglue::tools::ToolInvokeError> {
        Ok(serde_json::Value::Null)
    }
}

#[tokio::test]
async fn orchestrate_lead_keeps_client_mcp_tools() {
    let source = superglue::tools::ToolRegistry::new();
    for name in [
        "agents",
        "plan",
        "read",
        "shell",
        "mancer_services",
        "mcp__other__ping",
    ] {
        source
            .register(std::sync::Arc::new(NamedTool(name)))
            .await
            .unwrap_or_else(|error| panic!("register: {error:?}"));
    }
    let kept = lead_registry(&source).await;
    let mut names = kept
        .list_specs()
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec![
            "agents".to_string(),
            "mancer_services".to_string(),
            "mcp__other__ping".to_string(),
            "plan".to_string(),
        ]
    );
}

fn client() -> superglue::Client {
    superglue::Client::builder()
        .api_key("test")
        .build()
        .unwrap_or_else(|error| panic!("client: {error:?}"))
}

struct ScriptNode {
    calls: AtomicUsize,
    replies: std::sync::Mutex<std::collections::VecDeque<Value>>,
}

impl ScriptNode {
    fn new(replies: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            replies: std::sync::Mutex::new(replies.into()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl GraphCall for ScriptNode {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .replies
            .lock()
            .unwrap_or_else(|error| panic!("replies: {error:?}"))
            .pop_front()
            .unwrap_or_else(|| json!({"next": "report", "text": "exhausted"})))
    }
}

#[tokio::test]
async fn direct_reply_skips_waves() {
    let lead = ScriptNode::new(vec![json!({"next": "reply", "text": "hello!"})]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![]);
    let verify_wave = ScriptNode::new(vec![]);
    let repair_wave = ScriptNode::new(vec![]);
    let integrate = ScriptNode::new(vec![]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("hello!"));
    assert_eq!(lead.calls(), 1);
    assert_eq!(wait_wave.calls(), 0);
    assert_eq!(implement_wave.calls(), 0);
}

#[tokio::test]
async fn explorer_wave_returns_to_lead_for_synthesis() {
    let lead = ScriptNode::new(vec![
        json!({"next": "wait_wave", "text": "spawning explorer"}),
        json!({"next": "reply", "text": "synthesized findings"}),
    ]);
    let wait_wave = ScriptNode::new(vec![json!({"next": "lead"})]);
    let empty = || ScriptNode::new(vec![]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        empty(),
        empty(),
        empty(),
        empty(),
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("synthesized findings"));
    assert_eq!(lead.calls(), 2);
    assert_eq!(wait_wave.calls(), 1);
}

#[tokio::test]
async fn implementer_wave_auto_verifies_repairs_and_integrates() {
    let lead = ScriptNode::new(vec![
        json!({"next": "implement_wave", "text": "spawning impl"}),
        json!({"next": "reply", "text": "merged and verified"}),
    ]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![json!({"next": "verify_wave"})]);
    let verify_wave = ScriptNode::new(vec![
        json!({"next": "repair_wave"}),
        json!({"next": "integrate"}),
    ]);
    let repair_wave = ScriptNode::new(vec![json!({"next": "verify_wave"})]);
    let integrate = ScriptNode::new(vec![json!({"next": "lead"})]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("merged and verified"));
    assert_eq!(lead.calls(), 2);
    assert_eq!(implement_wave.calls(), 1);
    assert_eq!(verify_wave.calls(), 2);
    assert_eq!(repair_wave.calls(), 1);
    assert_eq!(integrate.calls(), 1);
}

#[tokio::test]
async fn retry_cap_routes_to_report_without_integrating() {
    let lead = ScriptNode::new(vec![json!({"next": "implement_wave", "text": "impl"})]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![json!({"next": "verify_wave"})]);
    let verify_wave = ScriptNode::new(vec![
        json!({"next": "report", "text": "Stopped: retry cap."}),
    ]);
    let repair_wave = ScriptNode::new(vec![]);
    let integrate = ScriptNode::new(vec![]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        0,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("Stopped: retry cap."));
    assert_eq!(integrate.calls(), 0);
    assert_eq!(lead.calls(), 1);
}

#[tokio::test]
async fn failed_wave_escalates_back_to_lead_for_recovery() {
    let lead = ScriptNode::new(vec![
        json!({"next": "implement_wave", "text": "wave 1"}),
        json!({"next": "implement_wave", "text": "recovery wave 2"}),
        json!({"next": "reply", "text": "recovered and verified"}),
    ]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![
        json!({"next": "lead"}),
        json!({"next": "verify_wave"}),
    ]);
    let verify_wave = ScriptNode::new(vec![json!({"next": "integrate"})]);
    let repair_wave = ScriptNode::new(vec![]);
    let integrate = ScriptNode::new(vec![json!({"next": "lead"})]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("recovered and verified"));
    assert_eq!(lead.calls(), 3);
    assert_eq!(implement_wave.calls(), 2);
    assert_eq!(verify_wave.calls(), 1);
    assert_eq!(integrate.calls(), 1);
}

#[tokio::test]
async fn repair_and_verify_failure_route_back_to_lead() {
    let lead = ScriptNode::new(vec![
        json!({"next": "implement_wave", "text": "wave 1"}),
        json!({"next": "reply", "text": "handled failure"}),
    ]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![json!({"next": "verify_wave"})]);
    let verify_wave = ScriptNode::new(vec![json!({"next": "repair_wave"})]);
    let repair_wave = ScriptNode::new(vec![json!({"next": "lead"})]);
    let integrate = ScriptNode::new(vec![]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("handled failure"));
    assert_eq!(lead.calls(), 2);
    assert_eq!(repair_wave.calls(), 1);
    assert_eq!(integrate.calls(), 0);
}

#[tokio::test]
async fn integrate_loops_back_to_implement_wave_for_next_stage() {
    let lead = ScriptNode::new(vec![
        json!({"next": "implement_wave", "text": "spawn fan-in wave"}),
        json!({"next": "reply", "text": "all stages done"}),
    ]);
    let wait_wave = ScriptNode::new(vec![]);
    let implement_wave = ScriptNode::new(vec![
        json!({"next": "verify_wave"}),
        json!({"next": "verify_wave"}),
    ]);
    let verify_wave = ScriptNode::new(vec![
        json!({"next": "integrate"}),
        json!({"next": "integrate"}),
    ]);
    let repair_wave = ScriptNode::new(vec![]);
    let integrate = ScriptNode::new(vec![
        json!({"next": "implement_wave"}),
        json!({"next": "lead"}),
    ]);

    let graph = build_orchestrate_graph(
        Arc::clone(&lead) as Arc<dyn GraphCall>,
        Arc::clone(&wait_wave) as Arc<dyn GraphCall>,
        Arc::clone(&implement_wave) as Arc<dyn GraphCall>,
        Arc::clone(&verify_wave) as Arc<dyn GraphCall>,
        Arc::clone(&repair_wave) as Arc<dyn GraphCall>,
        Arc::clone(&integrate) as Arc<dyn GraphCall>,
        2,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    let run = client()
        .run_graph_traced(&graph, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(run.value(), &json!("all stages done"));
    assert_eq!(implement_wave.calls(), 2);
    assert_eq!(verify_wave.calls(), 2);
    assert_eq!(integrate.calls(), 2);
    assert_eq!(lead.calls(), 2);
}
