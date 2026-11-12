//! Model and thinking options for one ACP connection.
//!
//! The selected values live for this process. A new process starts from the server default.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};

pub(super) struct Choices {
    base_url: String,
    sessions: Mutex<HashMap<String, Choice>>,
    titled: Mutex<HashSet<String>>,
}

#[derive(Clone)]
struct Choice {
    model: String,
    thinking: String,
}

impl Choices {
    pub(super) fn new(base_url: String) -> Self {
        Self {
            base_url,
            sessions: Mutex::new(HashMap::new()),
            titled: Mutex::new(HashSet::new()),
        }
    }

    pub(super) fn has_title(&self, session: &str) -> bool {
        self.titled
            .lock()
            .ok()
            .is_some_and(|titles| titles.contains(session))
    }

    pub(super) fn mark_titled(&self, session: &str) {
        if let Ok(mut titles) = self.titled.lock() {
            titles.insert(session.to_string());
        }
    }

    pub(super) fn forget(&self, session: &str) {
        if let Ok(mut choices) = self.sessions.lock() {
            choices.remove(session);
        }
        if let Ok(mut titles) = self.titled.lock() {
            titles.remove(session);
        }
    }

    pub(super) async fn context_window(&self, session: &str) -> Option<u64> {
        let model = self.remembered(session)?.model;
        if model.is_empty() {
            return None;
        }
        let list = crate::client::fetch_model_list(&self.base_url).await.ok()?;
        let tokens = list
            .details
            .iter()
            .find(|info| info.id == model)?
            .context_tokens;
        if tokens == 0 {
            None
        } else {
            Some(u64::from(tokens))
        }
    }

    pub(super) async fn session_options(&self, session: &str) -> Vec<SessionConfigOption> {
        let preferred = match self.remembered(session) {
            Some(choice) => choice,
            None => server_choice(&self.base_url).await,
        };
        let Ok(list) = crate::client::fetch_model_list(&self.base_url).await else {
            return Vec::new();
        };
        let advertised = advertise(&list, &preferred);
        self.remember(session, advertised.choice);
        advertised.options
    }

    pub(super) async fn store(&self, session: &str, config_id: &str, value: String) {
        let mut choice = match self.remembered(session) {
            Some(choice) => choice,
            None => server_choice(&self.base_url).await,
        };
        if config_id == "model" {
            choice.model = value;
        } else {
            choice.thinking = value;
        }
        self.remember(session, choice);
    }

    fn remembered(&self, session: &str) -> Option<Choice> {
        self.sessions
            .lock()
            .ok()
            .and_then(|choices| choices.get(session).cloned())
    }

    fn remember(&self, session: &str, choice: Choice) {
        if let Ok(mut choices) = self.sessions.lock() {
            choices.insert(session.to_string(), choice);
        }
    }
}

async fn server_choice(base_url: &str) -> Choice {
    match crate::client::fetch_server_info(base_url).await {
        Ok(info) => Choice {
            model: info.model,
            thinking: info.thinking,
        },
        Err(_) => Choice {
            model: String::new(),
            thinking: String::new(),
        },
    }
}

struct Advertised {
    options: Vec<SessionConfigOption>,
    choice: Choice,
}

fn advertise(list: &harn_protocol::v1::ModelList, preferred: &Choice) -> Advertised {
    let models: Vec<&harn_protocol::v1::ModelInfo> = list
        .details
        .iter()
        .filter(|model| chat_model(model))
        .collect();
    let Some(current) = models
        .iter()
        .copied()
        .find(|model| model.id == preferred.model)
        .or_else(|| models.first().copied())
    else {
        return Advertised {
            options: Vec::new(),
            choice: preferred.clone(),
        };
    };
    let ids = models
        .iter()
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    let mut options = vec![
        SessionConfigOption::select("model", "Model", current.id.clone(), select_values(&ids))
            .category(SessionConfigOptionCategory::Model),
    ];
    let thinking = if current
        .reasoning_levels
        .iter()
        .any(|level| level == &preferred.thinking)
    {
        preferred.thinking.clone()
    } else {
        current
            .reasoning_levels
            .first()
            .cloned()
            .unwrap_or_default()
    };
    if !current.reasoning_levels.is_empty() {
        options.push(
            SessionConfigOption::select(
                "thinking",
                "Thinking",
                thinking.clone(),
                select_values(&current.reasoning_levels),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }
    Advertised {
        options,
        choice: Choice {
            model: current.id.clone(),
            thinking,
        },
    }
}

fn chat_model(model: &harn_protocol::v1::ModelInfo) -> bool {
    !model.embedding && !crate::turns::is_embedding_model(&model.id)
}

fn select_values(values: &[String]) -> Vec<SessionConfigSelectOption> {
    values
        .iter()
        .map(|value| SessionConfigSelectOption::new(value.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Choice, advertise};

    fn info(id: &str, embedding: bool) -> harn_protocol::v1::ModelInfo {
        harn_protocol::v1::ModelInfo {
            id: id.to_string(),
            context_tokens: 0,
            reasoning_levels: vec!["none".to_string(), "low".to_string()],
            embedding,
        }
    }

    #[test]
    fn model_option_keeps_the_selected_chat_model() {
        let list = harn_protocol::v1::ModelList {
            models: Vec::new(),
            details: vec![
                info("groq:embedding:*", false),
                info("groq:llama", false),
                info("deepseek:chat", false),
            ],
        };
        let selected = advertise(
            &list,
            &Choice {
                model: "deepseek:chat".to_string(),
                thinking: "low".to_string(),
            },
        );
        assert_eq!(selected.choice.model, "deepseek:chat");
        assert_eq!(selected.choice.thinking, "low");
        let fallback = advertise(
            &list,
            &Choice {
                model: String::new(),
                thinking: String::new(),
            },
        );
        assert_eq!(fallback.choice.model, "groq:llama");
        assert_eq!(fallback.choice.thinking, "none");
    }
}
