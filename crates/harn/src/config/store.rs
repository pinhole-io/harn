//! Atomic persistence for the `config.toml` file layer.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{ConfigError, FileConfig, MAX_CONFIG_BYTES, read_config_text};
use crate::turns::{PluginRegistry, PluginSettingValue, PluginSettings};

/// Synchronized owner of the mutable file layer.
pub(crate) struct ConfigFileStore {
    path: PathBuf,
    file: Mutex<FileConfig>,
}

impl ConfigFileStore {
    pub(crate) fn load(path: PathBuf) -> Result<Self, ConfigError> {
        let file = match read_config_text(&path, false)? {
            Some(text) => toml::from_str(&text)
                .map_err(|error| ConfigError::Invalid(crate::fault::safe_error(&error)))?,
            None => FileConfig::default(),
        };
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    pub(crate) fn plugin_settings(&self) -> Result<PluginSettings, ConfigError> {
        let file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        Ok(file.plugin_settings.clone().unwrap_or_default())
    }

    pub(crate) fn set_plugin_setting(
        &self,
        registry: &PluginRegistry,
        plugin_id: &str,
        key: &str,
        value: PluginSettingValue,
    ) -> Result<(), ConfigError> {
        registry
            .validate_setting(plugin_id, key, &value)
            .map_err(|error| ConfigError::Invalid(error.message.to_string()))?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| ConfigError::Write("config lock is unavailable".to_string()))?;
        let mut next = file.clone();
        next.plugin_settings
            .get_or_insert_with(PluginSettings::new)
            .entry(plugin_id.to_string())
            .or_default()
            .insert(key.to_string(), value);
        let text = toml::to_string_pretty(&next)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        if text.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        write_atomic(&self.path, text.as_bytes())?;
        *file = next;
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .ok_or_else(|| ConfigError::Write("config path has no parent".to_string()))?;
    let parent_existed = parent.exists();
    std::fs::create_dir_all(parent)
        .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
    if !parent_existed {
        set_directory_permissions(parent)?;
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
    let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let temporary = parent.join(format!(".{file_name}.tmp-{}-{suffix}", std::process::id()));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        set_file_mode(&mut options);
        let mut output = options
            .open(&temporary)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        output
            .write_all(bytes)
            .and_then(|()| output.sync_all())
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        std::fs::rename(&temporary, path)
            .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
fn set_file_mode(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn set_file_mode(_options: &mut OpenOptions) {}

#[cfg(unix)]
fn set_directory_permissions(path: &Path) -> Result<(), ConfigError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| ConfigError::Write(crate::fault::safe_error(&error)))
}

#[cfg(not(unix))]
fn set_directory_permissions(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ConfigFileStore;
    use crate::turns::{
        PluginRegistry, PluginSettingDefault, PluginSettingKind, PluginSettingSpec,
        PluginSettingValue, TurnPlugin,
    };

    const SETTINGS: &[PluginSettingSpec] = &[PluginSettingSpec {
        key: "enabled",
        label: "Enabled",
        description: "Test setting.",
        kind: PluginSettingKind::Boolean,
        default: PluginSettingDefault::Boolean(false),
        environment: &[],
    }];

    struct Configurable;

    impl TurnPlugin for Configurable {
        fn id(&self) -> &'static str {
            "configurable"
        }

        fn settings(&self) -> &'static [PluginSettingSpec] {
            SETTINGS
        }
    }

    #[test]
    fn update_preserves_existing_fields_and_uses_private_mode() {
        let directory = std::env::temp_dir().join(format!(
            "harn-config-store-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            panic!("create temp config directory: {error}");
        }
        let path = directory.join("config.toml");
        if let Err(error) = std::fs::write(&path, "model = \"openai:test\"\n") {
            panic!("write initial config: {error}");
        }
        let store = match ConfigFileStore::load(path.clone()) {
            Ok(store) => store,
            Err(error) => panic!("load config store: {error}"),
        };
        let mut registry = PluginRegistry::new();
        if let Err(error) = registry.register(Arc::new(Configurable)) {
            panic!("register plugin: {}", error.message);
        }

        if let Err(error) = store.set_plugin_setting(
            &registry,
            "configurable",
            "enabled",
            PluginSettingValue::Boolean(true),
        ) {
            panic!("persist plugin setting: {error}");
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("read config: {error}"),
        };
        assert!(text.contains("model = \"openai:test\""));
        assert!(text.contains("[plugin_settings.configurable]"));
        assert!(text.contains("enabled = true"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = match std::fs::metadata(&path) {
                Ok(metadata) => metadata.permissions().mode() & 0o777,
                Err(error) => panic!("config metadata: {error}"),
            };
            assert_eq!(mode, 0o600);
        }
        if let Err(error) = std::fs::remove_dir_all(directory) {
            panic!("remove temp config directory: {error}");
        }
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    }
}
