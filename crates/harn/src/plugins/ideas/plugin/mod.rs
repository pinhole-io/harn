use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use porque::AgentScope;
use porque::ideas::{IdeaExpansion, IdeaRecord, IdeaStore, IdeaUserOutcome};
use serde_json::{Value, json};
use superglue::tools::{Tool, ToolInvokeError, ToolSpec};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::prompting::{PromptContext, PromptSlot, PromptSlots};
use crate::turns::{PluginSpec, PluginTool, TurnPlugin};

pub(crate) const ID: &str = "ideas";
const SPEC: PluginSpec = PluginSpec::new(
    ID,
    "Generate novel, prior-work-checked ideas and record outcomes.",
);

const IDEAS_PROMPT: &str = "\
You have the `ideas_start`, `ideas_read`, `ideas_expand`, `ideas_followups`, and `ideas_outcome` tools. \
Use `ideas_start` with a concise `topic` to launch a deep background run; it returns a `run_id` immediately. \
Use `ideas_read` with `run_id` (or omit `run_id` to list recent runs) to inspect stage, counts, queries, decomposition, kept or dropped sparks, selected ideas, idea ids, and expansion summaries. \
If an idea looks promising but thin, call `ideas_expand` with that `idea_id` to search more deeply around its claim and mechanism. Set `generate_followups` only when you also want a follow-on ideas run. \
Call `ideas_followups` with an `idea_id` to generate refinements and next mechanisms from any stored idea, including ideas that were never expanded. \
Always report each idea's id, mechanism, novelty rationale, closest match, test status or user test, and grounded sources. \
Never treat `passed_automatic_test` as proof; only `ideas_outcome` with `confirmed` promotes an idea.";

#[async_trait]
pub(super) trait IdeasBackend: Send + Sync {
    async fn start(&self, topic: &str) -> Result<Value, ToolInvokeError>;
    async fn read(&self, run_id: Option<Uuid>, limit: usize) -> Result<Value, ToolInvokeError>;
    async fn record_outcome(
        &self,
        idea_id: Uuid,
        outcome: IdeaUserOutcome,
        note: Option<&str>,
    ) -> Result<Value, ToolInvokeError>;
    async fn expand(
        &self,
        idea_id: Uuid,
        generate_followups: bool,
    ) -> Result<Value, ToolInvokeError>;
    async fn followups(&self, idea_id: Uuid) -> Result<Value, ToolInvokeError>;
    async fn shutdown(&self);
}

struct LiveIdeasBackend {
    state: Arc<porque::AppState>,
    active: Arc<Mutex<HashMap<Uuid, Arc<AtomicBool>>>>,
}

impl LiveIdeasBackend {
    fn new(state: Arc<porque::AppState>) -> Self {
        Self {
            state,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

fn tool_error(code: &str, message: impl Into<String>) -> ToolInvokeError {
    ToolInvokeError::HandlerFailed {
        message: message.into(),
        code: Some(code.to_string()),
    }
}

#[async_trait]
impl IdeasBackend for LiveIdeasBackend {
    async fn start(&self, topic: &str) -> Result<Value, ToolInvokeError> {
        let engine = crate::ideas::build_ideas_engine(&self.state)
            .map_err(|message| tool_error("ideas_start_failed", message))?;
        let spawned = engine
            .start_background(AgentScope::Owner, topic)
            .await
            .map_err(|err| tool_error("ideas_start_failed", crate::fault::safe_error(&err)))?;
        let run_id = spawned.run.id;
        let cancel = Arc::clone(&spawned.cancel);
        self.active.lock().await.insert(run_id, cancel);
        let active = Arc::clone(&self.active);
        let handle = spawned.handle;
        tokio::spawn(async move {
            let _ = handle.await;
            active.lock().await.remove(&run_id);
        });
        Ok(json!({
            "ok": true,
            "run_id": run_id.to_string(),
            "topic": topic,
            "stage": "pending",
            "message": "Ideas run started in background. Call ideas_read with run_id to check progress and selected ideas."
        }))
    }

    async fn read(&self, run_id: Option<Uuid>, limit: usize) -> Result<Value, ToolInvokeError> {
        if let Some(run_id) = run_id {
            let view = self
                .state
                .idea_store
                .get_run(&AgentScope::Owner, run_id)
                .await
                .map_err(|err| tool_error("ideas_read_failed", crate::fault::safe_error(&err)))?;
            match view {
                Some(view) => {
                    let ideas = self
                        .state
                        .idea_store
                        .list_ideas_for_run(&AgentScope::Owner, run_id)
                        .await
                        .map_err(|err| {
                            tool_error("ideas_read_failed", crate::fault::safe_error(&err))
                        })?;
                    let expansions = collect_expansion_summaries(
                        self.state.idea_store.as_ref(),
                        &AgentScope::Owner,
                        &ideas,
                    )
                    .await
                    .map_err(|err| tool_error("ideas_read_failed", err))?;
                    Ok(json!({
                        "ok": true,
                        "found": true,
                        "run": view,
                        "ideas": idea_rows(&ideas),
                        "expansions": expansions,
                    }))
                }
                None => Ok(json!({
                    "ok": true,
                    "found": false,
                    "run_id": run_id.to_string(),
                })),
            }
        } else {
            let runs = self
                .state
                .idea_store
                .list_runs(&AgentScope::Owner, i64::try_from(limit).unwrap_or(10))
                .await
                .map_err(|err| tool_error("ideas_read_failed", crate::fault::safe_error(&err)))?;
            Ok(json!({
                "ok": true,
                "runs": runs,
            }))
        }
    }

    async fn record_outcome(
        &self,
        idea_id: Uuid,
        outcome: IdeaUserOutcome,
        note: Option<&str>,
    ) -> Result<Value, ToolInvokeError> {
        let updated = self
            .state
            .idea_store
            .record_outcome(&AgentScope::Owner, idea_id, outcome, note)
            .await
            .map_err(|err| tool_error("ideas_outcome_failed", crate::fault::safe_error(&err)))?;
        Ok(json!({
            "ok": true,
            "updated": updated,
            "idea_id": idea_id.to_string(),
            "outcome": outcome.as_str(),
        }))
    }

    async fn expand(
        &self,
        idea_id: Uuid,
        generate_followups: bool,
    ) -> Result<Value, ToolInvokeError> {
        require_idea_in_scope(
            self.state.idea_store.as_ref(),
            &AgentScope::Owner,
            idea_id,
            "ideas_expand_failed",
        )
        .await?;
        let engine = crate::ideas::build_ideas_engine(&self.state)
            .map_err(|message| tool_error("ideas_expand_failed", message))?;
        let idea = engine
            .start_expand_background(AgentScope::Owner, idea_id, generate_followups)
            .await
            .map_err(|err| tool_error("ideas_expand_failed", crate::fault::safe_error(&err)))?;
        Ok(json!({
            "ok": true,
            "idea_id": idea.id.to_string(),
            "claim": idea.claim,
            "generate_followups": generate_followups,
            "message": "Idea expansion started in background. Call ideas_read with the idea's run_id to inspect the stored report."
        }))
    }

    async fn followups(&self, idea_id: Uuid) -> Result<Value, ToolInvokeError> {
        require_idea_in_scope(
            self.state.idea_store.as_ref(),
            &AgentScope::Owner,
            idea_id,
            "ideas_followups_failed",
        )
        .await?;
        let engine = crate::ideas::build_ideas_engine(&self.state)
            .map_err(|message| tool_error("ideas_followups_failed", message))?;
        let spawned = engine
            .start_followups(AgentScope::Owner, idea_id)
            .await
            .map_err(|err| tool_error("ideas_followups_failed", crate::fault::safe_error(&err)))?;
        let run_id = spawned.run.id;
        let cancel = Arc::clone(&spawned.cancel);
        self.active.lock().await.insert(run_id, cancel);
        let active = Arc::clone(&self.active);
        let handle = spawned.handle;
        tokio::spawn(async move {
            let _ = handle.await;
            active.lock().await.remove(&run_id);
        });
        Ok(json!({
            "ok": true,
            "run_id": run_id.to_string(),
            "idea_id": idea_id.to_string(),
            "parent_idea_id": idea_id.to_string(),
            "stage": "pending",
            "message": "Follow-on ideas run started in background. Call ideas_read with run_id to check progress and selected ideas."
        }))
    }

    async fn shutdown(&self) {
        let flags: Vec<Arc<AtomicBool>> = {
            let mut active = self.active.lock().await;
            active.drain().map(|(_, flag)| flag).collect()
        };
        for flag in flags {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// Harn plugin exposing ideas generation, expansion, follow-ups, and outcomes.
pub(crate) struct IdeasPlugin {
    backend: Option<Arc<dyn IdeasBackend>>,
}

impl IdeasPlugin {
    pub(crate) fn new(state: Option<Arc<porque::AppState>>) -> Self {
        Self {
            backend: state
                .map(|state| Arc::new(LiveIdeasBackend::new(state)) as Arc<dyn IdeasBackend>),
        }
    }

    #[cfg(test)]
    pub(super) fn with_backend(backend: Arc<dyn IdeasBackend>) -> Self {
        Self {
            backend: Some(backend),
        }
    }

    fn tool_list(&self) -> Vec<PluginTool> {
        let mut start = PluginTool::new(Arc::new(IdeasStartTool {
            backend: self.backend.clone(),
        }));
        start.approval_resource = Some(Arc::new(|_| "ideas://start".to_string()));
        start.approval_detail = Some(
            "Start a deep background ideas run using Charlotte papers/web research, cross-scope memory slices, and sandboxed code testing.",
        );
        start.skip_approvals_allowed = false;
        start.exact_unattended_rule = true;
        start.audit_arguments = Some(Arc::new(audit_start_args));

        let mut read = PluginTool::new(Arc::new(IdeasReadTool {
            backend: self.backend.clone(),
        }));
        read.audit_arguments = Some(Arc::new(audit_read_args));

        let mut outcome = PluginTool::new(Arc::new(IdeasOutcomeTool {
            backend: self.backend.clone(),
        }));
        outcome.approval_resource = Some(Arc::new(outcome_resource));
        outcome.approval_detail =
            Some("Record user confirmation, dismissal, or test feedback for a generated idea.");
        outcome.skip_approvals_allowed = false;
        outcome.exact_unattended_rule = true;
        outcome.audit_arguments = Some(Arc::new(audit_outcome_args));

        let mut expand = PluginTool::new(Arc::new(IdeasExpandTool {
            backend: self.backend.clone(),
        }));
        expand.approval_resource = Some(Arc::new(|_| "ideas://expand".to_string()));
        expand.approval_detail = Some(
            "Expand research on one stored idea using Charlotte topic research, and optionally start a follow-on ideas run.",
        );
        expand.skip_approvals_allowed = false;
        expand.exact_unattended_rule = true;
        expand.audit_arguments = Some(Arc::new(audit_expand_args));

        let mut followups = PluginTool::new(Arc::new(IdeasFollowupsTool {
            backend: self.backend.clone(),
        }));
        followups.approval_resource = Some(Arc::new(|_| "ideas://followups".to_string()));
        followups.approval_detail = Some(
            "Start a background ideas run that generates refinements and next mechanisms from one stored idea.",
        );
        followups.skip_approvals_allowed = false;
        followups.exact_unattended_rule = true;
        followups.audit_arguments = Some(Arc::new(audit_followups_args));

        vec![start, read, expand, followups, outcome]
    }
}

impl TurnPlugin for IdeasPlugin {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.tool_list().into_iter().map(|t| t.tool).collect()
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tool_list()
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move {
            if self.backend.is_some() {
                slots.add(PromptSlot::StablePlugin, IDEAS_PROMPT)?;
            }
            Ok(())
        })
    }

    fn shutdown<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Some(backend) = &self.backend {
                backend.shutdown().await;
            }
        })
    }
}

pub(super) async fn require_idea_in_scope(
    store: &dyn IdeaStore,
    scope: &AgentScope,
    idea_id: Uuid,
    fail_code: &str,
) -> Result<IdeaRecord, ToolInvokeError> {
    match store.get_idea(scope, idea_id).await {
        Ok(Some(idea)) => Ok(idea),
        Ok(None) => Err(tool_error(
            fail_code,
            format!("idea {idea_id} not found in scope"),
        )),
        Err(err) => Err(tool_error(fail_code, crate::fault::safe_error(&err))),
    }
}

fn require_backend<'a>(
    backend: &'a Option<Arc<dyn IdeasBackend>>,
    tool: &str,
) -> Result<&'a Arc<dyn IdeasBackend>, ToolInvokeError> {
    backend.as_ref().ok_or_else(|| {
        tool_error(
            "ideas_unavailable",
            format!("{tool}: ideas plugin requires Porque AppState (Postgres + embeddings)"),
        )
    })
}

fn clip_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .take(max_chars)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn audit_start_args(args: &Value) -> Value {
    let topic = args
        .get("topic")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 180))
        .unwrap_or_default();
    json!({ "topic": topic })
}

fn audit_read_args(args: &Value) -> Value {
    let run_id = args
        .get("run_id")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 64));
    let limit = args.get("limit").and_then(Value::as_u64);
    json!({ "run_id": run_id, "limit": limit })
}

fn outcome_resource(args: &Value) -> String {
    let outcome = args
        .get("outcome")
        .and_then(Value::as_str)
        .and_then(IdeaUserOutcome::parse)
        .map(IdeaUserOutcome::as_str)
        .unwrap_or("unknown");
    format!("ideas://outcome/{outcome}")
}

fn audit_expand_args(args: &Value) -> Value {
    let idea_id = args
        .get("idea_id")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 64))
        .unwrap_or_default();
    let generate_followups = args
        .get("generate_followups")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    json!({ "idea_id": idea_id, "generate_followups": generate_followups })
}

fn audit_followups_args(args: &Value) -> Value {
    let idea_id = args
        .get("idea_id")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 64))
        .unwrap_or_default();
    json!({ "idea_id": idea_id })
}

fn idea_rows(ideas: &[IdeaRecord]) -> Vec<Value> {
    ideas
        .iter()
        .map(|idea| {
            json!({
                "id": idea.id,
                "claim": idea.claim,
                "mechanism": idea.mechanism,
                "status": idea.status,
                "sources": idea.sources,
                "parent_idea_id": idea.parent_idea_id,
                "novelty_rationale": idea.novelty_rationale,
                "closest_match": idea.closest_match,
                "test_status": idea.test_status,
                "evidence": idea.evidence,
                "is_wild": idea.is_wild,
                "is_code": idea.is_code,
            })
        })
        .collect()
}

async fn collect_expansion_summaries(
    store: &dyn IdeaStore,
    scope: &AgentScope,
    ideas: &[IdeaRecord],
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for idea in ideas {
        let expansions = store
            .list_expansions_for_idea(scope, idea.id)
            .await
            .map_err(|err| crate::fault::safe_error(&err))?;
        for expansion in expansions {
            out.push(expansion_summary(&expansion));
        }
    }
    Ok(out)
}

fn expansion_summary(expansion: &IdeaExpansion) -> Value {
    let report: String = expansion.report.chars().take(400).collect();
    json!({
        "id": expansion.id,
        "idea_id": expansion.idea_id,
        "created_at": expansion.created_at,
        "report": report,
        "sources": expansion.sources,
    })
}

fn parse_idea_id(arguments: &Value) -> Result<Uuid, ToolInvokeError> {
    let raw_id = arguments
        .get("idea_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| tool_error("invalid_arguments", "idea_id is required"))?;
    Uuid::parse_str(raw_id)
        .map_err(|_| tool_error("invalid_arguments", "idea_id must be a valid UUID"))
}

fn audit_outcome_args(args: &Value) -> Value {
    let idea_id = args
        .get("idea_id")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 64))
        .unwrap_or_default();
    let outcome = args
        .get("outcome")
        .and_then(Value::as_str)
        .map(|s| clip_text(s, 32))
        .unwrap_or_default();
    json!({ "idea_id": idea_id, "outcome": outcome })
}

struct IdeasStartTool {
    backend: Option<Arc<dyn IdeasBackend>>,
}

#[async_trait]
impl Tool for IdeasStartTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ideas_start",
            json!({
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 500,
                        "description": "Topic or problem statement to generate novel ideas for."
                    }
                },
                "required": ["topic"],
                "additionalProperties": false
            }),
        )
        .with_description(
            "Start a deep background ideas generation run and return its run_id immediately.",
        )
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let backend = require_backend(&self.backend, "ideas_start")?;
        let topic = arguments
            .get("topic")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| tool_error("invalid_arguments", "topic must be a non-empty string"))?;
        backend.start(topic).await
    }
}

struct IdeasReadTool {
    backend: Option<Arc<dyn IdeasBackend>>,
}

#[async_trait]
impl Tool for IdeasReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ideas_read",
            json!({
                "type": "object",
                "properties": {
                    "run_id": {
                        "type": "string",
                        "description": "UUID of a specific ideas run. Omit to list recent runs."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 50,
                        "description": "Maximum number of runs to return when run_id is omitted (default 10)."
                    }
                },
                "additionalProperties": false
            }),
        )
        .with_description(
            "Read progress and selected ideas for one ideas run, or list recent ideas runs.",
        )
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let backend = require_backend(&self.backend, "ideas_read")?;
        let run_id = match arguments.get("run_id").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed = Uuid::parse_str(raw.trim())
                    .map_err(|_| tool_error("invalid_arguments", "run_id must be a valid UUID"))?;
                Some(parsed)
            }
            _ => None,
        };
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(10).clamp(1, 50))
            .unwrap_or(10);
        backend.read(run_id, limit).await
    }
}

struct IdeasOutcomeTool {
    backend: Option<Arc<dyn IdeasBackend>>,
}

#[async_trait]
impl Tool for IdeasOutcomeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ideas_outcome",
            json!({
                "type": "object",
                "properties": {
                    "idea_id": {
                        "type": "string",
                        "description": "UUID of the idea to update."
                    },
                    "outcome": {
                        "type": "string",
                        "enum": ["confirmed", "dismissed", "tested_ok", "tested_failed"],
                        "description": "Outcome reported by the user."
                    },
                    "note": {
                        "type": "string",
                        "maxLength": 1000,
                        "description": "Optional note explaining the outcome."
                    }
                },
                "required": ["idea_id", "outcome"],
                "additionalProperties": false
            }),
        )
        .with_description("Record user feedback or confirmation on a generated idea.")
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let backend = require_backend(&self.backend, "ideas_outcome")?;
        let raw_id = arguments
            .get("idea_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| tool_error("invalid_arguments", "idea_id is required"))?;
        let idea_id = Uuid::parse_str(raw_id)
            .map_err(|_| tool_error("invalid_arguments", "idea_id must be a valid UUID"))?;
        let raw_outcome = arguments
            .get("outcome")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| tool_error("invalid_arguments", "outcome is required"))?;
        let outcome = IdeaUserOutcome::parse(raw_outcome).ok_or_else(|| {
            tool_error(
                "invalid_arguments",
                "outcome must be one of confirmed, dismissed, tested_ok, tested_failed",
            )
        })?;
        let note = arguments
            .get("note")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        backend.record_outcome(idea_id, outcome, note).await
    }
}

struct IdeasExpandTool {
    backend: Option<Arc<dyn IdeasBackend>>,
}

#[async_trait]
impl Tool for IdeasExpandTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ideas_expand",
            json!({
                "type": "object",
                "properties": {
                    "idea_id": {
                        "type": "string",
                        "description": "UUID of the stored idea to research more deeply."
                    },
                    "generate_followups": {
                        "type": "boolean",
                        "description": "When true, start a follow-on ideas run after the expansion is saved. Default false."
                    }
                },
                "required": ["idea_id"],
                "additionalProperties": false
            }),
        )
        .with_description(
            "Expand research on one stored idea and save the cited report. Optionally generate follow-on ideas.",
        )
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let backend = require_backend(&self.backend, "ideas_expand")?;
        let idea_id = parse_idea_id(&arguments)?;
        let generate_followups = arguments
            .get("generate_followups")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        backend.expand(idea_id, generate_followups).await
    }
}

struct IdeasFollowupsTool {
    backend: Option<Arc<dyn IdeasBackend>>,
}

#[async_trait]
impl Tool for IdeasFollowupsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ideas_followups",
            json!({
                "type": "object",
                "properties": {
                    "idea_id": {
                        "type": "string",
                        "description": "UUID of the stored idea to generate follow-on ideas from."
                    }
                },
                "required": ["idea_id"],
                "additionalProperties": false
            }),
        )
        .with_description(
            "Start a background ideas run that generates refinements, variants, and next mechanisms from one stored idea.",
        )
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let backend = require_backend(&self.backend, "ideas_followups")?;
        let idea_id = parse_idea_id(&arguments)?;
        backend.followups(idea_id).await
    }
}

#[cfg(test)]
mod tests;
