//! MCP servers supplied by one ACP conversation.
//!
//! Each server starts on the host. Tool calls stay behind the approval gate.
//! `skip_approvals` does not cover `mcp://` resources.

use std::collections::HashMap;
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
    for spec in specs {
        let Some(mcp_name) = spec.name.strip_prefix(&format!("{prefix}__")) else {
            continue;
        };
        let mcp_name = mcp_name.to_string();
        let resource = format!("mcp://{server}/{mcp_name}");
        let tool = Arc::new(RemoteTool {
            session: Arc::clone(session),
            mcp_name: mcp_name.clone(),
            spec: ToolSpec::new(spec.name.clone(), spec.parameters_schema.clone())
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
    use super::{parse_servers, valid_name};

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
