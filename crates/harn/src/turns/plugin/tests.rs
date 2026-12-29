use std::pin::Pin;
use std::sync::Arc;

use super::{
    Hook, PluginError, PluginRegistry, PluginSpec, PromptContext, PromptSlots, TurnDone,
    TurnPlugin, TurnPrep, catalog, plugin_report, run_hook, run_prompt,
};
use crate::prompting::{PromptBuilder, PromptSlot};
use crate::turns::{PluginSettingDefault, PluginSettingKind, PluginSettingSpec};

struct Named(&'static str);

impl TurnPlugin for Named {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named(self.0)
    }
}

struct PromptNamed(&'static str);

impl TurnPlugin for PromptNamed {
    fn spec(&self) -> PluginSpec {
        PluginSpec::named("prompt")
    }

    fn contribute_prompt<'a>(
        &'a self,
        _context: &'a PromptContext<'_>,
        slots: &'a mut PromptSlots,
    ) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>> {
        Box::pin(async move { slots.add(PromptSlot::DynamicPlugin, self.0) })
    }
}

struct InvalidSettings;

impl TurnPlugin for InvalidSettings {
    fn spec(&self) -> PluginSpec {
        const SETTINGS: &[PluginSettingSpec] = &[
            PluginSettingSpec {
                key: "same",
                label: "Same",
                description: "",
                kind: PluginSettingKind::Boolean,
                default: PluginSettingDefault::Boolean(false),
                environment: &[],
            },
            PluginSettingSpec {
                key: "same",
                label: "Duplicate",
                description: "",
                kind: PluginSettingKind::Boolean,
                default: PluginSettingDefault::Boolean(false),
                environment: &[],
            },
        ];
        PluginSpec::named("invalid-settings").with_settings(SETTINGS)
    }
}

fn registry(ids: &[&'static str]) -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    for id in ids {
        match registry.register(Arc::new(Named(id))) {
            Ok(()) => {}
            Err(err) => panic!("register {id}: {}", err.message),
        }
    }
    registry
}

#[tokio::test]
async fn prompt_contributions_follow_plugin_order() {
    let current_time = jiff::Timestamp::now();
    let context = PromptContext {
        user_text: "hello",
        system_note: "",
        current_time,
    };
    let plugins: Vec<Arc<dyn TurnPlugin>> =
        vec![Arc::new(PromptNamed("one")), Arc::new(PromptNamed("two"))];
    let mut slots = PromptSlots::new();
    assert!(run_prompt(&plugins, &context, &mut slots).await.is_ok());
    let prompt = match PromptBuilder::new(context, slots).build() {
        Ok(prompt) => prompt,
        Err(err) => panic!("prompt: {err}"),
    };

    assert_eq!(&prompt.volatile[..2], ["one", "two"]);
}

#[test]
fn enable_follows_the_requested_order() {
    let registry = registry(&["one", "two"]);
    let enabled = match registry.enable(&["two".to_string(), "one".to_string()]) {
        Ok(enabled) => enabled,
        Err(err) => panic!("enable: {}", err.message),
    };
    let ids: Vec<&str> = enabled.iter().map(|plugin| plugin.id()).collect();
    assert_eq!(ids, ["two", "one"]);
}

#[test]
fn enable_skips_harn_fetch_when_charlotte_is_enabled() {
    let registry = registry(&["fetch", "charlotte", "sessions"]);
    let enabled = match registry.enable(&[
        "fetch".to_string(),
        "charlotte".to_string(),
        "sessions".to_string(),
    ]) {
        Ok(enabled) => enabled,
        Err(err) => panic!("enable: {}", err.message),
    };
    let ids: Vec<&str> = enabled.iter().map(|plugin| plugin.id()).collect();
    assert_eq!(ids, ["charlotte", "sessions"]);
}

#[test]
fn settings_for_an_unregistered_plugin_are_skipped() {
    let registry = registry(&["one"]);
    let mut file = crate::turns::PluginSettings::new();
    file.insert("missing".to_string(), Default::default());
    let resolved = match registry.resolve_settings(&file) {
        Ok(resolved) => resolved,
        Err(err) => panic!("resolve: {}", err.message),
    };
    assert!(resolved.contains_key("one"));
    assert!(!resolved.contains_key("missing"));
}

#[test]
fn unknown_and_duplicate_ids_fail() {
    let registry = registry(&["one"]);
    assert_eq!(
        registry.enable(&["missing".to_string()]).map(|_| ()),
        Err(PluginError {
            message: "unknown plugin"
        })
    );
    assert_eq!(
        registry
            .enable(&["one".to_string(), "one".to_string()])
            .map(|_| ()),
        Err(PluginError {
            message: "duplicate plugin"
        })
    );
}

#[test]
fn registration_rejects_invalid_setting_schemas() {
    let mut registry = PluginRegistry::new();
    assert_eq!(
        registry.register(Arc::new(InvalidSettings)),
        Err(PluginError {
            message: "invalid plugin settings"
        })
    );
}

#[test]
fn catalog_report_marks_unknown_ids() {
    let report = plugin_report(&["missing".to_string()]);
    let mut expected = vec!["tools-core", "fetch", "plan", "skills", "sessions"];
    #[cfg(feature = "porque")]
    expected.push("porque");
    #[cfg(feature = "ideas")]
    expected.push("ideas");
    #[cfg(feature = "charlotte")]
    expected.push("charlotte");
    #[cfg(feature = "keel")]
    expected.push("keel");
    expected.extend([
        "user-input",
        "processes",
        "agents",
        "dispatcher",
        "mcp",
        "lua",
    ]);

    assert_eq!(
        report
            .known
            .iter()
            .map(|plugin| plugin.id)
            .collect::<Vec<_>>(),
        expected
    );
    assert!(report.known.iter().all(|plugin| !plugin.enabled));
    assert!(
        report
            .known
            .iter()
            .all(|plugin| !plugin.description.is_empty())
    );
    assert_eq!(report.unknown, ["missing".to_string()]);
    let ids = match catalog() {
        Ok(catalog) => catalog.ids(),
        Err(err) => panic!("catalog: {}", err.message),
    };
    assert_eq!(ids, expected);
}

#[test]
fn tools_are_empty_unless_tools_core_is_enabled() {
    let catalog = match catalog() {
        Ok(catalog) => catalog,
        Err(err) => panic!("catalog: {}", err.message),
    };
    let disabled = match catalog.enable(&[]) {
        Ok(plugins) => plugins,
        Err(err) => panic!("enable: {}", err.message),
    };
    assert!(disabled.is_empty());
    assert!(Named("one").tools().is_empty());
    let enabled = match catalog.enable(&["tools-core".to_string()]) {
        Ok(plugins) => plugins,
        Err(err) => panic!("enable tools-core: {}", err.message),
    };
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].tools().len(), 7);
    let sessions = match catalog.enable(&["sessions".to_string()]) {
        Ok(plugins) => plugins,
        Err(err) => panic!("enable sessions: {}", err.message),
    };
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].session().is_some());
    let processes = match catalog.enable(&["processes".to_string()]) {
        Ok(plugins) => plugins,
        Err(err) => panic!("enable processes: {}", err.message),
    };
    assert_eq!(processes.len(), 1);
    assert_eq!(processes[0].tools().len(), 5);
}

#[tokio::test]
async fn default_hook_accepts_both_points() {
    let plugin = Named("one");
    let mut prep = TurnPrep {
        messages: Vec::new(),
    };
    match plugin.on(Hook::BeforeModel(&mut prep)).await {
        Ok(()) => {}
        Err(err) => panic!("before: {}", err.message),
    }
    let mut done = TurnDone {
        user_text: "hi".to_string(),
        assistant_text: "ok".to_string(),
    };
    match plugin.on(Hook::AfterModel(&mut done)).await {
        Ok(()) => {}
        Err(err) => panic!("after: {}", err.message),
    }
    match run_hook(&[Arc::new(Named("one"))], Hook::AfterModel(&mut done)).await {
        Ok(()) => {}
        Err(err) => panic!("run: {}", err.message),
    }
    let request = super::ToolRequest {
        name: "read",
        arguments: &serde_json::json!({}),
    };
    match run_hook(&[Arc::new(Named("one"))], Hook::BeforeTool(&request)).await {
        Ok(()) => {}
        Err(err) => panic!("before tool: {}", err.message),
    }
}
