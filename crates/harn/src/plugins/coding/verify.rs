//! Code and config checks for the coding agent.

use std::sync::Arc;

use crate::turns::control::{
    CODE_ID, CONFIG_ID, RunState, Verifier, VerifierRegistry, VerifyResult,
};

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
        let mut end = max.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    }
}

pub(crate) fn register(registry: &mut VerifierRegistry) {
    registry.register(Arc::new(CodeVerifier));
    registry.register(Arc::new(ConfigVerifier));
}

#[cfg(test)]
mod tests {
    use super::*;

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
