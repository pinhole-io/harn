use super::core_event::core_config_message;
use super::*;

pub(super) async fn config_view(State(state): State<AppState>) -> Response {
    let (file, core, configured) = match &state.config_store {
        Some(store) => {
            match (
                store.plugin_settings(),
                store.core_settings(),
                store.plugin_ids(),
            ) {
                (Ok(settings), Ok(core), Ok(ids)) => (settings, core, ids),
                _ => return text(StatusCode::INTERNAL_SERVER_ERROR, "config read failed"),
            }
        }
        None => (
            crate::turns::PluginSettings::new(),
            crate::config::CoreSettings::default(),
            None,
        ),
    };
    let resolved = match state.plugin_registry.resolve_settings(&file) {
        Ok(settings) => settings,
        Err(error) => return text(StatusCode::BAD_REQUEST, error.message),
    };
    let plugins = state
        .plugin_registry
        .plugins()
        .iter()
        .map(|plugin| {
            let values = resolved.get(plugin.id());
            let settings = plugin
                .settings()
                .iter()
                .filter_map(|spec| {
                    values
                        .and_then(|values| values.get(spec.key))
                        .map(|resolved| setting_descriptor(spec, resolved))
                })
                .collect();
            v1::PluginConfigDescriptor {
                id: plugin.id().to_string(),
                enabled: match &configured {
                    Some(ids) => ids.iter().any(|id| id == plugin.id()),
                    None => state
                        .plugins
                        .iter()
                        .any(|enabled| enabled.id() == plugin.id()),
                },
                settings,
                description: plugin.description().to_string(),
            }
        })
        .collect();
    protobuf(
        v1::ConfigView {
            plugins,
            core: Some(core_config_message(&core)),
        }
        .encode_to_vec(),
    )
}

pub(super) async fn update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::PluginSettingUpdate>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let Some(value) = request.value.and_then(|value| value.value) else {
        return text(StatusCode::BAD_REQUEST, "plugin setting value is required");
    };
    let value = match value {
        v1::plugin_setting_value::Value::Boolean(value) => {
            crate::turns::PluginSettingValue::Boolean(value)
        }
        v1::plugin_setting_value::Value::Integer(value) => {
            crate::turns::PluginSettingValue::Integer(value)
        }
        v1::plugin_setting_value::Value::Text(value) => {
            crate::turns::PluginSettingValue::Text(value)
        }
    };
    let Some(store) = &state.config_store else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "config file is unavailable",
        );
    };
    match store.set_plugin_setting(
        state.plugin_registry.as_ref(),
        &request.plugin_id,
        &request.key,
        value,
    ) {
        Ok(()) => protobuf(
            v1::ConfigUpdateResult {
                saved: true,
                restart_required: true,
            }
            .encode_to_vec(),
        ),
        Err(crate::ConfigError::Invalid(_)) => {
            text(StatusCode::BAD_REQUEST, "invalid plugin setting")
        }
        Err(crate::ConfigError::TooLarge) => {
            text(StatusCode::PAYLOAD_TOO_LARGE, "config file is too large")
        }
        Err(_) => text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    }
}

pub(super) async fn update_plugin_enabled(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::PluginEnableUpdate>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let Some(store) = &state.config_store else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "config file is unavailable",
        );
    };
    let running: Vec<String> = state
        .plugins
        .iter()
        .map(|plugin| plugin.id().to_string())
        .collect();
    let environment_overrides = std::env::var("HARN_PLUGINS")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let store = Arc::clone(store);
    let registry = Arc::clone(&state.plugin_registry);
    let plugin_id = request.plugin_id;
    let enabled = request.enabled;
    let saved = match tokio::task::spawn_blocking(move || {
        store.set_plugin_enabled(
            registry.as_ref(),
            &running,
            &plugin_id,
            enabled,
            environment_overrides,
        )
    })
    .await
    {
        Ok(result) => result,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    };
    match saved {
        Ok(()) => protobuf(
            v1::ConfigUpdateResult {
                saved: true,
                restart_required: true,
            }
            .encode_to_vec(),
        ),
        Err(crate::ConfigError::InvalidPlugin) => text(StatusCode::BAD_REQUEST, "invalid plugin"),
        Err(crate::ConfigError::PluginNeedsSessions) => text(
            StatusCode::BAD_REQUEST,
            "sessions stays on while agents, dispatcher, or porque is on",
        ),
        Err(crate::ConfigError::PluginListFromEnvironment) => text(
            StatusCode::CONFLICT,
            "HARN_PLUGINS overrides the plugin list",
        ),
        Err(crate::ConfigError::TooLarge) => {
            text(StatusCode::PAYLOAD_TOO_LARGE, "config file is too large")
        }
        Err(_) => text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    }
}

pub(super) fn setting_descriptor(
    spec: &crate::turns::PluginSettingSpec,
    resolved: &crate::turns::ResolvedPluginSetting,
) -> v1::PluginSettingDescriptor {
    let (
        setting_type,
        minimum,
        maximum,
        max_bytes,
        choices,
        allow_empty,
        model_provider,
        model_capability,
    ) = match spec.kind {
        crate::turns::PluginSettingKind::Boolean => (
            v1::PluginSettingType::Boolean,
            0,
            0,
            0,
            Vec::new(),
            false,
            "",
            v1::PluginModelCapability::Unspecified,
        ),
        crate::turns::PluginSettingKind::Integer { min, max } => (
            v1::PluginSettingType::Integer,
            min,
            max,
            0,
            Vec::new(),
            false,
            "",
            v1::PluginModelCapability::Unspecified,
        ),
        crate::turns::PluginSettingKind::Text {
            max_bytes,
            allow_empty,
        } => (
            v1::PluginSettingType::Text,
            0,
            0,
            u64::try_from(max_bytes).unwrap_or(u64::MAX),
            Vec::new(),
            allow_empty,
            "",
            v1::PluginModelCapability::Unspecified,
        ),
        crate::turns::PluginSettingKind::Choice { options } => (
            v1::PluginSettingType::Choice,
            0,
            0,
            0,
            options.iter().map(|option| (*option).to_string()).collect(),
            false,
            "",
            v1::PluginModelCapability::Unspecified,
        ),
        crate::turns::PluginSettingKind::Model {
            provider,
            capability,
        } => (
            v1::PluginSettingType::Model,
            0,
            0,
            0,
            Vec::new(),
            false,
            provider.unwrap_or_default(),
            match capability {
                Some(crate::turns::PluginModelCapability::Embedding) => {
                    v1::PluginModelCapability::Embedding
                }
                None => v1::PluginModelCapability::Unspecified,
            },
        ),
    };
    let value = match &resolved.value {
        crate::turns::PluginSettingValue::Boolean(value) => {
            v1::plugin_setting_value::Value::Boolean(*value)
        }
        crate::turns::PluginSettingValue::Integer(value) => {
            v1::plugin_setting_value::Value::Integer(*value)
        }
        crate::turns::PluginSettingValue::Text(value) => {
            v1::plugin_setting_value::Value::Text(value.clone())
        }
    };
    let source = match resolved.source {
        crate::turns::PluginSettingSource::Default => v1::PluginSettingSource::Default,
        crate::turns::PluginSettingSource::File => v1::PluginSettingSource::File,
        crate::turns::PluginSettingSource::Environment => v1::PluginSettingSource::Environment,
    };
    v1::PluginSettingDescriptor {
        key: spec.key.to_string(),
        label: spec.label.to_string(),
        description: spec.description.to_string(),
        r#type: setting_type as i32,
        value: Some(v1::PluginSettingValue { value: Some(value) }),
        source: source as i32,
        minimum,
        maximum,
        max_bytes,
        choices,
        allow_empty,
        model_provider: model_provider.to_string(),
        model_capability: model_capability as i32,
    }
}

pub(super) struct StreamState {
    pub(super) gap: Option<Bytes>,
    pub(super) replay: std::collections::VecDeque<LiveEvent>,
    pub(super) rx: broadcast::Receiver<LiveEvent>,
    pub(super) last_seq: u64,
    pub(super) stop: bool,
    pub(super) shutdown: CancellationToken,
    pub(super) conversation_id: String,
    pub(super) permit: SubscriberPermit,
}
