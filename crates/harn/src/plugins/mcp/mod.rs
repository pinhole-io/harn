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

fn parse_transport(server: &v1::AcpMcpServer) -> Result<McpTransport, &'static str> {
    match server.transport.as_str() {
        "stdio" => {
            if server.command.is_empty()
                || server.command.len() > 256
                || server.command.contains('\0')
                || server.args.len() > 32
                || server.env.len() > 32
            {
                return Err("invalid mcp server");
            }
            if server
                .args
                .iter()
                .any(|arg| arg.len() > 1024 || arg.contains('\0'))
            {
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
        "http" => {
            if !server.url.starts_with("http://") && !server.url.starts_with("https://") {
                return Err("invalid mcp server");
            }
            if server.url.len() > 512 || server.headers.len() > 16 || map_too_large(&server.headers)
            {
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
            let registered = match collect_tools(&session, &server.name).await {
                Ok(registered) => registered,
                Err(()) => {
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

async fn collect_tools(session: &Arc<McpSession>, server: &str) -> Result<Vec<PluginTool>, ()> {
    let registry = ToolRegistry::new();
    let prefix = format!("mcp__{server}");
    session
        .register_tools(&registry, Some(&prefix))
        .await
        .map_err(|_| ())?;
    let specs = registry.list_specs().await;
    let mut tools = Vec::with_capacity(specs.len());
    let mut model_names = HashSet::new();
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
                unique_model_name(&model_facing_name(server, &mcp_name), &mut model_names),
                spec.parameters_schema.clone(),
            )
            .with_description(spec.description.clone().unwrap_or_default()),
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
        let value = self.session.invoke_tool(&self.mcp_name, arguments).await?;
        if value.to_string().len() > MAX_RESULT_BYTES {
            return Err(ToolInvokeError::handler(
                "mcp result is too large",
                Some("mcp".to_string()),
            ));
        }
        Ok(value)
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
                transport: "stdio".to_string(),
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
