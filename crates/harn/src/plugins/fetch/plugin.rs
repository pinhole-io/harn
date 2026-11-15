use super::request::FetchTool;
use crate::turns::{PluginSpec, TurnPlugin};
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

    fn tools(&self) -> Vec<std::sync::Arc<dyn Tool>> {
        vec![std::sync::Arc::new(FetchTool)]
    }
}
