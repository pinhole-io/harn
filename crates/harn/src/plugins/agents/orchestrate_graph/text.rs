use super::wave::format_wave_results;
use super::*;

#[async_trait]
impl GraphCall for IntegrateNode {
    async fn call(&self, _client: &superglue::Client, _state: &Value) -> Result<Value, GraphError> {
        if self.ctx.cancel.is_cancelled() {
            return Err(GraphError::Cancelled);
        }
        let parent_id = self.ctx.hub.conversation_id();
        let wave_ids = self.ctx.wave_ids.lock().await.clone();
        let outcome = self.ctx.agents.integrate_wave(&parent_id, &wave_ids).await;
        if let Some(run) = self.ctx.agents.wave_snapshot(&parent_id).await {
            let has_ready_pending = outcome.conflicts.is_empty()
                && run.tasks.iter().any(|task| {
                    wave_ids.contains(&task.id)
                        && task.brief.role.spec().awaits_verify
                        && task.status == TaskStatus::Pending
                        && super::super::swarm::deps_met(&run, task)
                });
            if has_ready_pending {
                return Ok(json!({ "next": "implement_wave" }));
            }
            let summary = format_wave_results(&run, &wave_ids, Some(&outcome));
            self.ctx.prep.lock().await.messages.push(TurnMessage {
                role: TurnRole::User,
                text: summary,
                images: Vec::new(),
            });
        }
        Ok(json!({ "next": "lead" }))
    }
}

pub(super) fn node_text(state: &Value, node: &str) -> String {
    state
        .get(node)
        .and_then(|value| value.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn report_text(state: &Value) -> String {
    for node in ["verify_wave", "repair_wave", "implement_wave", "lead"] {
        let text = node_text(state, node);
        if !text.is_empty() {
            return text;
        }
    }
    "Stopped: coding wave did not complete.".to_string()
}
