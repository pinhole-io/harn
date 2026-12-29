use super::{
    PluginModelCapability, PluginSettingDefault, PluginSettingKind, PluginSettingSource,
    PluginSettingSpec, PluginSettingValue, resolve_setting_with, validate_specs, validate_value,
};

const CHOICES: &[&str] = &["one", "two"];
const SPEC: PluginSettingSpec = PluginSettingSpec {
    key: "mode",
    label: "Mode",
    description: "Test mode.",
    kind: PluginSettingKind::Choice { options: CHOICES },
    default: PluginSettingDefault::Text("one"),
    environment: &["PRIMARY_MODE", "FALLBACK_MODE"],
};

#[test]
fn validates_each_setting_kind() {
    let specs = [
        PluginSettingSpec {
            key: "enabled",
            label: "Enabled",
            description: "",
            kind: PluginSettingKind::Boolean,
            default: PluginSettingDefault::Boolean(true),
            environment: &[],
        },
        PluginSettingSpec {
            key: "limit",
            label: "Limit",
            description: "",
            kind: PluginSettingKind::Integer { min: 1, max: 3 },
            default: PluginSettingDefault::Integer(2),
            environment: &[],
        },
        PluginSettingSpec {
            key: "name",
            label: "Name",
            description: "",
            kind: PluginSettingKind::Text {
                max_bytes: 8,
                allow_empty: false,
            },
            default: PluginSettingDefault::Text("harn"),
            environment: &[],
        },
        PluginSettingSpec {
            key: "model",
            label: "Model",
            description: "",
            kind: PluginSettingKind::Model {
                provider: Some("openai"),
                capability: None,
            },
            default: PluginSettingDefault::Text("openai:gpt-test"),
            environment: &[],
        },
        SPEC,
    ];

    assert!(validate_specs(&specs).is_ok());
    assert!(validate_value(&specs[1], &PluginSettingValue::Integer(4)).is_err());
    assert!(
        validate_value(
            &specs[2],
            &PluginSettingValue::Text("too-long!".to_string())
        )
        .is_err()
    );
    assert!(
        validate_value(
            &specs[3],
            &PluginSettingValue::Text("openai:gpt-other".to_string())
        )
        .is_ok()
    );
    assert!(
        validate_value(
            &specs[3],
            &PluginSettingValue::Text("gpt-legacy".to_string())
        )
        .is_ok()
    );
    assert!(
        validate_value(
            &specs[3],
            &PluginSettingValue::Text("anthropic:claude".to_string())
        )
        .is_err()
    );
    let any_model = PluginSettingSpec {
        kind: PluginSettingKind::Model {
            provider: None,
            capability: None,
        },
        default: PluginSettingDefault::Text("deepseek:deepseek-chat"),
        ..specs[3]
    };
    assert!(validate_specs(&[any_model]).is_ok());
    assert!(
        validate_value(
            &any_model,
            &PluginSettingValue::Text("deepseek:deepseek-chat".to_string())
        )
        .is_ok()
    );
    assert!(
        validate_value(
            &any_model,
            &PluginSettingValue::Text("openai:text-embedding-3-small".to_string())
        )
        .is_err()
    );
    assert!(
        validate_value(
            &any_model,
            &PluginSettingValue::Text("openai:embedding:text-embedding-3-small".to_string())
        )
        .is_err()
    );
    let embedding_model = PluginSettingSpec {
        kind: PluginSettingKind::Model {
            provider: Some("openai"),
            capability: Some(PluginModelCapability::Embedding),
        },
        default: PluginSettingDefault::Text("openai:text-embedding-3-small"),
        ..specs[3]
    };
    assert!(validate_specs(&[embedding_model]).is_ok());
    for model in ["text-embedding-3-small", "openai:text-embedding-3-small"] {
        assert!(
            validate_value(
                &embedding_model,
                &PluginSettingValue::Text(model.to_string())
            )
            .is_ok()
        );
    }
    assert!(
        validate_value(
            &embedding_model,
            &PluginSettingValue::Text("openai:embedding:text-embedding-3-small".to_string())
        )
        .is_err()
    );
    assert!(
        validate_value(
            &embedding_model,
            &PluginSettingValue::Text("openai:embedding:*".to_string())
        )
        .is_err()
    );
    assert!(validate_value(&SPEC, &PluginSettingValue::Text("missing".to_string())).is_err());
}

#[test]
fn rejects_duplicate_keys_and_invalid_defaults() {
    assert!(validate_specs(&[SPEC, SPEC]).is_err());
    let invalid = PluginSettingSpec {
        default: PluginSettingDefault::Text("missing"),
        ..SPEC
    };
    assert!(validate_specs(&[invalid]).is_err());
}

#[test]
fn environment_wins_over_file_and_primary_wins_over_fallback() {
    let file = PluginSettingValue::Text("two".to_string());
    let resolved = resolve_setting_with(&SPEC, Some(&file), |name| match name {
        "PRIMARY_MODE" => Some("one".to_string()),
        "FALLBACK_MODE" => Some("two".to_string()),
        _ => None,
    });
    match resolved {
        Ok(value) => {
            assert_eq!(value.value, PluginSettingValue::Text("one".to_string()));
            assert_eq!(value.source, PluginSettingSource::Environment);
        }
        Err(error) => panic!("resolve: {}", error.message),
    }
}
