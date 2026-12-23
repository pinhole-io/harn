use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use porque::AgentScope;
use porque::ideas::{IdeaStore, IdeaUserOutcome};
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
You have the `ideas_start`, `ideas_read`, and `ideas_outcome` tools. \
Use `ideas_start` with a concise `topic` to launch a deep background run; it returns a `run_id` immediately. \
Use `ideas_read` with `run_id` (or omit `run_id` to list recent runs) to inspect stage, counts, queries, and selected ideas. \
Always report each idea's mechanism, novelty rationale, closest match, test status or user test, and grounded sources. \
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
                Some(view) => Ok(json!({
                    "ok": true,
                    "found": true,
                    "run": view,
                })),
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

/// Harn plugin exposing `ideas_start`, `ideas_read`, and `ideas_outcome`.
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

        vec![start, read, outcome]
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

#[cfg(test)]
mod tests {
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
        assert_eq!(regs.len(), 3);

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

        let outcome = &regs[2];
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
        let Ok(out_ok) = tools[2]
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
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3], "shutdown");
    }
}
