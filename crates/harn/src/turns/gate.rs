//! Wrap each plugin tool so `Hook::BeforeTool` can reject the call.
//!
//! Each call queues a tool event on the turn lane and notifies plugins. The
//! turn loop stores that event after the thinking and text ahead of it. With
//! no lane, the call stores the event itself. The event has the tool name,
//! the arguments, and a short reason. The tracing line records the conversation
//! id, the command id, the tool name, and the reason.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use harn_protocol::v1;
use harn_protocol::{ToolEventParts, tool_event};
use superglue::tools::{Tool, ToolInvokeError, ToolRegistry, ToolSpec};
use tokio::sync::Mutex;

use super::approval::ApprovalGate;
#[cfg(test)]
use super::approval::{ApprovalPolicy, PolicyDecision, Rule};
use super::plugin::{
    ApprovalResourceProjector, AuditArgumentProjector, AuditResultProjector, Hook, PluginError,
    ToolNotice, ToolPoint, ToolRequest, TurnPlugin, notify_tool, run_hook,
};
use super::{PieceLane, StreamPiece, ToolPiece};
use crate::server::log::{EventLog, SOURCE_SERVER};

/// Parent conversation for the tool call on this task.
#[derive(Clone)]
pub(crate) struct ToolParent {
    pub(crate) conversation_id: String,
    pub(crate) command_id: String,
}

tokio::task_local! {
    static TOOL_PARENT: ToolParent;
}

/// Parent of the tool call running on this task.
pub(crate) fn tool_parent() -> Option<ToolParent> {
    TOOL_PARENT.try_with(Clone::clone).ok()
}

/// Run `future` as a tool call from `conversation_id`.
#[cfg(test)]
pub(crate) async fn with_tool_parent<T>(
    conversation_id: impl Into<String>,
    command_id: impl Into<String>,
    future: impl std::future::Future<Output = T>,
) -> T {
    TOOL_PARENT
        .scope(
            ToolParent {
                conversation_id: conversation_id.into(),
                command_id: command_id.into(),
            },
            future,
        )
        .await
}

fn next_call_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Shared turn id and event log for tool events.
pub(crate) struct ToolBus {
    log: Arc<Mutex<EventLog>>,
    conversation_id: String,
    command_id: Mutex<Option<String>>,
    lane: Mutex<Option<Arc<PieceLane>>>,
}

impl ToolBus {
    pub(crate) fn new(log: Arc<Mutex<EventLog>>, conversation_id: impl Into<String>) -> Self {
        Self {
            log,
            conversation_id: conversation_id.into(),
            command_id: Mutex::new(None),
            lane: Mutex::new(None),
        }
    }

    pub(crate) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    /// `drive` installs `lane` before the model call and clears it after.
    pub(crate) async fn install_lane(&self, lane: Arc<PieceLane>) {
        *self.lane.lock().await = Some(lane);
    }

    /// Drop the lane so a later call stores its event directly.
    pub(crate) async fn clear_lane(&self) {
        *self.lane.lock().await = None;
    }

    pub(crate) async fn set_command(&self, command_id: &str) {
        *self.command_id.lock().await = Some(command_id.to_string());
    }

    pub(crate) async fn clear_command(&self) {
        *self.command_id.lock().await = None;
    }

    pub(crate) async fn command(&self) -> Option<String> {
        self.command_id.lock().await.clone()
    }

    /// Queue `piece` on the turn lane. Store it now when no lane is installed.
    pub(crate) async fn enqueue_tool(&self, piece: ToolPiece) {
        if let Some(lane) = self.lane.lock().await.clone() {
            lane.push(StreamPiece::Tool(piece));
            return;
        }
        self.record_tool(piece).await;
    }

    /// Store a tool event. The turn loop calls this after flushing text.
    pub(crate) async fn record_tool(&self, piece: ToolPiece) {
        let Some(command_id) = self.command().await else {
            return;
        };
        self.store(&command_id, &piece).await;
    }

    async fn store(&self, command_id: &str, piece: &ToolPiece) {
        let phase = match piece.point {
            ToolPoint::Call => v1::ToolPhase::Call,
            ToolPoint::Result => v1::ToolPhase::Result,
            ToolPoint::Blocked => v1::ToolPhase::Blocked,
        };
        let event = tool_event(ToolEventParts {
            command_id,
            name: &piece.name,
            phase,
            ok: piece.ok,
            error: &piece.error,
            arguments: &piece.arguments,
            call_id: &piece.call_id,
            result: &crate::fault::redact_secrets(&piece.result),
            owner: "",
        });
        let mut log = self.log.lock().await;
        if log.append_stored(SOURCE_SERVER, event).is_err() {
            tracing::warn!("failed to encode event");
        }
    }
}

/// Build one registry from `plugins`, in order.
///
/// A repeated tool name fails with the duplicate-plugin error.
#[cfg(test)]
pub(crate) async fn registry_from(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
) -> Result<ToolRegistry, PluginError> {
    registry_from_excluding(plugins, bus, &[]).await
}

/// Build a registry while omitting tools with the listed names.
#[cfg(test)]
pub(crate) async fn registry_from_excluding(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
    excluded: &[&str],
) -> Result<ToolRegistry, PluginError> {
    let approval = Arc::new(ApprovalPolicy::allow_all(std::path::Path::new(".")).gate(
        Arc::new(crate::plugins::user_input::InputBroker::new()),
        true,
    ));
    registry_from_selected(plugins, bus, approval, ToolSelection::AllExcept(excluded)).await
}

pub(crate) enum ToolSelection<'a> {
    All,
    Only(&'a [&'a str]),
    AllExcept(&'a [&'a str]),
}

pub(crate) async fn registry_from_selected(
    plugins: &[Arc<dyn TurnPlugin>],
    bus: Arc<ToolBus>,
    approval: Arc<ApprovalGate>,
    selection: ToolSelection<'_>,
) -> Result<ToolRegistry, PluginError> {
    let registry = ToolRegistry::new();
    for plugin in plugins {
        for registration in plugin.tool_registrations() {
            let tool = registration.tool;
            let name = tool.spec().name;
            let selected = match &selection {
                ToolSelection::All => true,
                ToolSelection::Only(names) => names.iter().any(|allowed| *allowed == name),
                ToolSelection::AllExcept(names) => !names.iter().any(|excluded| *excluded == name),
            };
            if !selected {
                continue;
            }
            let gated = Arc::new(GatedTool {
                inner: tool,
                plugins: plugins.to_vec(),
                bus: Arc::clone(&bus),
                approval: Arc::clone(&approval),
                approval_resource: registration.approval_resource,
                approval_detail: registration.approval_detail,
                skip_approvals_allowed: registration.skip_approvals_allowed,
                exact_unattended_rule: registration.exact_unattended_rule,
                audit_arguments: registration.audit_arguments,
                audit_result: registration.audit_result,
                logged_result: registration.logged_result,
            });
            if registry
                .register_with_policy(gated, registration.retry_policy)
                .await
                .is_err()
            {
                tracing::warn!("duplicate tool");
                return Err(PluginError::duplicate());
            }
        }
    }
    Ok(registry)
}

struct GatedTool {
    inner: Arc<dyn Tool>,
    plugins: Vec<Arc<dyn TurnPlugin>>,
    bus: Arc<ToolBus>,
    approval: Arc<ApprovalGate>,
    approval_resource: Option<ApprovalResourceProjector>,
    approval_detail: Option<&'static str>,
    skip_approvals_allowed: bool,
    exact_unattended_rule: bool,
    audit_arguments: Option<AuditArgumentProjector>,
    audit_result: Option<AuditResultProjector>,
    logged_result: Option<AuditResultProjector>,
}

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
            Err(super::approval::ApprovalFailure::InvalidInput(reason)) => {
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
            Err(super::approval::ApprovalFailure::Denied(reason)) => {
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
    async fn announce(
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

    async fn announce_result(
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

const MAX_ARG_BYTES: usize = 512 * 1024;
const MAX_TOOL_RESULT_BYTES: usize = 32 * 1024;

fn bound_json(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.len() <= MAX_ARG_BYTES {
        text
    } else {
        r#"{"error":"arguments too large"}"#.to_string()
    }
}

fn bound_result(value: &serde_json::Value) -> String {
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

fn argument_json(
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

fn logged_arguments(name: &str, arguments: &serde_json::Value) -> serde_json::Value {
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

fn known_harn_tool(name: &str) -> bool {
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

fn redact_fetch_url(raw_url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw_url) else {
        return "[REDACTED]".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn tool_failure(value: &serde_json::Value) -> Option<String> {
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(false) {
        return None;
    }
    let raw = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    Some(crate::fault::sanitize(raw))
}

fn invoke_reason(err: &ToolInvokeError) -> String {
    match err {
        ToolInvokeError::HandlerFailed { message, .. } => crate::fault::sanitize(message),
        ToolInvokeError::UnknownTool { .. } | ToolInvokeError::DuplicateRegistration { .. } => {
            crate::fault::sanitize(&err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "charlotte")]
    use std::fs;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::sync::Mutex as StdMutex;

    use harn_protocol::v1::AgentEventEnvelope;
    use harn_protocol::{FrameDecoder, decode_message};

    use super::*;
    use crate::server::log::EventLog;
    use crate::turns::plugin::{PluginSpec, PluginTool, TurnError, TurnPlugin};

    fn test_bus() -> Arc<ToolBus> {
        Arc::new(ToolBus::new(
            Arc::new(Mutex::new(EventLog::new())),
            String::new(),
        ))
    }

    #[cfg(feature = "charlotte")]
    fn test_credential_lockbox() -> (
        std::path::PathBuf,
        lockbox::Lockbox,
        lockbox::MemoryProvider,
    ) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let directory = std::env::temp_dir().join(format!(
            "harn-gate-lockbox-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(fs::create_dir_all(&directory).is_ok());
        let path = directory.join("credentials.toml");
        assert!(
            fs::write(
                &path,
                r#"
[[profile]]
alias = "example-login"
provider = "onepassword"
origins = ["https://example.com"]
[profile.fields]
password = "password-ref"
"#,
            )
            .is_ok()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_ok());
        }
        let provider = lockbox::MemoryProvider::new();
        provider.insert("password-ref", "marker-password");
        let mut providers = lockbox::ProviderRegistry::new();
        assert!(providers.register(Arc::new(provider.clone())).is_ok());
        let Ok(lockbox) = lockbox::Lockbox::load(&path, providers) else {
            panic!("load test lockbox");
        };
        (directory, lockbox, provider)
    }

    struct HitTool {
        hits: Arc<AtomicUsize>,
    }

    #[cfg(feature = "charlotte")]
    struct LockboxTool {
        lockbox: lockbox::Lockbox,
    }

    #[async_trait::async_trait]
    impl Tool for HitTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("ping", serde_json::json!({"type": "object"}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"ok": true}))
        }
    }

    #[cfg(feature = "charlotte")]
    #[async_trait::async_trait]
    impl Tool for LockboxTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("credential_probe", serde_json::json!({"type": "object"}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            let resolved = self
                .lockbox
                .resolve("example-login", "https://example.com/login")
                .await
                .map_err(|_| ToolInvokeError::handler("credential unavailable", None))?;
            Ok(serde_json::json!({"fields": resolved.fields.len()}))
        }
    }

    struct Counting {
        hits: Arc<AtomicUsize>,
    }

    impl TurnPlugin for Counting {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("counting")
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![Arc::new(HitTool {
                hits: Arc::clone(&self.hits),
            })]
        }
    }

    struct Deny;

    impl TurnPlugin for Deny {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("deny")
        }

        fn on<'a>(
            &'a self,
            hook: Hook<'a>,
        ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
            Box::pin(async move {
                if let Hook::BeforeTool(_) = hook {
                    return Err(TurnError {
                        message: "plugin failed",
                    });
                }
                Ok(())
            })
        }
    }

    struct AlsoRead;

    impl TurnPlugin for AlsoRead {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("also-read")
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![Arc::new(NamedRead)]
        }
    }

    struct NamedRead;

    #[async_trait::async_trait]
    impl Tool for NamedRead {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("read", serde_json::json!({"type": "object"}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            Ok(serde_json::json!({"ok": true}))
        }
    }

    #[tokio::test]
    async fn before_tool_deny_skips_the_tool() {
        let hits = Arc::new(AtomicUsize::new(0));
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![
            Arc::new(Deny),
            Arc::new(Counting {
                hits: Arc::clone(&hits),
            }),
        ];
        let registry = match registry_from(&plugins, test_bus()).await {
            Ok(registry) => registry,
            Err(err) => panic!("registry: {}", err.message),
        };
        let result = registry.invoke("ping", serde_json::json!({})).await;
        let Err(err) = result else {
            panic!("deny did not fail the tool");
        };
        match err {
            ToolInvokeError::HandlerFailed { message, code } => {
                assert_eq!(message, "plugin failed");
                assert_eq!(code.as_deref(), Some("plugin"));
            }
            other => panic!("unexpected tool error: {other}"),
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn default_hook_runs_the_tool() {
        let hits = Arc::new(AtomicUsize::new(0));
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(Counting {
            hits: Arc::clone(&hits),
        })];
        let registry = match registry_from(&plugins, test_bus()).await {
            Ok(registry) => registry,
            Err(err) => panic!("registry: {}", err.message),
        };
        match registry.invoke("ping", serde_json::json!({})).await {
            Ok(_) => {}
            Err(err) => panic!("invoke: {err}"),
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    struct FailTool;

    #[async_trait::async_trait]
    impl Tool for FailTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("fail", serde_json::json!({"type": "object"}))
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            Ok(serde_json::json!({"ok": false, "error": "not found"}))
        }
    }

    struct Failing;

    impl TurnPlugin for Failing {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("failing")
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![Arc::new(FailTool)]
        }
    }

    #[test]
    fn tool_failure_reads_the_short_error() {
        let failed = serde_json::json!({"ok": false, "error": "not found"});
        assert_eq!(tool_failure(&failed).as_deref(), Some("not found"));
        let ok = serde_json::json!({"ok": true, "stdout": "hello"});
        assert!(tool_failure(&ok).is_none());
        let bare = serde_json::json!({"ok": false});
        assert_eq!(tool_failure(&bare).as_deref(), Some("unknown error"));
    }

    #[test]
    fn fetch_arguments_redact_url_credentials_and_query() {
        let arguments =
            serde_json::json!({"url": "https://user:password@example.com/path?token=secret"});
        assert_eq!(
            argument_json("fetch", &arguments, None),
            r#"{"url":"https://example.com/path"}"#
        );
    }

    #[test]
    fn shell_command_stays_visible() {
        let arguments = serde_json::json!({"command": "git status"});
        assert_eq!(
            argument_json("shell", &arguments, None),
            r#"{"command":"git status"}"#
        );
    }

    #[test]
    fn shell_command_redacts_env_values_and_pii() {
        let arguments = serde_json::json!({
            "command": "export API_KEY=supersecret curl https://example.com ada@example.com"
        });
        let logged = argument_json("shell", &arguments, None);
        assert!(logged.contains("curl"));
        assert!(logged.contains("https://example.com"));
        assert!(!logged.contains("supersecret"));
        assert!(!logged.contains("ada@example.com"));
        assert!(logged.contains("[REDACTED]"));
    }

    #[test]
    fn ask_user_arguments_keep_the_question() {
        let arguments = serde_json::json!({
            "kind": "select",
            "prompt": "Pick a color",
            "options": [{"value": "green", "label": "Green"}]
        });
        let logged = argument_json("ask_user", &arguments, None);
        assert!(logged.contains("Pick a color"), "{logged}");
        assert!(!logged.contains("[REDACTED]"), "{logged}");
    }

    #[test]
    fn dispatcher_arguments_redact_the_prompt() {
        let arguments = serde_json::json!({
            "id": "review",
            "prompt": "private request",
            "wake_at_ms": 1_760_000_000_000_u64
        });
        assert_eq!(
            argument_json("dispatch", &arguments, None),
            r#"{"id":"review","prompt":"[REDACTED]","wake_at_ms":1760000000000}"#
        );
    }

    #[test]
    fn other_tool_arguments_are_unchanged() {
        let arguments = serde_json::json!({"path": "note.txt"});
        assert_eq!(
            argument_json("read", &arguments, None),
            r#"{"path":"note.txt"}"#
        );
    }

    #[test]
    fn apply_patch_redacts_the_patch_in_the_transcript() {
        let patch = "*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n";
        let arguments = serde_json::json!({"patch": patch});
        let logged = argument_json("apply_patch", &arguments, None);
        assert!(logged.contains("[REDACTED]"));
        assert!(!logged.contains("Update File: note.txt"));
        assert!(!logged.contains("-a"));
    }

    #[test]
    fn write_content_stays_redacted() {
        let arguments = serde_json::json!({"path": "note.txt", "content": "secret body"});
        let logged: serde_json::Value =
            serde_json::from_str(&argument_json("write", &arguments, None))
                .unwrap_or_else(|error| panic!("json: {error:?}"));
        assert_eq!(
            logged.get("path").and_then(serde_json::Value::as_str),
            Some("note.txt")
        );
        assert_eq!(
            logged.get("content").and_then(serde_json::Value::as_str),
            Some("[REDACTED]")
        );
    }

    #[test]
    fn plugin_audit_projector_controls_stored_arguments() {
        let arguments = serde_json::json!({
            "secret": "marker secret",
            "limit": 5
        });
        let projector = |arguments: &serde_json::Value| serde_json::json!({"limit": arguments.get("limit").cloned()});
        let logged = argument_json("fake_addon_tool", &arguments, Some(&projector));
        assert!(logged.contains("\"limit\":5"));
        assert!(!logged.contains("marker"));
    }

    #[test]
    fn unknown_tool_arguments_are_redacted() {
        let arguments = serde_json::json!({"secret": "marker"});
        assert_eq!(
            argument_json("new_plugin_tool", &arguments, None),
            r#"{"detail":"[REDACTED]"}"#
        );
    }

    struct SkipPolicy;

    impl TurnPlugin for SkipPolicy {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("skip-policy")
        }

        fn tool_registrations(&self) -> Vec<PluginTool> {
            let mut registration = PluginTool::new(Arc::new(FailTool));
            registration.retry_policy = superglue::tools::ToolRetryPolicy {
                on_error: superglue::tools::OnToolError::Skip,
            };
            vec![registration]
        }
    }

    #[tokio::test]
    async fn registry_preserves_plugin_retry_policy() {
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(SkipPolicy)];
        let registry = registry_from(&plugins, test_bus())
            .await
            .unwrap_or_else(|error| panic!("registry: {error:?}"));
        let (_, policy) = registry
            .resolve_invocation("fail")
            .await
            .unwrap_or_else(|error| panic!("registered tool: {error:?}"));
        assert_eq!(policy.on_error, superglue::tools::OnToolError::Skip);
    }

    #[tokio::test]
    async fn failed_tool_result_is_returned() {
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(Failing)];
        let registry = match registry_from(&plugins, test_bus()).await {
            Ok(registry) => registry,
            Err(err) => panic!("registry: {}", err.message),
        };
        match registry.invoke("fail", serde_json::json!({})).await {
            Ok(value) => assert_eq!(
                value,
                serde_json::json!({"ok": false, "error": "not found"})
            ),
            Err(err) => panic!("invoke: {err}"),
        }
    }

    type Note = (String, ToolPoint, bool, String, String);

    struct Seen {
        notes: Arc<StdMutex<Vec<Note>>>,
    }

    impl TurnPlugin for Seen {
        fn spec(&self) -> PluginSpec {
            PluginSpec::named("seen")
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![Arc::new(FailTool)]
        }

        fn on<'a>(
            &'a self,
            hook: Hook<'a>,
        ) -> Pin<Box<dyn Future<Output = Result<(), TurnError>> + Send + 'a>> {
            let notes = Arc::clone(&self.notes);
            Box::pin(async move {
                if let Hook::Tool(notice) = hook
                    && let Ok(mut saved) = notes.lock()
                {
                    saved.push((
                        notice.name.to_string(),
                        notice.point,
                        notice.ok,
                        notice.error.to_string(),
                        notice.arguments.to_string(),
                    ));
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn tool_call_is_stored_and_given_to_plugins() {
        let log = Arc::new(Mutex::new(EventLog::new()));
        let bus = Arc::new(ToolBus::new(Arc::clone(&log), "conv-1"));
        bus.set_command("cmd-1").await;
        let seen = Arc::new(Seen {
            notes: Arc::new(StdMutex::new(Vec::new())),
        });
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::clone(&seen) as Arc<dyn TurnPlugin>];
        let registry = match registry_from(&plugins, bus).await {
            Ok(registry) => registry,
            Err(err) => panic!("registry: {}", err.message),
        };
        match registry
            .invoke("fail", serde_json::json!({"path": "note.txt"}))
            .await
        {
            Ok(value) => assert_eq!(
                value,
                serde_json::json!({"ok": false, "error": "not found"})
            ),
            Err(err) => panic!("invoke: {err}"),
        }
        let notes = match seen.notes.lock() {
            Ok(notes) => notes.clone(),
            Err(_) => panic!("notes lock"),
        };
        assert_eq!(
            notes,
            vec![
                (
                    "fail".to_string(),
                    ToolPoint::Call,
                    false,
                    String::new(),
                    r#"{"path":"note.txt"}"#.to_string()
                ),
                (
                    "fail".to_string(),
                    ToolPoint::Result,
                    false,
                    "not found".to_string(),
                    r#"{"path":"note.txt"}"#.to_string()
                ),
            ]
        );
        let replay = log.lock().await.subscribe(0).replay;
        assert_eq!(replay.len(), 2);
        let mut phases = Vec::new();
        for event in &replay {
            let mut decoder = FrameDecoder::new();
            let payloads = match decoder.push(&event.frame) {
                Ok(payloads) => payloads,
                Err(err) => panic!("frame: {err}"),
            };
            let payload = match payloads.first() {
                Some(payload) => payload.as_slice(),
                None => panic!("empty frame"),
            };
            let envelope = match decode_message::<AgentEventEnvelope>(payload) {
                Ok(envelope) => envelope,
                Err(err) => panic!("decode: {err}"),
            };
            let Some(v1::agent_event::Event::Tool(tool)) =
                envelope.event.as_ref().and_then(|body| body.event.as_ref())
            else {
                panic!("expected a tool event");
            };
            assert_eq!(tool.command_id, "cmd-1");
            assert_eq!(tool.name, "fail");
            assert_eq!(tool.arguments, r#"{"detail":"[REDACTED]"}"#);
            assert!(tool.error.is_empty() || tool.error == "not found");
            phases.push(tool.phase);
        }
        assert_eq!(
            phases,
            vec![v1::ToolPhase::Call as i32, v1::ToolPhase::Result as i32]
        );
    }

    #[tokio::test]
    async fn duplicate_tool_name_fails() {
        let core = crate::plugins::tools_core::ToolsCore::new(std::path::PathBuf::from("."));
        let plugins: Vec<Arc<dyn TurnPlugin>> = vec![Arc::new(core), Arc::new(AlsoRead)];
        match registry_from(&plugins, test_bus()).await {
            Ok(_) => panic!("duplicate tool was accepted"),
            Err(err) => assert_eq!(err, PluginError::duplicate()),
        }
    }

    #[tokio::test]
    async fn approval_denial_skips_the_credential_delegate() {
        let hits = Arc::new(AtomicUsize::new(0));
        let approval = ApprovalPolicy::with_rules(
            std::path::Path::new("."),
            vec![Rule {
                tool: "ping".to_string(),
                resource: "credential://example/https://example.com".to_string(),
                decision: PolicyDecision::Deny,
            }],
        )
        .gate(
            Arc::new(crate::plugins::user_input::InputBroker::new()),
            false,
        );
        let gated = GatedTool {
            inner: Arc::new(HitTool {
                hits: Arc::clone(&hits),
            }),
            plugins: Vec::new(),
            bus: test_bus(),
            approval: Arc::new(approval),
            approval_resource: Some(Arc::new(|_| {
                "credential://example/https://example.com".to_string()
            })),
            approval_detail: None,
            skip_approvals_allowed: false,
            exact_unattended_rule: true,
            audit_arguments: None,
            audit_result: None,
            logged_result: None,
        };

        assert!(
            gated
                .call(serde_json::json!({"credential": "example"}))
                .await
                .is_err()
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[cfg(feature = "charlotte")]
    #[tokio::test]
    async fn approval_denial_prevents_memory_provider_reads_and_event_leaks() {
        let (directory, lockbox, provider) = test_credential_lockbox();
        let approval = ApprovalPolicy::with_rules(
            std::path::Path::new("."),
            vec![Rule {
                tool: "credential_probe".to_string(),
                resource: "credential://example-login/https://example.com".to_string(),
                decision: PolicyDecision::Deny,
            }],
        )
        .gate(
            Arc::new(crate::plugins::user_input::InputBroker::new()),
            false,
        );
        let bus = test_bus();
        bus.set_command("credential-test").await;
        let gated = GatedTool {
            inner: Arc::new(LockboxTool { lockbox }),
            plugins: Vec::new(),
            bus: Arc::clone(&bus),
            approval: Arc::new(approval),
            approval_resource: Some(Arc::new(|_| {
                "credential://example-login/https://example.com".to_string()
            })),
            approval_detail: None,
            skip_approvals_allowed: false,
            exact_unattended_rule: true,
            audit_arguments: Some(Arc::new(
                |arguments| serde_json::json!({"credential": arguments["credential"]}),
            )),
            audit_result: None,
            logged_result: None,
        };

        assert!(
            gated
                .call(serde_json::json!({"credential": "example-login"}))
                .await
                .is_err()
        );
        assert_eq!(provider.read_count(), 0);
        let events = bus.log.lock().await.subscribe(0).replay;
        assert!(!events.is_empty());
        assert!(
            events
                .iter()
                .all(|event| !String::from_utf8_lossy(&event.frame).contains("marker-password"))
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn unattended_registry_omits_ask_user() {
        let input = Arc::new(crate::plugins::user_input::InputBroker::new());
        let plugins: Vec<Arc<dyn TurnPlugin>> =
            vec![Arc::new(crate::plugins::user_input::UserInput::new(input))];
        let normal = match registry_from(&plugins, test_bus()).await {
            Ok(registry) => registry,
            Err(err) => panic!("normal registry: {}", err.message),
        };
        assert!(
            normal
                .list_specs()
                .await
                .iter()
                .any(|spec| spec.name == "ask_user")
        );
        let unattended = match registry_from_excluding(&plugins, test_bus(), &["ask_user"]).await {
            Ok(registry) => registry,
            Err(err) => panic!("unattended registry: {}", err.message),
        };
        assert!(
            unattended
                .list_specs()
                .await
                .iter()
                .all(|spec| spec.name != "ask_user")
        );
    }

    struct NamedHitTool {
        name: &'static str,
        hits: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for NamedHitTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.name, serde_json::json!({"type": "object"}))
                .with_description("named hit tool")
        }

        async fn call(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, ToolInvokeError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"ok": true}))
        }
    }

    #[tokio::test]
    async fn malformed_apply_patch_returns_recoverable_error_without_executing() {
        let hits = Arc::new(AtomicUsize::new(0));
        let approval = ApprovalPolicy::with_rules(std::path::Path::new("."), Vec::new()).gate(
            Arc::new(crate::plugins::user_input::InputBroker::new()),
            false,
        );
        let bus = test_bus();
        bus.set_command("patch-cmd").await;
        let gated = GatedTool {
            inner: Arc::new(NamedHitTool {
                name: "apply_patch",
                hits: Arc::clone(&hits),
            }),
            plugins: Vec::new(),
            bus: Arc::clone(&bus),
            approval: Arc::new(approval),
            approval_resource: None,
            approval_detail: None,
            skip_approvals_allowed: true,
            exact_unattended_rule: false,
            audit_arguments: None,
            audit_result: None,
            logged_result: None,
        };

        let value = gated
            .call(serde_json::json!({"patch": "oops"}))
            .await
            .unwrap_or_else(|error| {
                panic!("malformed patch should return tool output instead of aborting: {error:?}")
            });
        assert_eq!(value.get("ok"), Some(&serde_json::json!(false)));
        let error = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        assert!(error.contains("Begin Patch"), "{error}");
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let events = bus.log.lock().await.subscribe(0).replay;
        let mut phases = Vec::new();
        for event in events {
            let mut decoder = harn_protocol::FrameDecoder::new();
            let payloads = decoder
                .push(&event.frame)
                .unwrap_or_else(|error| panic!("frame: {error:?}"));
            let envelope = harn_protocol::decode_message::<v1::AgentEventEnvelope>(&payloads[0])
                .unwrap_or_else(|error| panic!("env: {error:?}"));
            if let Some(v1::agent_event::Event::Tool(tool)) =
                envelope.event.as_ref().and_then(|body| body.event.as_ref())
            {
                phases.push(tool.phase);
            }
        }
        assert_eq!(
            phases,
            vec![v1::ToolPhase::Call as i32, v1::ToolPhase::Result as i32]
        );
    }
}
