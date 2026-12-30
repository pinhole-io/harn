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

#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn event_stream_end_logs_its_reason() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (tx, rx) = tokio::sync::broadcast::channel(1);
    for seq in 1..=3 {
        let _ = tx.send(crate::server::log::LiveEvent {
            seq,
            frame: axum::body::Bytes::new(),
        });
    }
    let state = super::StreamState {
        gap: None,
        replay: std::collections::VecDeque::new(),
        rx,
        last_seq: 0,
        stop: false,
        shutdown: tokio_util::sync::CancellationToken::new(),
        conversation_id: "conv-1".to_string(),
        permit: super::SubscriberPermit { counter: None },
    };
    assert!(super::next_frame(state).await.is_some());

    let logged =
        String::from_utf8_lossy(&buffer.0.lock().unwrap_or_else(|poison| poison.into_inner()))
            .into_owned();
    assert!(logged.contains("event stream ended"), "{logged}");
    assert!(logged.contains("reason=\"lagged\""), "{logged}");
    assert!(logged.contains("conv-1"), "{logged}");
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
