use super::{parse_after, setting_descriptor};
use crate::turns::{
    PluginModelCapability, PluginSettingDefault, PluginSettingKind, PluginSettingSource,
    PluginSettingSpec, PluginSettingValue, ResolvedPluginSetting,
};

#[test]
fn missing_after_is_zero() {
    assert_eq!(parse_after(None), Ok(0));
    assert_eq!(parse_after(Some("")), Ok(0));
    assert_eq!(parse_after(Some("after=4")), Ok(4));
}

#[tokio::test]
async fn shutdown_ends_the_event_stream() {
    let (tx, rx) = tokio::sync::broadcast::channel(4);
    let shutdown = tokio_util::sync::CancellationToken::new();
    shutdown.cancel();
    let state = super::StreamState {
        gap: None,
        replay: std::collections::VecDeque::new(),
        rx,
        last_seq: 0,
        stop: false,
        shutdown,
        conversation_id: String::new(),
        permit: super::SubscriberPermit { counter: None },
    };
    assert!(super::next_frame(state).await.is_none());
    drop(tx);
}

#[test]
fn bad_after_is_rejected() {
    assert_eq!(parse_after(Some("after=nope")), Err(()));
    assert_eq!(parse_after(Some("after=-1")), Err(()));
    assert_eq!(parse_after(Some(&"a".repeat(65))), Err(()));
}

#[test]
fn model_setting_describes_its_gateway_provider_and_capability() {
    let spec = PluginSettingSpec {
        key: "model",
        label: "Model",
        description: "",
        kind: PluginSettingKind::Model {
            provider: Some("openai"),
            capability: Some(PluginModelCapability::Embedding),
        },
        default: PluginSettingDefault::Text("openai:text-embedding-test"),
        environment: &[],
    };
    let resolved = ResolvedPluginSetting {
        value: PluginSettingValue::Text("openai:text-embedding-test".to_string()),
        source: PluginSettingSource::Default,
    };

    let descriptor = setting_descriptor(&spec, &resolved);

    assert_eq!(
        descriptor.r#type,
        harn_protocol::v1::PluginSettingType::Model as i32
    );
    assert_eq!(descriptor.model_provider, "openai");
    assert_eq!(
        descriptor.model_capability,
        harn_protocol::v1::PluginModelCapability::Embedding as i32
    );
    assert!(descriptor.choices.is_empty());
}
