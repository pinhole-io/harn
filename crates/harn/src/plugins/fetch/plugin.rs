use super::request::FetchTool;
use crate::turns::{PluginSpec, PluginTool, TurnPlugin};
use std::sync::Arc;
use superglue::tools::Tool;

pub(crate) const ID: &str = "fetch";
const SPEC: PluginSpec = PluginSpec::new(ID, "Fetch text from an HTTP or HTTPS URL.");
pub(crate) struct Fetch;

impl Fetch {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl TurnPlugin for Fetch {
    fn spec(&self) -> PluginSpec {
        SPEC
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(FetchTool)]
    }

    fn tool_registrations(&self) -> Vec<PluginTool> {
        let mut registration = PluginTool::new(Arc::new(FetchTool));
        registration.approval_resource = Some(Arc::new(|arguments| fetch_resource(arguments)));
        registration.approval_detail = Some("This tool fetches a remote URL.");
        registration.skip_approvals_allowed = false;
        registration.exact_unattended_rule = true;
        vec![registration]
    }
}

fn fetch_resource(arguments: &serde_json::Value) -> String {
    let host = arguments
        .get("url")
        .and_then(serde_json::Value::as_str)
        .and_then(|raw| reqwest::Url::parse(raw).ok())
        .and_then(|url| url.host_str().map(str::to_string))
        .filter(|host| !host.is_empty() && !host.chars().any(char::is_control));
    match host {
        Some(host) => format!("fetch://{host}"),
        None => "fetch://unknown".to_string(),
    }
}
