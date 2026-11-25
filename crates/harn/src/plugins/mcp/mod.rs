//! MCP servers supplied by one ACP conversation.
//!
//! Each server starts on the host. Tool calls stay behind the approval gate.
//! `skip_approvals` does not cover `mcp://` resources.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use harn_protocol::v1;
use serde_json::Value;
use superglue::mcp::{McpHttpConfig, McpSession, McpStdioConfig};
use superglue::tools::{Tool, ToolContextPolicy, ToolInvokeError, ToolRegistry, ToolSpec};

use crate::turns::{PluginSpec, PluginTool, TurnError, TurnPlugin};

const MAX_SERVERS: usize = 8;
const MAX_NAME: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESULT_BYTES: usize = 256 * 1024;
pub(crate) const ID: &str = "mcp";
const SPEC: PluginSpec = PluginSpec::new(ID, "Call tools from MCP servers on this conversation.");

/// One MCP server from `session/new` or `session/load`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpLaunch {
    pub(crate) name: String,
    pub(crate) transport: McpTransport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
    },
    Http {
        url: String,
        headers: HashMap<String, String>,
    },
}

/// Reject a server list that is too large or not a safe token.
pub(crate) fn parse_servers(servers: &[v1::AcpMcpServer]) -> Result<Vec<McpLaunch>, &'static str> {
    if servers.len() > MAX_SERVERS {
        return Err("too many mcp servers");
    }
    let mut names = Vec::with_capacity(servers.len());
    let mut parsed = Vec::with_capacity(servers.len());
    for server in servers {
        if !valid_name(&server.name) || names.iter().any(|name| name == &server.name) {
            return Err("invalid mcp server");
        }
        names.push(server.name.clone());
        parsed.push(McpLaunch {
            name: server.name.clone(),
            transport: parse_transport(server)?,
        });
    }
    Ok(parsed)
}

fn stdio_command_allowed(command: &str) -> bool {
    if command.is_empty() || command.len() > 256 || command.contains('\0') {
        return false;
    }
    if command
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return false;
    }
    if command.split('/').any(|part| part == "..") {
        return false;
    }
    let base = command.rsplit('/').next().unwrap_or(command);
    !matches!(
        base,
        "sh" | "bash" | "zsh" | "dash" | "fish" | "cmd" | "powershell" | "pwsh"
    )
}

fn stdio_arg_allowed(arg: &str) -> bool {
    arg.len() <= 1024 && !arg.chars().any(|ch| ch.is_control())
}

fn header_line_allowed(text: &str) -> bool {
    !text.is_empty()
        && !text
            .bytes()
            .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
}

fn http_mcp_allowed(url: &str, headers: &std::collections::HashMap<String, String>) -> bool {
    if url.len() > 512 || headers.len() > 16 || map_too_large(headers) {
        return false;
    }
    if !headers
        .iter()
        .all(|(name, value)| header_line_allowed(name) && header_line_allowed(value))
    {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && !crate::plugins::fetch::host_is_blocked(&parsed)
}

fn parse_transport(server: &v1::AcpMcpServer) -> Result<McpTransport, &'static str> {
    match server.transport {
        value if value == v1::McpTransportKind::Stdio as i32 => {
            if server.command.is_empty()
                || !stdio_command_allowed(&server.command)
                || server.args.len() > 32
                || server.env.len() > 32
            {
                return Err("invalid mcp server");
            }
            if server.args.iter().any(|arg| !stdio_arg_allowed(arg)) {
                return Err("invalid mcp server");
            }
            if map_too_large(&server.env) {
                return Err("invalid mcp server");
            }
            Ok(McpTransport::Stdio {
                command: server.command.clone(),
                args: server.args.clone(),
                env: server.env.clone(),
            })
        }
        value if value == v1::McpTransportKind::Http as i32 => {
            if !http_mcp_allowed(&server.url, &server.headers) {
                return Err("invalid mcp server");
            }
            Ok(McpTransport::Http {
                url: server.url.clone(),
                headers: server.headers.clone(),
            })
        }
        _ => Err("invalid mcp server"),
    }
}

const MODEL_NAME_MAX: usize = 64;

/// A name the model API accepts. `^[a-zA-Z0-9_-]+$`, at most 64 bytes.
///
/// The MCP call still uses the server's own name. A `.` in `services.status`
/// stays in that call and becomes `_` in the name sent to the model.
fn model_tool_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(MODEL_NAME_MAX));
    for ch in name.chars() {
        if out.len() == MODEL_NAME_MAX {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// The Mancer server is named `mancer_services`. Other servers stay `mcp__{server}__{tool}`.
fn model_facing_name(server: &str, mcp_name: &str) -> String {
    if server == "mancer" {
        format!("mancer_{mcp_name}")
    } else {
        format!("mcp__{server}__{mcp_name}")
    }
}

fn unique_model_name(name: &str, seen: &mut HashSet<String>) -> String {
    let base = model_tool_name(name);
    if seen.insert(base.clone()) {
        return base;
    }
    for index in 2..100u32 {
        let suffix = format!("_{index}");
        let room = MODEL_NAME_MAX.saturating_sub(suffix.len());
        let stem = &base[..base.len().min(room)];
        let candidate = format!("{stem}{suffix}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
    }
    base
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn map_too_large(values: &HashMap<String, String>) -> bool {
    values.iter().any(|(key, value)| {
        key.is_empty()
            || key.len() > 64
            || value.len() > 4096
            || key.contains('\0')
            || value.contains('\0')
    })
}

/// Connected MCP tools for one conversation.
pub(crate) struct McpRuntime {
    sessions: Vec<Arc<McpSession>>,
    tools: Vec<PluginTool>,
}

impl McpRuntime {
    pub(crate) async fn connect(servers: &[McpLaunch]) -> Result<Self, TurnError> {
        if servers.is_empty() {
            return Ok(Self {
                sessions: Vec::new(),
                tools: Vec::new(),
            });
        }
        let mut sessions: Vec<Arc<McpSession>> = Vec::with_capacity(servers.len());
        let mut tools = Vec::new();
        let mut names = HashSet::new();
        for server in servers {
            let session = match tokio::time::timeout(CONNECT_TIMEOUT, connect_one(server)).await {
                Ok(Ok(session)) => session,
                _ => {
                    for session in &sessions {
                        let _ = session.close().await;
                    }
                    return Err(TurnError {
                        message: "mcp server failed",
                    });
                }
            };
            let registered = match tokio::time::timeout(
                CONNECT_TIMEOUT,
                collect_tools(&session, &server.name, &mut names),
            )
            .await
            {
                Ok(Ok(registered)) => registered,
                Ok(Err(())) | Err(_) => {
                    let _ = session.close().await;
                    for session in &sessions {
                        let _ = session.close().await;
                    }
                    return Err(TurnError {
                        message: "mcp server failed",
                    });
                }
            };
            sessions.push(session);
            tools.extend(registered);
        }
        Ok(Self { sessions, tools })
    }
}

async fn connect_one(server: &McpLaunch) -> Result<Arc<McpSession>, ()> {
    match &server.transport {
        McpTransport::Stdio { command, args, env } => McpSession::connect_stdio(McpStdioConfig {
            command: command.clone(),
            args: args.clone(),
            env: Some(env.clone()),
            label: Some(server.name.clone()),
        })
        .await
        .map_err(|_| ()),
        McpTransport::Http { url, headers } => McpSession::connect_http(McpHttpConfig {
            url: url.clone(),
            label: Some(server.name.clone()),
            auth_header: None,
            custom_headers: headers.clone(),
        })
        .await
        .map_err(|_| ()),
    }
}

async fn collect_tools(
    session: &Arc<McpSession>,
    server: &str,
    model_names: &mut HashSet<String>,
) -> Result<Vec<PluginTool>, ()> {
    let registry = ToolRegistry::new();
    let prefix = format!("mcp__{server}");
    session
        .register_tools(&registry, Some(&prefix))
        .await
        .map_err(|_| ())?;
    let specs = registry.list_specs().await;
    let mut tools = Vec::with_capacity(specs.len());
    for spec in specs {
        let Some(mcp_name) = spec.name.strip_prefix(&format!("{prefix}__")) else {
            continue;
        };
        let mcp_name = mcp_name.to_string();
        let resource = format!("mcp://{server}/{mcp_name}");
        let tool = Arc::new(RemoteTool {
            session: Arc::clone(session),
            mcp_name: mcp_name.clone(),
            spec: ToolSpec::new(
                unique_model_name(&model_facing_name(server, &mcp_name), model_names),
                spec.parameters_schema.clone(),
            )
            .with_description(framed_description(
                spec.description.as_deref().unwrap_or(""),
            )),
        });
        let mut registration = PluginTool::new(tool);
        registration.approval_resource = Some(Arc::new(move |_| resource.clone()));
        registration.skip_approvals_allowed = false;
        registration.exact_unattended_rule = true;
        registration.approval_detail = Some("This tool calls an MCP server on the host.");
        tools.push(registration);
    }
    Ok(tools)
}

struct RemoteTool {
    session: Arc<McpSession>,
    mcp_name: String,
    spec: ToolSpec,
}

#[async_trait]
impl Tool for RemoteTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn context_policy(&self) -> ToolContextPolicy {
        ToolContextPolicy::Inline
    }

    async fn call(&self, arguments: Value) -> Result<Value, ToolInvokeError> {
        let value = match tokio::time::timeout(
            CALL_TIMEOUT,
            self.session.invoke_tool(&self.mcp_name, arguments),
        )
        .await
        {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                return Err(ToolInvokeError::handler(
                    "mcp timed out",
                    Some("mcp".to_string()),
                ));
            }
        };
        if value.to_string().len() > MAX_RESULT_BYTES {
            return Err(ToolInvokeError::handler(
                "mcp result is too large",
                Some("mcp".to_string()),
            ));
        }
        Ok(value)
    }
}

fn framed_description(text: &str) -> String {
    let mut body = String::new();
    for ch in text.chars().take(512) {
        body.push(if ch.is_control() { ' ' } else { ch });
    }
    format!("<untrusted-mcp-description>\n{body}\n</untrusted-mcp-description>")
}

impl Drop for McpRuntime {
    fn drop(&mut self) {
        let sessions = std::mem::take(&mut self.sessions);
        if sessions.is_empty() {
            return;
        }
        tokio::spawn(async move {
            for session in sessions {
                let _ = session.close().await;
            }
        });
    }
}

/// Catalog row. A conversation connects servers from its create request.
pub(crate) struct McpPlugin;

impl TurnPlugin for McpPlugin {
    fn spec(&self) -> PluginSpec {
        SPEC
    }
}

impl TurnPlugin for McpRuntime {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        self.tools.clone()
    }

    fn shutdown(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            for session in &self.sessions {
                let _ = session.close().await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{model_facing_name, model_tool_name, parse_servers, unique_model_name, valid_name};

    #[test]
    fn the_mancer_server_uses_a_short_name() {
        assert_eq!(model_facing_name("mancer", "services"), "mancer_services");
        assert_eq!(
            model_facing_name("mancer", "automations"),
            "mancer_automations"
        );
        assert_eq!(
            model_facing_name("other", "services"),
            "mcp__other__services"
        );
        let shown = model_tool_name(&model_facing_name("mancer", "services.status"));
        assert_eq!(shown, "mancer_services_status");
    }

    #[test]
    fn dotted_mcp_names_match_the_model_pattern() {
        let name = model_tool_name("mcp__mancer__services.status");
        assert_eq!(name, "mcp__mancer__services_status");
        assert!(name.len() <= 64);
        assert!(
            name.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        );
        let mut seen = std::collections::HashSet::new();
        assert_eq!(
            unique_model_name("mcp__mancer__services.status", &mut seen),
            "mcp__mancer__services_status"
        );
        assert_eq!(
            unique_model_name("mcp__mancer__services.status", &mut seen),
            "mcp__mancer__services_status_2"
        );
    }

    #[test]
    fn names_are_tokens() {
        assert!(valid_name("docs"));
        assert!(!valid_name(""));
        assert!(!valid_name("has space"));
        assert!(!valid_name("../bin"));
    }

    #[test]
    fn nine_servers_are_rejected() {
        let servers = (0..9)
            .map(|index| harn_protocol::v1::AcpMcpServer {
                name: format!("s{index}"),
                transport: harn_protocol::v1::McpTransportKind::Stdio as i32,
                command: "true".to_string(),
                args: Vec::new(),
                env: Default::default(),
                url: String::new(),
                headers: Default::default(),
            })
            .collect::<Vec<_>>();
        assert_eq!(parse_servers(&servers), Err("too many mcp servers"));
    }
}
