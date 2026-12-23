//! Code and config checks for the coding agent.

use std::sync::Arc;

use crate::turns::control::{
    CODE_ID, CONFIG_ID, RunState, Verifier, VerifierRegistry, VerifyResult,
};

struct CodeVerifier {
    policy: std::sync::Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
}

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
        let policy = read_policy(&self.policy);
        let Some(command) = detect_code_command(&policy, &state.notes, tools).await else {
            return VerifyResult {
                ok: true,
                evidence: "code verifier skipped: no build tool detected".to_string(),
                confidence: 0.0,
            };
        };
        observe_with_shell(tools, state, &command, "code tests / build observation").await
    }
}

struct ConfigVerifier {
    policy: std::sync::Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
}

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
            let policy = read_policy(&self.policy);
            let path = config_path_hint(&policy, state);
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

const MAX_SHELL_EVIDENCE_BYTES: usize = 2_048;

pub(crate) fn code_command(policy: &harn_lua::PolicySpec, notes: &str) -> Option<String> {
    if let Some(command) = note_value(notes, "verify:") {
        return Some(command);
    }
    policy.code_command().map(str::to_string)
}

async fn detect_code_command(
    policy: &harn_lua::PolicySpec,
    notes: &str,
    tools: &superglue::tools::ToolRegistry,
) -> Option<String> {
    if let Some(command) = code_command(policy, notes) {
        return Some(command);
    }
    if tool_available(tools, "read").await
        && tools
            .invoke(
                "read",
                serde_json::json!({ "path": "Cargo.toml", "limit": 1 }),
            )
            .await
            .is_ok()
    {
        return Some("cargo test --quiet".to_string());
    }
    if tool_available(tools, "ls").await
        && let Ok(listed) = tools.invoke("ls", serde_json::json!({ "path": "." })).await
        && listed.to_string().contains("Cargo.toml")
    {
        return Some("cargo test --quiet".to_string());
    }
    None
}

fn note_value(notes: &str, prefix: &str) -> Option<String> {
    if !notes.contains(prefix) {
        return None;
    }
    notes
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn read_policy(slot: &std::sync::RwLock<harn_lua::PolicySpec>) -> harn_lua::PolicySpec {
    match slot.read() {
        Ok(policy) => policy.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

async fn observe_with_shell(
    tools: &superglue::tools::ToolRegistry,
    _state: &RunState,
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
    match tools
        .invoke("shell", serde_json::json!({ "command": command }))
        .await
    {
        Ok(value) => {
            let text = shell_output_text(&value);
            let failed = shell_failed(&value);
            VerifyResult {
                ok: !failed,
                evidence: format!("{label}: {}", shorten_tail(&text, MAX_SHELL_EVIDENCE_BYTES)),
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

fn shell_output_text(value: &serde_json::Value) -> String {
    let stdout = value
        .get("stdout")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let stderr = value
        .get("stderr")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    if stdout.is_empty() && stderr.is_empty() {
        return value.to_string();
    }
    let exit_code = value
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        .map(|code| format!("exit_code={code}"))
        .unwrap_or_default();
    let mut parts = Vec::new();
    if !exit_code.is_empty() {
        parts.push(exit_code);
    }
    if !stdout.is_empty() {
        parts.push(stdout.to_string());
    }
    if !stderr.is_empty() {
        parts.push(stderr.to_string());
    }
    parts.join("\n")
}

fn shorten_tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_string()
    } else {
        let mut start = text.len() - max;
        while start < text.len() && !text.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &text[start..])
    }
}

async fn tool_available(tools: &superglue::tools::ToolRegistry, name: &str) -> bool {
    tools
        .list_specs()
        .await
        .iter()
        .any(|spec| spec.name == name)
}

fn config_path_hint(policy: &harn_lua::PolicySpec, state: &RunState) -> String {
    if let Some(path) = note_value(&state.notes, "config_path:") {
        return path;
    }
    policy.config_path().unwrap_or("config.toml").to_string()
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
        let mut end = max.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    }
}

pub(crate) fn register(
    registry: &mut VerifierRegistry,
    policy: Arc<std::sync::RwLock<harn_lua::PolicySpec>>,
) {
    registry.register(Arc::new(CodeVerifier {
        policy: Arc::clone(&policy),
    }));
    registry.register(Arc::new(ConfigVerifier { policy }));
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use superglue::tools::{Tool, ToolInvokeError, ToolRegistry, ToolSpec};

    use super::*;

    struct FakeTool {
        name: &'static str,
        response: Result<serde_json::Value, &'static str>,
    }

    #[async_trait]
    impl Tool for FakeTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.name, serde_json::json!({}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            self.response
                .clone()
                .map_err(|msg| ToolInvokeError::handler(msg, None))
        }
    }

    #[test]
    fn a_lua_command_is_the_shell_command_until_a_note_overrides_it() {
        let mut policy = harn_lua::PolicySpec::default();
        assert_eq!(code_command(&policy, ""), None);
        policy.checks.insert(
            "code".to_string(),
            harn_lua::CheckSpec {
                command: Some("cargo test -p harn".to_string()),
                path: None,
            },
        );
        assert_eq!(
            code_command(&policy, ""),
            Some("cargo test -p harn".to_string())
        );
        assert_eq!(
            code_command(&policy, "verify: cargo check"),
            Some("cargo check".to_string())
        );
    }

    #[tokio::test]
    async fn code_verifier_detects_cargo_or_skips_and_keeps_tail_output() {
        let policy = Arc::new(std::sync::RwLock::new(harn_lua::PolicySpec::default()));
        let verifier = CodeVerifier {
            policy: Arc::clone(&policy),
        };
        let state = RunState {
            workflow_id: "chat".to_string(),
            lane: "code".to_string(),
            task_type: crate::turns::TaskType::Code,
            success_criteria: String::new(),
            verifier_id: CODE_ID.to_string(),
            plan: Vec::new(),
            step_idx: 0,
            retries: 0,
            failure_signatures: Vec::new(),
            budget: crate::turns::Budget::code(),
            pending_approval: None,
            notes: String::new(),
            verified: false,
            verify_evidence: String::new(),
            saved_plan_id: None,
            saved_task_refs: Vec::new(),
            saved_plan_error: String::new(),
        };

        let no_cargo = ToolRegistry::new();
        no_cargo
            .register(Arc::new(FakeTool {
                name: "read",
                response: Err("missing"),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        no_cargo
            .register(Arc::new(FakeTool {
                name: "shell",
                response: Ok(serde_json::json!({"ok": true, "exit_code": 0})),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        let skipped = verifier.verify(&state, &no_cargo).await;
        assert!(skipped.ok);
        assert_eq!(skipped.confidence, 0.0);

        let with_cargo = ToolRegistry::new();
        with_cargo
            .register(Arc::new(FakeTool {
                name: "read",
                response: Ok(serde_json::json!({"content": "[package]"})),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        let prefix = "Compiling foo v0.1.0\n".repeat(120);
        let tail_error = "error[E0308]: mismatched types\ntest result: FAILED";
        with_cargo
            .register(Arc::new(FakeTool {
                name: "shell",
                response: Ok(serde_json::json!({
                    "ok": true,
                    "exit_code": 101,
                    "stdout": "",
                    "stderr": format!("{prefix}{tail_error}"),
                })),
            }))
            .await
            .unwrap_or_else(|error| panic!("{error:?}"));
        let failed = verifier.verify(&state, &with_cargo).await;
        assert!(!failed.ok);
        assert!(failed.evidence.contains(tail_error), "{}", failed.evidence);
        assert!(failed.evidence.len() <= MAX_SHELL_EVIDENCE_BYTES + 64);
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
}
