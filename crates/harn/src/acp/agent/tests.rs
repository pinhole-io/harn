use agent_client_protocol::v1::schema::{
    ContentBlock, SystemPrompt, SystemPromptMode, TextContent,
};

use super::client_system_prompt;

fn kept(prompt: Option<&SystemPrompt>) -> String {
    match client_system_prompt(prompt) {
        Ok(text) => text,
        Err(error) => panic!("{}", error.text()),
    }
}

#[test]
fn an_append_prompt_is_kept_and_override_is_rejected() {
    assert_eq!(kept(None), "");
    let append = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new(
        "Prefer small diffs.",
    ))])
    .mode(SystemPromptMode::Append);
    assert_eq!(kept(Some(&append)), "Prefer small diffs.");
    let joined = SystemPrompt::new(vec![
        ContentBlock::Text(TextContent::new("one")),
        ContentBlock::Text(TextContent::new("two")),
    ]);
    assert_eq!(kept(Some(&joined)), "one\n\ntwo");
    let override_mode = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new("no"))])
        .mode(SystemPromptMode::Override);
    assert!(client_system_prompt(Some(&override_mode)).is_err());
    let empty = SystemPrompt::new(Vec::new());
    assert!(client_system_prompt(Some(&empty)).is_err());
}

#[test]
fn a_client_error_keeps_its_status_and_message() {
    let error = super::client_protocol_error(crate::client::ClientError::Status {
        status: 404,
        detail: ": missing".to_string(),
    });
    assert_eq!(
        error.code,
        agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
    );
    let text = error.to_string();
    assert!(text.contains("404"));
    assert!(text.contains("missing"));
}

#[test]
fn last_call_usage_returns_newest_assistant_usage() {
    assert_eq!(super::last_call_usage(&[]), super::LastCallUsage::default());
    let entries = vec![
        harn_protocol::v1::SessionEntry {
            id: "1".to_string(),
            parent_id: String::new(),
            timestamp: String::new(),
            body: Some(harn_protocol::v1::session_entry::Body::Assistant(
                harn_protocol::v1::SessionAssistant {
                    text: "first".to_string(),
                    prompt_tokens: Some(1_200),
                    cached_tokens: Some(800),
                    ..Default::default()
                },
            )),
        },
        harn_protocol::v1::SessionEntry {
            id: "2".to_string(),
            parent_id: "1".to_string(),
            timestamp: String::new(),
            body: Some(harn_protocol::v1::session_entry::Body::Assistant(
                harn_protocol::v1::SessionAssistant {
                    text: "second".to_string(),
                    prompt_tokens: Some(6_400),
                    cached_tokens: Some(5_100),
                    ..Default::default()
                },
            )),
        },
    ];
    assert_eq!(
        super::last_call_usage(&entries),
        super::LastCallUsage {
            used: 6_400,
            prompt: Some(6_400),
            cached: Some(5_100),
        }
    );
}
