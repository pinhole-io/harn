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
        let command = code_command(&policy, &state.notes);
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

pub(crate) fn code_command(policy: &harn_lua::PolicySpec, notes: &str) -> String {
    if let Some(command) = note_value(notes, "verify:") {
        return command;
    }
    policy
        .code_command()
        .unwrap_or("cargo test --quiet")
        .to_string()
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
    use super::*;

    #[test]
    fn a_lua_command_is_the_shell_command_until_a_note_overrides_it() {
        let mut policy = harn_lua::PolicySpec::default();
        assert_eq!(code_command(&policy, ""), "cargo test --quiet");
        policy.checks.insert(
            "code".to_string(),
            harn_lua::CheckSpec {
                command: Some("cargo test -p harn".to_string()),
                path: None,
            },
        );
        assert_eq!(code_command(&policy, ""), "cargo test -p harn");
        assert_eq!(code_command(&policy, "verify: cargo check"), "cargo check");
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
