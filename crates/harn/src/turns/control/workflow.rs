//! Workflow types live in `jig`. Plugin collection stays here.

#[cfg(test)]
pub(crate) use jig::control::CHAT_ID;
pub(crate) use jig::control::{WorkflowRegistry, WorkflowSpec};

/// Collect workflows from plugins. Always includes built-in `chat`.
pub(crate) fn registry_from_plugins(
    plugins: &[std::sync::Arc<dyn crate::turns::TurnPlugin>],
    tool_loop_rounds: u32,
) -> Result<WorkflowRegistry, &'static str> {
    let mut registry = WorkflowRegistry::with_chat(tool_loop_rounds);
    for plugin in plugins {
        for mut spec in plugin.workflows() {
            if !spec.id.contains('/') {
                spec.id = format!("{}/{}", plugin.id(), spec.id);
            }
            if !spec.id.starts_with(&format!("{}/", plugin.id())) {
                return Err("invalid workflow id");
            }
            registry.register(spec)?;
        }
    }
    Ok(registry)
}
