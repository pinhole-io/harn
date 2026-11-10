//! Pluggable verifiers keyed by id.

use std::collections::HashMap;
use std::sync::Arc;

use super::state::RunState;

/// Built-in verifier that records no check.
pub(crate) const UNCHECKED_ID: &str = "unchecked";
pub(crate) const CODE_ID: &str = "code";
pub(crate) const CONFIG_ID: &str = "config";

/// Shared verifier result shape.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VerifyResult {
    pub(crate) ok: bool,
    pub(crate) evidence: String,
    pub(crate) confidence: f32,
}

/// One verifier implementation.
#[async_trait::async_trait]
pub(crate) trait Verifier: Send + Sync {
    fn id(&self) -> &'static str;

    async fn verify(
        &self,
        state: &RunState,
        tools: &superglue::tools::ToolRegistry,
    ) -> VerifyResult;
}

/// Registry of verifiers available to the control machine.
#[derive(Clone, Default)]
pub(crate) struct VerifierRegistry {
    verifiers: HashMap<String, Arc<dyn Verifier>>,
}

impl VerifierRegistry {
    pub(crate) fn with_builtins() -> Self {
        let mut registry = Self::default();
        registry.register(Arc::new(Unchecked));
        registry.register(Arc::new(CodeVerifier));
        registry.register(Arc::new(ConfigVerifier));
        registry
    }

    pub(crate) fn register(&mut self, verifier: Arc<dyn Verifier>) {
        self.verifiers.insert(verifier.id().to_string(), verifier);
    }

    pub(crate) fn get(&self, id: &str) -> Arc<dyn Verifier> {
        self.verifiers
            .get(id)
            .cloned()
            .unwrap_or_else(|| Arc::new(Unchecked) as Arc<dyn Verifier>)
    }
}

struct Unchecked;

#[async_trait::async_trait]
impl Verifier for Unchecked {
    fn id(&self) -> &'static str {
        UNCHECKED_ID
    }

    async fn verify(
        &self,
        state: &RunState,
        _tools: &superglue::tools::ToolRegistry,
    ) -> VerifyResult {
        VerifyResult {
            ok: true,
            evidence: format!("unchecked against criteria: {}", state.success_criteria),
            confidence: 0.0,
        }
    }
}

struct CodeVerifier;

#[async_trait::async_trait]
impl Verifier for CodeVerifier {
    fn id(&self) -> &'static str {
        CODE_ID
    }

    async fn verify(
        &self,
        state: &RunState,
        tools: &superglue::tools::ToolRegistry,
    ) -> VerifyResult {
        observe_with_shell(
            tools,
            state,
            "cargo test --quiet",
            "code tests / build observation",
        )
        .await
    }
}

struct ConfigVerifier;

#[async_trait::async_trait]
impl Verifier for ConfigVerifier {
    fn id(&self) -> &'static str {
        CONFIG_ID
    }

    async fn verify(
        &self,
        state: &RunState,
        tools: &superglue::tools::ToolRegistry,
    ) -> VerifyResult {
        if tool_available(tools, "read").await {
            let path = config_path_hint(state);
            match tools
                .invoke("read", serde_json::json!({ "path": path }))
                .await
            {
                Ok(value) => VerifyResult {
                    ok: true,
                    evidence: format!("re-read {path}: {}", shorten(&value.to_string(), 512)),
                    confidence: 0.6,
                },
                Err(err) => VerifyResult {
                    ok: false,
                    evidence: format!("config re-read failed: {}", crate::fault::safe_error(&err)),
                    confidence: 0.8,
                },
            }
        } else {
            VerifyResult {
                ok: true,
                evidence: "config verifier skipped: read tool unavailable".to_string(),
                confidence: 0.0,
            }
        }
    }
}

async fn observe_with_shell(
    tools: &superglue::tools::ToolRegistry,
    state: &RunState,
    command: &str,
    label: &str,
) -> VerifyResult {
    if !tool_available(tools, "shell").await {
        return VerifyResult {
            ok: true,
            evidence: format!("{label} skipped: shell unavailable"),
            confidence: 0.0,
        };
    }
    let command = if state.notes.contains("verify:") {
        state
            .notes
            .lines()
            .find_map(|line| line.strip_prefix("verify:"))
            .map(str::trim)
            .unwrap_or(command)
    } else {
        command
    };
    match tools
        .invoke("shell", serde_json::json!({ "command": command }))
        .await
    {
        Ok(value) => {
            let text = value.to_string();
            let failed = shell_failed(&value);
            VerifyResult {
                ok: !failed,
                evidence: format!("{label}: {}", shorten(&text, 512)),
                confidence: 0.7,
            }
        }
        Err(err) => VerifyResult {
            ok: false,
            evidence: format!("{label} failed: {}", crate::fault::safe_error(&err)),
            confidence: 0.8,
        },
    }
}

async fn tool_available(tools: &superglue::tools::ToolRegistry, name: &str) -> bool {
    tools
        .list_specs()
        .await
        .iter()
        .any(|spec| spec.name == name)
}

fn config_path_hint(state: &RunState) -> &str {
    state
        .notes
        .lines()
        .find_map(|line| line.strip_prefix("config_path:"))
        .map(str::trim)
        .unwrap_or("config.toml")
}

fn shell_failed(value: &serde_json::Value) -> bool {
    let rejected = value.get("ok").and_then(serde_json::Value::as_bool) == Some(false);
    let exit = value.get("exit_code").and_then(serde_json::Value::as_i64);
    rejected || exit.is_some_and(|code| code != 0)
}

fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_string()
    } else {
        format!("{}…", &text[..max])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turns::control::state::{Budget, Lane, TaskType};

    fn sample_state(verifier_id: &str) -> RunState {
        RunState {
            workflow_id: "chat".to_string(),
            lane: Lane::ToolLoop,
            task_type: TaskType::Chat,
            success_criteria: "done".to_string(),
            verifier_id: verifier_id.to_string(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 0,
            failure_signatures: Vec::new(),
            budget: Budget::for_lane(Lane::ToolLoop),
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        }
    }

    #[test]
    fn exit_zero_passes_and_a_nonzero_exit_fails() {
        assert!(!shell_failed(&serde_json::json!({
            "ok": true,
            "exit_code": 0
        })));
        assert!(shell_failed(
            &serde_json::json!({"ok": true, "exit_code": 1})
        ));
        assert!(shell_failed(
            &serde_json::json!({"ok": false, "exit_code": 0})
        ));
    }

    #[tokio::test]
    async fn unchecked_reports_zero_confidence() {
        let registry = VerifierRegistry::with_builtins();
        let tools = superglue::tools::ToolRegistry::new();
        let result = registry
            .get(UNCHECKED_ID)
            .verify(&sample_state(UNCHECKED_ID), &tools)
            .await;
        assert!(result.ok);
        assert_eq!(result.confidence, 0.0);
    }

    #[tokio::test]
    async fn unknown_verifier_uses_unchecked() {
        let registry = VerifierRegistry::with_builtins();
        assert_eq!(registry.get("missing").id(), UNCHECKED_ID);
    }
}
