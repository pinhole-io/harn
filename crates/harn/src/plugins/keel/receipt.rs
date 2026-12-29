use super::*;

pub(super) async fn after_tool(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    agents: Option<&crate::plugins::agents::AgentCoordinator>,
    notice: &ToolNotice<'_>,
) -> Result<(), TurnError> {
    if notice.point != ToolPoint::Result {
        return Ok(());
    }
    let mut body = notice.result.cloned().unwrap_or(serde_json::Value::Null);
    if notice.name == "read" && notice.ok {
        body = with_read_path(body, notice.arguments);
    }
    if notice.name == "agents" || notice.name == "dispatch" {
        carry_tool_children(
            verifier,
            parent,
            sources,
            receipts,
            agents,
            notice.name,
            &body,
        )
        .await;
        return Ok(());
    }
    let (session_id, agent_id) = ids(parent)?;
    match verifier
        .after_tool(ToolResult {
            tool: notice.name.to_string(),
            ok: notice.ok,
            body,
            session_id,
            agent_id,
        })
        .await
    {
        Ok(stored) => {
            if let Ok(id) = SourceId::new(stored.source_id) {
                remember(sources, id);
            }
            Ok(())
        }
        Err(err) => {
            tracing::info!(hook = "tool_result", error = %err, "keel source skipped");
            Ok(())
        }
    }
}

pub(super) fn with_read_path(
    body: serde_json::Value,
    arguments: &serde_json::Value,
) -> serde_json::Value {
    let Some(path) = arguments.get("path").and_then(|value| value.as_str()) else {
        return body;
    };
    if path.is_empty() {
        return body;
    }
    let serde_json::Value::Object(mut object) = body else {
        return body;
    };
    if object.contains_key("path") {
        return serde_json::Value::Object(object);
    }
    object.insert(
        "path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    serde_json::Value::Object(object)
}

pub(super) async fn carry_tool_children(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    agents: Option<&crate::plugins::agents::AgentCoordinator>,
    tool: &str,
    body: &serde_json::Value,
) {
    if tool == "agents" {
        let Some(agents) = agents else {
            return;
        };
        for record_id in record_ids(body) {
            let Some(child_id) = agents.child_conversation_id(parent, &record_id) else {
                continue;
            };
            let Some(receipt_id) = lookup_receipt(receipts, &child_id) else {
                tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
                continue;
            };
            carry_receipt(verifier, parent, sources, &child_id, receipt_id).await;
        }
        return;
    }
    for child_id in direct_conversation_ids(body) {
        let Some(receipt_id) = lookup_receipt(receipts, &child_id) else {
            tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
            continue;
        };
        carry_receipt(verifier, parent, sources, &child_id, receipt_id).await;
    }
}

pub(super) fn record_ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids = Vec::new();
    collect_record_ids(body, &mut ids);
    ids
}

pub(super) fn collect_record_ids(body: &serde_json::Value, ids: &mut Vec<String>) {
    match body {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_record_ids(item, ids);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(|value| value.as_str()) {
                ids.push(id.to_string());
            }
            if let Some(agents) = map.get("agents") {
                collect_record_ids(agents, ids);
            }
        }
        _ => {}
    }
}

pub(super) fn direct_conversation_ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids = Vec::new();
    for key in ["conversation_id", "last_conversation_id"] {
        if let Some(id) = body
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|id| !id.is_empty())
        {
            ids.push(id.to_string());
        }
    }
    ids
}

pub(super) async fn carry_receipt(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    child_id: &str,
    receipt_id: VerificationId,
) {
    let (session_id, parent_agent_id) = match ids(parent) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::info!(
                hook = "subagent",
                error = err.message,
                "keel receipt skipped"
            );
            return;
        }
    };
    let Ok(child_agent_id) = AgentId::new(child_id) else {
        tracing::info!(hook = "subagent", "keel receipt skipped");
        return;
    };
    let decision = match verifier
        .before_subagent_return(ChildReturn {
            session_id,
            parent_agent_id,
            child_agent_id,
            receipt_id: Some(receipt_id),
            handoff: None,
            notes: None,
        })
        .await
    {
        Ok(decision) => decision,
        Err(err) => {
            tracing::info!(hook = "subagent", error = %err, "keel receipt skipped");
            return;
        }
    };
    if !decision.allowed {
        tracing::info!(hook = "subagent", "keel receipt skipped");
        return;
    }
    if let Some(source) = decision.receipt_source {
        remember(sources, source);
        tracing::info!(hook = "subagent", "keel receipt carried");
    }
}

pub(super) fn lookup_receipt(
    receipts: &ChildReceipts,
    conversation: &str,
) -> Option<VerificationId> {
    let guard = receipts.lock().ok()?;
    guard
        .iter()
        .rev()
        .find(|(id, _)| id == conversation)
        .map(|(_, id)| id.clone())
}

pub(super) fn remember_receipt(receipts: &ChildReceipts, conversation: &str, id: VerificationId) {
    let Ok(mut guard) = receipts.lock() else {
        return;
    };
    guard.retain(|(item, _)| item != conversation);
    guard.push((conversation.to_string(), id));
    if guard.len() > MAX_CHILD_RECEIPTS {
        let extra = guard.len() - MAX_CHILD_RECEIPTS;
        guard.drain(0..extra);
    }
}

pub(super) fn forget_receipt(receipts: &ChildReceipts, conversation: &str) {
    if let Ok(mut guard) = receipts.lock() {
        guard.retain(|(item, _)| item != conversation);
    }
}

pub(super) fn remember(sources: &Mutex<Vec<SourceId>>, id: SourceId) {
    let Ok(mut guard) = sources.lock() else {
        return;
    };
    guard.retain(|item| item.as_str() != id.as_str());
    guard.push(id);
    if guard.len() > MAX_TURN_SOURCES {
        let extra = guard.len() - MAX_TURN_SOURCES;
        guard.drain(0..extra);
    }
}

pub(super) async fn before_finish(
    verifier: &dyn Verifier,
    parent: &str,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    done: &mut TurnDone,
) -> Result<(), TurnError> {
    let (session_id, agent_id) = match ids(parent) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::info!(hook = "reply", error = err.message, "keel blocked");
            return Err(err);
        }
    };
    let inputs = sources
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let decision = match verifier
        .before_finish(TurnClose {
            session_id,
            agent_id,
            assistant_text: done.assistant_text.clone(),
            inputs,
        })
        .await
    {
        Ok(decision) => decision,
        Err(_) => {
            tracing::info!(hook = "reply", error = UNAVAILABLE, "keel blocked");
            return Err(TurnError {
                message: UNAVAILABLE,
            });
        }
    };
    if decision.allowed {
        if let Some(id) = decision.verification_id {
            remember_receipt(receipts, parent, id);
        }
        if let Some(rendered) = decision.rendered_text.filter(|text| !text.is_empty()) {
            done.assistant_text = rendered;
        }
        tracing::info!(hook = "reply", "keel allowed");
        return Ok(());
    }
    forget_receipt(receipts, parent);
    if decision
        .feedback
        .iter()
        .any(|item| item.reason_code == ReasonCode::SourceInvalid)
        && let Ok(mut guard) = sources.lock()
    {
        guard.clear();
    }
    for item in &decision.feedback {
        done.assistant_text.push_str("\n\n");
        done.assistant_text.push_str(&reason_name(item.reason_code));
        done.assistant_text.push_str(": ");
        done.assistant_text.push_str(&item.detail);
    }
    tracing::info!(hook = "reply", "keel unverified");
    Ok(())
}

pub(super) fn reason_name(code: ReasonCode) -> String {
    match serde_json::to_value(code) {
        Ok(value) => match value.as_str() {
            Some(name) => name.to_string(),
            None => "unverified".to_string(),
        },
        Err(_) => "unverified".to_string(),
    }
}

pub(super) async fn before_return(
    verifier: &dyn Verifier,
    sources: &Mutex<Vec<SourceId>>,
    receipts: &ChildReceipts,
    child: &ChildReturnNotice<'_>,
) -> Result<(), TurnError> {
    if let Some(token) = receipt_token(child.child_text)
        && let Ok(receipt_id) = VerificationId::new(token)
    {
        carry_receipt(verifier, child.parent_id, sources, "child", receipt_id).await;
    }
    for child_id in &child.child_ids {
        let Some(receipt_id) = lookup_receipt(receipts, child_id) else {
            tracing::info!(hook = "subagent", child = %child_id, "keel receipt missing");
            continue;
        };
        carry_receipt(verifier, child.parent_id, sources, child_id, receipt_id).await;
    }
    Ok(())
}

pub(super) fn note(hook: &'static str, result: Result<(), TurnError>) -> Result<(), TurnError> {
    match &result {
        Ok(()) => tracing::info!(hook, "keel allowed"),
        Err(err) => tracing::info!(hook, error = err.message, "keel blocked"),
    }
    result
}

pub(super) fn ids(parent: &str) -> Result<(SessionId, AgentId), TurnError> {
    let session_id = SessionId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    let agent_id = AgentId::new(parent).map_err(|_| TurnError {
        message: UNAVAILABLE,
    })?;
    Ok((session_id, agent_id))
}

pub(super) fn receipt_token(text: &str) -> Option<String> {
    let marker = "keel-receipt:";
    let start = text.find(marker)? + marker.len();
    let id: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':'))
        .collect();
    if id.is_empty() { None } else { Some(id) }
}

pub(super) fn open_keel(db: PathBuf, policy_path: PathBuf) -> Result<Keel, String> {
    let bytes = std::fs::read(policy_path).map_err(|err| err.to_string())?;
    let raw = std::env::var("KEEL_VERIFYING_KEY")
        .map_err(|_| "KEEL_VERIFYING_KEY is required".to_string())?;
    keel::open_sqlite(&db, &bytes, &raw).map_err(|err| err.to_string())
}

pub(super) fn open_keel_with(
    db: PathBuf,
    policy_path: PathBuf,
    decider: Arc<dyn Decider>,
    model: &str,
) -> Result<Keel, String> {
    let bytes = std::fs::read(policy_path).map_err(|err| err.to_string())?;
    let raw = std::env::var("KEEL_VERIFYING_KEY")
        .map_err(|_| "KEEL_VERIFYING_KEY is required".to_string())?;
    keel::open_sqlite_with(
        &db,
        &bytes,
        &raw,
        decider,
        keel::Thresholds::for_model(model),
    )
    .map_err(|err| err.to_string())
}
