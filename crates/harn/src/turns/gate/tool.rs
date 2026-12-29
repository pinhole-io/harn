use super::*;

#[async_trait::async_trait]
impl Tool for GatedTool {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn context_policy(&self) -> superglue::tools::ToolContextPolicy {
        self.inner.context_policy()
    }

    async fn call(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolInvokeError> {
        let name = self.inner.spec().name;
        let call_id = next_call_id();
        let conversation_id = self.bus.conversation_id();
        let command_id = self.bus.command().await.unwrap_or_default();
        tracing::debug!(
            conversation_id,
            command_id = command_id.as_str(),
            tool = %name,
            "tool call"
        );
        let request = ToolRequest {
            name: &name,
            arguments: &arguments,
        };
        self.announce(&call_id, &name, &arguments, ToolPoint::Call, false, "")
            .await;
        let approval_resource = self
            .approval_resource
            .as_ref()
            .map(|project| project(&arguments));
        match self
            .approval
            .check_with_policy_detail(
                &name,
                &arguments,
                approval_resource.as_deref(),
                self.approval_detail,
                self.skip_approvals_allowed,
                self.exact_unattended_rule,
            )
            .await
        {
            Ok(()) => {}
            Err(super::super::approval::ApprovalFailure::InvalidInput(reason)) => {
                tracing::warn!(
                    conversation_id,
                    command_id = command_id.as_str(),
                    tool = %name,
                    reason,
                    "tool input invalid"
                );
                let value = serde_json::json!({
                    "ok": false,
                    "error": reason,
                });
                self.announce_result(&call_id, &name, &arguments, &value, false, &reason)
                    .await;
                return Ok(value);
            }
            Err(super::super::approval::ApprovalFailure::Denied(reason)) => {
                tracing::warn!(
                    conversation_id,
                    command_id = command_id.as_str(),
                    tool = %name,
                    reason,
                    "tool blocked"
                );
                self.announce(
                    &call_id,
                    &name,
                    &arguments,
                    ToolPoint::Blocked,
                    false,
                    reason,
                )
                .await;
                return Err(ToolInvokeError::handler(
                    reason,
                    Some("approval".to_string()),
                ));
            }
        }
        if let Err(err) = run_hook(&self.plugins, Hook::BeforeTool(&request)).await {
            let reason = crate::fault::sanitize(err.message);
            tracing::warn!(
                conversation_id,
                command_id = command_id.as_str(),
                tool = %name,
                reason,
                "tool blocked"
            );
            self.announce(
                &call_id,
                &name,
                &arguments,
                ToolPoint::Blocked,
                false,
                &reason,
            )
            .await;
            return Err(ToolInvokeError::handler(
                err.message,
                Some("plugin".to_string()),
            ));
        }
        let parent = ToolParent {
            conversation_id: conversation_id.to_string(),
            command_id: command_id.clone(),
        };
        match TOOL_PARENT
            .scope(parent, self.inner.call(arguments.clone()))
            .await
        {
            Ok(value) => {
                if let Some(reason) = tool_failure(&value) {
                    tracing::warn!(
                        conversation_id,
                        command_id = command_id.as_str(),
                        tool = %name,
                        reason,
                        "tool failed"
                    );
                    self.announce_result(&call_id, &name, &arguments, &value, false, &reason)
                        .await;
                } else {
                    self.announce_result(&call_id, &name, &arguments, &value, true, "")
                        .await;
                }
                Ok(value)
            }
            Err(err) => {
                let reason = invoke_reason(&err);
                tracing::warn!(
                    conversation_id,
                    command_id = command_id.as_str(),
                    tool = %name,
                    reason,
                    "tool failed"
                );
                self.announce(
                    &call_id,
                    &name,
                    &arguments,
                    ToolPoint::Result,
                    false,
                    &reason,
                )
                .await;
                Err(err)
            }
        }
    }
}

impl GatedTool {
    pub(super) async fn announce(
        &self,
        call_id: &str,
        name: &str,
        arguments: &serde_json::Value,
        point: ToolPoint,
        ok: bool,
        error: &str,
    ) {
        let command_id = self.bus.command().await;
        self.bus
            .enqueue_tool(ToolPiece {
                name: name.to_string(),
                point,
                ok,
                error: error.to_string(),
                arguments: argument_json(name, arguments, self.audit_arguments.as_deref()),
                call_id: call_id.to_string(),
                result: String::new(),
            })
            .await;
        let notice = ToolNotice {
            command_id: command_id.as_deref().unwrap_or(""),
            name,
            point,
            ok,
            error,
            arguments,
            result: None,
        };
        notify_tool(&self.plugins, &notice).await;
    }

    pub(super) async fn announce_result(
        &self,
        call_id: &str,
        name: &str,
        request: &serde_json::Value,
        result: &serde_json::Value,
        ok: bool,
        error: &str,
    ) {
        let logged = if let Some(project) = &self.audit_result {
            project(request, result)
        } else if let Some(project) = &self.audit_arguments {
            project(request)
        } else {
            logged_arguments(name, request)
        };
        let output = match &self.logged_result {
            Some(project) => bound_result(&project(request, result)),
            None => bound_result(result),
        };
        let command_id = self.bus.command().await;
        self.bus
            .enqueue_tool(ToolPiece {
                name: name.to_string(),
                point: ToolPoint::Result,
                ok,
                error: error.to_string(),
                arguments: bound_json(&logged),
                call_id: call_id.to_string(),
                result: output,
            })
            .await;
        let notice = ToolNotice {
            command_id: command_id.as_deref().unwrap_or(""),
            name,
            point: ToolPoint::Result,
            ok,
            error,
            arguments: request,
            result: Some(result),
        };
        notify_tool(&self.plugins, &notice).await;
    }
}

pub(super) const MAX_ARG_BYTES: usize = 512 * 1024;

pub(super) const MAX_TOOL_RESULT_BYTES: usize = 32 * 1024;

pub(super) fn bound_json(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.len() <= MAX_ARG_BYTES {
        text
    } else {
        r#"{"error":"arguments too large"}"#.to_string()
    }
}

pub(super) fn bound_result(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.len() <= MAX_TOOL_RESULT_BYTES {
        return text;
    }
    let mut bytes = text.into_bytes();
    bytes.truncate(MAX_TOOL_RESULT_BYTES);
    while std::str::from_utf8(&bytes).is_err() {
        bytes.pop();
    }
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

pub(super) fn argument_json(
    name: &str,
    arguments: &serde_json::Value,
    projector: Option<&(dyn Fn(&serde_json::Value) -> serde_json::Value + Send + Sync)>,
) -> String {
    let text = projector
        .map(|project| project(arguments))
        .unwrap_or_else(|| logged_arguments(name, arguments))
        .to_string();
    if text.len() <= MAX_ARG_BYTES {
        text
    } else {
        r#"{"error":"arguments too large"}"#.to_string()
    }
}

pub(super) fn logged_arguments(name: &str, arguments: &serde_json::Value) -> serde_json::Value {
    if !known_harn_tool(name) {
        return serde_json::json!({"detail": "[REDACTED]"});
    }
    let Some(object) = arguments.as_object() else {
        return serde_json::json!({"detail": "[REDACTED]"});
    };
    let mut logged = arguments.clone();
    let Some(logged_object) = logged.as_object_mut() else {
        return serde_json::json!({"detail": "[REDACTED]"});
    };
    if name == "fetch"
        && let Some(raw_url) = object.get("url").and_then(serde_json::Value::as_str)
    {
        logged_object.insert(
            "url".to_string(),
            serde_json::Value::String(redact_fetch_url(raw_url)),
        );
    }
    // Redact file bodies, patches, prompts, and request headers before the log.
    // An ask_user prompt is the question the user already sees, so it stays.
    for key in [
        "content",
        "old_string",
        "new_string",
        "prompt",
        "patch",
        "body",
        "headers",
    ] {
        if name == "ask_user" && key == "prompt" {
            continue;
        }
        if logged_object.contains_key(key) {
            logged_object.insert(
                key.to_string(),
                serde_json::Value::String("[REDACTED]".to_string()),
            );
        }
    }
    if let Some(value) = object.get("command") {
        let command = match value.as_str() {
            Some(command) => crate::utilities::redact::redact_command(command),
            None => "[REDACTED]".to_string(),
        };
        logged_object.insert("command".to_string(), serde_json::Value::String(command));
    }
    logged
}

pub(super) fn known_harn_tool(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "ls"
            | "grep"
            | "write"
            | "apply_patch"
            | "delete"
            | "shell"
            | "fetch"
            | "ask_user"
            | "process_start"
            | "process_list"
            | "process_status"
            | "process_stop"
            | "process_restart"
            | "agents"
            | "dispatch"
            | "schedules"
    )
}

pub(super) fn redact_fetch_url(raw_url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw_url) else {
        return "[REDACTED]".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

pub(super) fn tool_failure(value: &serde_json::Value) -> Option<String> {
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(false) {
        return None;
    }
    let raw = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    Some(crate::fault::sanitize(raw))
}

pub(super) fn invoke_reason(err: &ToolInvokeError) -> String {
    match err {
        ToolInvokeError::HandlerFailed { message, .. } => crate::fault::sanitize(message),
        ToolInvokeError::UnknownTool { .. } | ToolInvokeError::DuplicateRegistration { .. } => {
            crate::fault::sanitize(&err.to_string())
        }
    }
}
