use super::*;
use std::sync::Mutex as StdMutex;

struct FakeBackend {
    calls: StdMutex<Vec<String>>,
    run_id: Uuid,
}

impl FakeBackend {
    fn new() -> Self {
        Self {
            calls: StdMutex::new(Vec::new()),
            run_id: Uuid::new_v4(),
        }
    }
}

#[async_trait]
impl IdeasBackend for FakeBackend {
    async fn start(&self, topic: &str) -> Result<Value, ToolInvokeError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(format!("start:{topic}"));
        }
        Ok(json!({
            "ok": true,
            "run_id": self.run_id.to_string(),
            "topic": topic,
            "stage": "pending"
        }))
    }

    async fn read(&self, run_id: Option<Uuid>, limit: usize) -> Result<Value, ToolInvokeError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(format!("read:{run_id:?}:{limit}"));
        }
        Ok(json!({ "ok": true, "run_id": run_id.map(|id| id.to_string()) }))
    }

    async fn record_outcome(
        &self,
        idea_id: Uuid,
        outcome: IdeaUserOutcome,
        note: Option<&str>,
    ) -> Result<Value, ToolInvokeError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(format!("outcome:{idea_id}:{}:{note:?}", outcome.as_str()));
        }
        Ok(json!({ "ok": true, "updated": true, "outcome": outcome.as_str() }))
    }

    async fn expand(
        &self,
        idea_id: Uuid,
        generate_followups: bool,
    ) -> Result<Value, ToolInvokeError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(format!("expand:{idea_id}:{generate_followups}"));
        }
        Ok(json!({
            "ok": true,
            "idea_id": idea_id.to_string(),
            "generate_followups": generate_followups
        }))
    }

    async fn followups(&self, idea_id: Uuid) -> Result<Value, ToolInvokeError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(format!("followups:{idea_id}"));
        }
        Ok(json!({
            "ok": true,
            "idea_id": idea_id.to_string(),
            "run_id": self.run_id.to_string(),
            "stage": "pending"
        }))
    }

    async fn shutdown(&self) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push("shutdown".to_string());
        }
    }
}

#[test]
fn start_and_outcome_require_explicit_approval_and_exact_unattended_rule() {
    let backend = Arc::new(FakeBackend::new());
    let plugin = IdeasPlugin::with_backend(backend);
    let regs = plugin.tool_registrations();
    assert_eq!(regs.len(), 5);

    let start = &regs[0];
    assert_eq!(start.tool.spec().name, "ideas_start");
    assert!(!start.skip_approvals_allowed);
    assert!(start.exact_unattended_rule);
    let Some(res) = start.approval_resource.as_ref() else {
        panic!("ideas_start missing approval_resource");
    };
    assert_eq!(res(&json!({"topic": "kv cache"})), "ideas://start");

    let read = &regs[1];
    assert_eq!(read.tool.spec().name, "ideas_read");
    assert!(read.approval_resource.is_none());

    let expand = &regs[2];
    assert_eq!(expand.tool.spec().name, "ideas_expand");
    assert!(!expand.skip_approvals_allowed);
    assert!(expand.exact_unattended_rule);
    let Some(expand_res) = expand.approval_resource.as_ref() else {
        panic!("ideas_expand missing approval_resource");
    };
    assert_eq!(
        expand_res(&json!({"idea_id": Uuid::new_v4().to_string()})),
        "ideas://expand"
    );

    let followups = &regs[3];
    assert_eq!(followups.tool.spec().name, "ideas_followups");
    assert!(!followups.skip_approvals_allowed);
    assert!(followups.exact_unattended_rule);
    let Some(follow_res) = followups.approval_resource.as_ref() else {
        panic!("ideas_followups missing approval_resource");
    };
    assert_eq!(
        follow_res(&json!({"idea_id": Uuid::new_v4().to_string()})),
        "ideas://followups"
    );

    let outcome = &regs[4];
    assert_eq!(outcome.tool.spec().name, "ideas_outcome");
    assert!(!outcome.skip_approvals_allowed);
    assert!(outcome.exact_unattended_rule);
    let Some(out_res) = outcome.approval_resource.as_ref() else {
        panic!("ideas_outcome missing approval_resource");
    };
    assert_eq!(
        out_res(&json!({"idea_id": Uuid::new_v4().to_string(), "outcome": "confirmed"})),
        "ideas://outcome/confirmed"
    );
}

#[tokio::test]
async fn tools_invoke_backend_and_validate_inputs() {
    let backend = Arc::new(FakeBackend::new());
    let plugin = IdeasPlugin::with_backend(Arc::clone(&backend) as Arc<dyn IdeasBackend>);
    let tools = plugin.tools();

    let Ok(started) = tools[0].call(json!({"topic": "zero-copy IPC"})).await else {
        panic!("ideas_start failed");
    };
    assert_eq!(started["ok"], true);
    assert_eq!(started["stage"], "pending");

    let bad_read = tools[1].call(json!({"run_id": "not-a-uuid"})).await;
    assert!(matches!(
        bad_read,
        Err(ToolInvokeError::HandlerFailed {
            code: Some(ref c), ..
        }) if c == "invalid_arguments"
    ));

    let Ok(read_ok) = tools[1]
        .call(json!({"run_id": backend.run_id.to_string()}))
        .await
    else {
        panic!("ideas_read failed");
    };
    assert_eq!(read_ok["ok"], true);

    let idea_id = Uuid::new_v4();
    let bad_expand = tools[2].call(json!({"idea_id": "not-a-uuid"})).await;
    assert!(matches!(
        bad_expand,
        Err(ToolInvokeError::HandlerFailed {
            code: Some(ref c), ..
        }) if c == "invalid_arguments"
    ));

    let Ok(expand_ok) = tools[2]
        .call(json!({
            "idea_id": idea_id.to_string(),
            "generate_followups": true
        }))
        .await
    else {
        panic!("ideas_expand failed");
    };
    assert_eq!(expand_ok["generate_followups"], true);

    let Ok(follow_ok) = tools[3]
        .call(json!({ "idea_id": idea_id.to_string() }))
        .await
    else {
        panic!("ideas_followups failed");
    };
    assert_eq!(follow_ok["stage"], "pending");

    let Ok(out_ok) = tools[4]
        .call(json!({
            "idea_id": idea_id.to_string(),
            "outcome": "confirmed",
            "note": "verified locally"
        }))
        .await
    else {
        panic!("ideas_outcome failed");
    };
    assert_eq!(out_ok["outcome"], "confirmed");

    plugin.shutdown().await;
    let Ok(calls) = backend.calls.lock() else {
        panic!("calls lock");
    };
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[5], "shutdown");
}

#[test]
fn idea_rows_include_ids_status_sources_and_parent() {
    let idea_id = Uuid::new_v4();
    let idea: porque::ideas::IdeaRecord = serde_json::from_value(json!({
        "id": idea_id,
        "run_id": Uuid::new_v4(),
        "agent_id": "owner",
        "claim": "Skip-list eviction for critical tokens",
        "mechanism": "Keep a skip list of user-marked tokens during cache eviction",
        "is_wild": false,
        "is_code": false,
        "novelty_rationale": "token-aware",
        "sources": [{
            "title": "Parent source",
            "url": "https://example.org/parent",
            "source": "web"
        }],
        "closest_match": null,
        "status": "selected",
        "rejection_reason": null,
        "test_status": "user_test_provided",
        "evidence": "run bench",
        "user_outcome": null,
        "outcome_note": null,
        "parent_idea_id": null,
        "created_at": "2026-12-30T00:00:00Z",
        "updated_at": "2026-12-30T00:00:00Z"
    }))
    .expect("idea record");
    let rows = idea_rows(&[idea]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], idea_id.to_string());
    assert_eq!(rows[0]["claim"], "Skip-list eviction for critical tokens");
    assert_eq!(
        rows[0]["mechanism"],
        "Keep a skip list of user-marked tokens during cache eviction"
    );
    assert_eq!(rows[0]["status"], "selected");
    assert_eq!(rows[0]["sources"][0]["url"], "https://example.org/parent");
    assert!(rows[0]["parent_idea_id"].is_null());
}

async fn insert_scoped_idea(
    store: &porque::ideas::InMemoryIdeaStore,
    scope: &porque::AgentScope,
) -> porque::ideas::IdeaRecord {
    let run = store
        .create_run(scope, "parent topic", None)
        .await
        .expect("run");
    store
        .insert_idea(
            scope,
            porque::ideas::NewIdeaRecord {
                run_id: run.id,
                claim: "Skip-list eviction for critical tokens".into(),
                mechanism: "Keep a skip list of user-marked tokens during cache eviction".into(),
                is_wild: false,
                is_code: false,
                novelty_rationale: "token-aware".into(),
                sources: vec![],
                closest_match: None,
                status: porque::ideas::IdeaStatus::Selected,
                rejection_reason: None,
                test_status: porque::ideas::IdeaTestStatus::UserTestProvided,
                evidence: "run bench".into(),
                embedding: vec![1.0, 0.0],
                parent_idea_id: None,
            },
        )
        .await
        .expect("idea")
}

#[tokio::test]
async fn expand_and_followups_reject_missing_or_foreign_scope_ids() {
    let store = porque::ideas::InMemoryIdeaStore::new();
    let owner_idea = insert_scoped_idea(&store, &porque::AgentScope::Owner).await;
    let chief_idea = insert_scoped_idea(&store, &porque::AgentScope::Chief).await;
    let missing = Uuid::new_v4();

    let loaded = require_idea_in_scope(
        &store,
        &porque::AgentScope::Owner,
        owner_idea.id,
        "ideas_expand_failed",
    )
    .await
    .expect("owner idea");
    assert_eq!(loaded.id, owner_idea.id);

    let missing_expand = require_idea_in_scope(
        &store,
        &porque::AgentScope::Owner,
        missing,
        "ideas_expand_failed",
    )
    .await;
    assert!(matches!(
        missing_expand,
        Err(ToolInvokeError::HandlerFailed {
            code: Some(ref c),
            ..
        }) if c == "ideas_expand_failed"
    ));

    let foreign_followups = require_idea_in_scope(
        &store,
        &porque::AgentScope::Owner,
        chief_idea.id,
        "ideas_followups_failed",
    )
    .await;
    assert!(matches!(
        foreign_followups,
        Err(ToolInvokeError::HandlerFailed {
            code: Some(ref c),
            ..
        }) if c == "ideas_followups_failed"
    ));
}
