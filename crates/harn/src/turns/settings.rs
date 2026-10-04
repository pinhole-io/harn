//! Typed, non-sensitive settings exposed by registered plugins.

use std::collections::{BTreeMap, BTreeSet};

/// Settings stored under `[plugin_settings.<plugin-id>]`.
pub(crate) type PluginSettings = BTreeMap<String, BTreeMap<String, PluginSettingValue>>;

/// Effective settings for every registered plugin.
pub(crate) type ResolvedPluginSettings = BTreeMap<String, BTreeMap<String, ResolvedPluginSetting>>;

/// One value that can be persisted in `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum PluginSettingValue {
    Boolean(bool),
    Integer(i64),
    Text(String),
}

/// Static default for one setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginSettingDefault {
    Boolean(bool),
    Integer(i64),
    Text(&'static str),
}

impl PluginSettingDefault {
    pub(crate) fn value(self) -> PluginSettingValue {
        match self {
            Self::Boolean(value) => PluginSettingValue::Boolean(value),
            Self::Integer(value) => PluginSettingValue::Integer(value),
            Self::Text(value) => PluginSettingValue::Text(value.to_string()),
        }
    }
}

/// Input control and validation rules for one setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginSettingKind {
    Boolean,
    Integer { min: i64, max: i64 },
    Text { max_bytes: usize, allow_empty: bool },
    Choice { options: &'static [&'static str] },
}

/// Static metadata supplied when a plugin is registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PluginSettingSpec {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) description: &'static str,
    pub(crate) kind: PluginSettingKind,
    pub(crate) default: PluginSettingDefault,
    /// Existing environment variables, in precedence order.
    pub(crate) environment: &'static [&'static str],
}

/// Layer that supplied an effective value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginSettingSource {
    Default,
    File,
    Environment,
}

/// One validated effective value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedPluginSetting {
    pub(crate) value: PluginSettingValue,
    pub(crate) source: PluginSettingSource,
}

/// A bounded validation failure safe to return to a local client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PluginSettingError {
    pub(crate) message: &'static str,
}

impl PluginSettingError {
    const fn new(message: &'static str) -> Self {
        Self { message }
    }
}

pub(crate) fn validate_specs(specs: &[PluginSettingSpec]) -> Result<(), PluginSettingError> {
    if specs.len() > 64 {
        return Err(PluginSettingError::new("too many plugin settings"));
    }
    let mut keys = BTreeSet::new();
    for spec in specs {
        if !valid_key(spec.key)
            || spec.label.is_empty()
            || spec.label.len() > 64
            || spec.description.len() > 256
            || !keys.insert(spec.key)
        {
            return Err(PluginSettingError::new("invalid plugin setting schema"));
        }
        validate_kind(spec.kind)?;
        validate_value(spec, &spec.default.value())?;
        let mut environment = BTreeSet::new();
        for name in spec.environment {
            if !valid_environment_name(name) || !environment.insert(*name) {
                return Err(PluginSettingError::new("invalid plugin setting schema"));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_value(
    spec: &PluginSettingSpec,
    value: &PluginSettingValue,
) -> Result<(), PluginSettingError> {
    let valid = match (spec.kind, value) {
        (PluginSettingKind::Boolean, PluginSettingValue::Boolean(_)) => true,
        (PluginSettingKind::Integer { min, max }, PluginSettingValue::Integer(value)) => {
            (min..=max).contains(value)
        }
        (
            PluginSettingKind::Text {
                max_bytes,
                allow_empty,
            },
            PluginSettingValue::Text(value),
        ) => {
            value.len() <= max_bytes
                && (allow_empty || !value.is_empty())
                && !value.chars().any(char::is_control)
        }
        (PluginSettingKind::Choice { options }, PluginSettingValue::Text(value)) => {
            options.contains(&value.as_str())
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(PluginSettingError::new("invalid plugin setting value"))
    }
}

pub(crate) fn resolve_setting(
    spec: &PluginSettingSpec,
    file_value: Option<&PluginSettingValue>,
) -> Result<ResolvedPluginSetting, PluginSettingError> {
    resolve_setting_with(spec, file_value, |name| std::env::var(name).ok())
}

fn resolve_setting_with(
    spec: &PluginSettingSpec,
    file_value: Option<&PluginSettingValue>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<ResolvedPluginSetting, PluginSettingError> {
    let mut resolved = ResolvedPluginSetting {
        value: spec.default.value(),
        source: PluginSettingSource::Default,
    };
    if let Some(value) = file_value {
        validate_value(spec, value)?;
        resolved = ResolvedPluginSetting {
            value: value.clone(),
            source: PluginSettingSource::File,
        };
    }
    for name in spec.environment.iter().rev() {
        let Some(value) = environment(name).filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let value = parse_environment_value(spec, &value)?;
        resolved = ResolvedPluginSetting {
            value,
            source: PluginSettingSource::Environment,
        };
    }
    Ok(resolved)
}

fn parse_environment_value(
    spec: &PluginSettingSpec,
    value: &str,
) -> Result<PluginSettingValue, PluginSettingError> {
    let value = value.trim();
    let parsed = match spec.kind {
        PluginSettingKind::Boolean => match value.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => PluginSettingValue::Boolean(true),
            "0" | "false" | "no" | "off" => PluginSettingValue::Boolean(false),
            _ => {
                return Err(PluginSettingError::new(
                    "invalid plugin setting environment value",
                ));
            }
        },
        PluginSettingKind::Integer { .. } => PluginSettingValue::Integer(
            value
                .parse()
                .map_err(|_| PluginSettingError::new("invalid plugin setting environment value"))?,
        ),
        PluginSettingKind::Text { .. } | PluginSettingKind::Choice { .. } => {
            PluginSettingValue::Text(value.to_string())
        }
    };
    validate_value(spec, &parsed)?;
    Ok(parsed)
}

fn validate_kind(kind: PluginSettingKind) -> Result<(), PluginSettingError> {
    match kind {
        PluginSettingKind::Boolean => Ok(()),
        PluginSettingKind::Integer { min, max } if min <= max => Ok(()),
        PluginSettingKind::Text { max_bytes, .. } if (1..=4096).contains(&max_bytes) => Ok(()),
        PluginSettingKind::Choice { options }
            if !options.is_empty()
                && options.len() <= 32
                && options.iter().all(|option| {
                    !option.is_empty()
                        && option.len() <= 256
                        && !option.chars().any(char::is_control)
                })
                && options.iter().collect::<BTreeSet<_>>().len() == options.len() =>
        {
            Ok(())
        }
        _ => Err(PluginSettingError::new("invalid plugin setting schema")),
    }
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_environment_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::{
        PluginSettingDefault, PluginSettingKind, PluginSettingSource, PluginSettingSpec,
        PluginSettingValue, resolve_setting_with, validate_specs, validate_value,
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
}
