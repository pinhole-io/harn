use super::request::FetchTool;
use crate::turns::TurnPlugin;
use superglue::tools::Tool;

pub(crate) const ID: &str = "fetch";
pub(crate) struct Fetch;

impl Fetch {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl TurnPlugin for Fetch {
    fn id(&self) -> &'static str {
        ID
    }

    fn description(&self) -> &'static str {
        "Fetch text from an HTTP or HTTPS URL."
    }

    fn tools(&self) -> Vec<std::sync::Arc<dyn Tool>> {
        vec![std::sync::Arc::new(FetchTool)]
    }
}
