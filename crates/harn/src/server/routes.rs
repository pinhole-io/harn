use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use futures_util::stream::{self, Stream};
use harn_protocol::v1::{self, ServerInfo, UiCommand};
use harn_protocol::{
    EVENT_STREAM_CONTENT_TYPE, MAX_FRAME_LEN, PROTOBUF_CONTENT_TYPE, decode_message, encode_frame,
    envelope, error_event,
};
use prost::Message;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::log::{
    CommandOutcome, ENCODE_FAILED, EVENT_GAP, EVENT_LAGGED, INVALID_FIELD, LiveEvent,
    SOURCE_SERVER, Subscription,
};
use super::state::AppState;

const ACCEPT_REQUIRED: &str = "accept header is required";
const CONTENT_TYPE_REQUIRED: &str = "content type is required";
const INVALID_AFTER: &str = "invalid after";
const INVALID_PROTOBUF: &str = "invalid protobuf";

/// Build the HTTP router for one booted [`AppState`].
pub(crate) fn router(state: AppState) -> Router {
    let plugin_routes = state
        .plugins
        .iter()
        .fold(Router::<AppState>::new(), |router, plugin| {
            router.merge(plugin.routes())
        });
    Router::<AppState>::new()
        .route("/health", get(health))
        .route("/v1/info", get(info))
        .route("/v1/models", get(models))
        .route("/v1/skills", get(skills))
        .route(
            "/v1/skills/{id}",
            get(skill_view).put(upsert_skill).delete(delete_skill),
        )
        .route("/v1/paths", get(paths))
        .route("/v1/config", get(config_view).put(update_config))
        .route("/v1/config/core", put(update_core_config))
        .route("/v1/config/plugins", put(update_plugin_enabled))
        .route("/v1/events", get(events))
        .route("/v1/command", post(command))
        .route(
            "/v1/conversations",
            delete(clear_conversations)
                .get(conversations)
                .post(create_conversation),
        )
        .route(
            "/v1/conversations/{conversation_id}",
            get(conversation_view).delete(delete_conversation),
        )
        .route(
            "/v1/conversations/{conversation_id}/focus",
            put(focus_conversation),
        )
        .route(
            "/v1/conversations/{conversation_id}/events",
            get(conversation_events),
        )
        .route(
            "/v1/conversations/{conversation_id}/command",
            post(conversation_command),
        )
        .route(
            "/v1/conversations/{conversation_id}/client",
            post(attach_client),
        )
        .merge(plugin_routes)
        .layer(DefaultBodyLimit::max(MAX_FRAME_LEN))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_server_auth,
        ))
        .with_state(state)
}

async fn require_server_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if request.method() == axum::http::Method::GET && (path == "/health" || path == "/healthz") {
        return next.run(request).await;
    }
    if let Some(status) = super::auth::reject_transport(request.headers()) {
        return text(status, "request was rejected");
    }
    if !state.token.authorize(request.headers()) {
        return text(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    next.run(request).await
}

async fn health() -> Response {
    (
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"ok":true}"#,
    )
        .into_response()
}

async fn info(State(state): State<AppState>) -> Response {
    let (session_id, leaf_id) = match state.conversations.bound_session_ids().await {
        Some(ids) => ids,
        None => state.hub.session_ids().await,
    };
    let last_event_seq = state.log.lock().await.last_seq();
    let model = state.conversations.default_model();
    let known = state.context_windows.get(&model);
    let info = super::catalog::model_info(&model, known);
    let body = ServerInfo {
        server_id: state.server_id.clone(),
        version: state.version.to_string(),
        last_event_seq,
        model,
        thinking: state.hub.current_thinking(),
        workspace: crate::prompting::workspace_root().display().to_string(),
        session_id,
        leaf_id,
        sessions_enabled: state.conversations.is_enabled() || state.hub.sessions_enabled().await,
        context_tokens: info.context_tokens,
        reasoning_levels: info.reasoning_levels,
    };
    protobuf(body.encode_to_vec())
}

async fn models(State(state): State<AppState>) -> Response {
    match super::catalog::fetch_model_catalog().await {
        Ok(catalog) => {
            state.context_windows.replace(catalog.windows());
            tracing::info!(
                count = catalog.models.len(),
                windows = catalog.details.len(),
                "model catalog"
            );
            protobuf(
                harn_protocol::v1::ModelList {
                    models: catalog.models,
                    details: catalog.details,
                }
                .encode_to_vec(),
            )
        }
        Err(err) => {
            tracing::warn!(error = %err, "model catalog failed");
            text(StatusCode::BAD_GATEWAY, "model catalog failed")
        }
    }
}

async fn skills() -> Response {
    let loaded = match tokio::task::spawn_blocking(crate::prompting::load_skill_catalog).await {
        Ok(loaded) => loaded,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "skill read failed"),
    };
    let skills = loaded
        .into_iter()
        .map(|entry| harn_protocol::v1::SkillInfo {
            id: entry.skill.id,
            description: entry.skill.description,
            tier: skill_origin_to_proto(entry.origin) as i32,
        })
        .collect();
    protobuf(harn_protocol::v1::SkillList { skills }.encode_to_vec())
}

async fn skill_view(Path(id): Path<String>) -> Response {
    let found = match tokio::task::spawn_blocking(move || crate::prompting::skill_detail(&id)).await
    {
        Ok(found) => found,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "skill read failed"),
    };
    let Some((skill, origin)) = found else {
        return text(StatusCode::NOT_FOUND, "skill not found");
    };
    protobuf(
        harn_protocol::v1::SkillDetail {
            id: skill.id,
            description: skill.description,
            body: skill.body,
            tier: skill_origin_to_proto(origin) as i32,
        }
        .encode_to_vec(),
    )
}

async fn upsert_skill(Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::SkillUpsert>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let Some(tier) = proto_to_skill_tier(request.tier) else {
        return text(StatusCode::BAD_REQUEST, "skill tier is required");
    };
    let description = request.description;
    let skill_body = request.body;
    let saved = match tokio::task::spawn_blocking(move || {
        crate::prompting::upsert_skill(tier, &id, &description, &skill_body)
    })
    .await
    {
        Ok(result) => result,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "skill write failed"),
    };
    match saved {
        Ok(()) => protobuf(
            v1::SkillWriteResult {
                saved: true,
                tier: skill_tier_to_proto(tier) as i32,
            }
            .encode_to_vec(),
        ),
        Err(error) => skill_write_error(error),
    }
}

async fn delete_skill(Path(id): Path<String>, RawQuery(query): RawQuery) -> Response {
    let Some(tier) = parse_skill_tier_query(query.as_deref()) else {
        return text(StatusCode::BAD_REQUEST, "skill tier is required");
    };
    let deleted = match tokio::task::spawn_blocking(move || {
        crate::prompting::delete_skill(tier, &id)
    })
    .await
    {
        Ok(result) => result,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "skill write failed"),
    };
    match deleted {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => skill_write_error(error),
    }
}

fn skill_write_error(error: crate::prompting::SkillWriteError) -> Response {
    let status = match error {
        crate::prompting::SkillWriteError::InvalidId
        | crate::prompting::SkillWriteError::InvalidBody
        | crate::prompting::SkillWriteError::NoWorkspace => StatusCode::BAD_REQUEST,
        crate::prompting::SkillWriteError::TooLarge
        | crate::prompting::SkillWriteError::CapReached => StatusCode::PAYLOAD_TOO_LARGE,
        crate::prompting::SkillWriteError::NotFound => StatusCode::NOT_FOUND,
        crate::prompting::SkillWriteError::Io => StatusCode::INTERNAL_SERVER_ERROR,
    };
    text(status, error.as_str())
}

fn skill_origin_to_proto(origin: crate::prompting::SkillOrigin) -> v1::SkillTier {
    match origin {
        crate::prompting::SkillOrigin::Builtin => v1::SkillTier::Unspecified,
        crate::prompting::SkillOrigin::User => v1::SkillTier::User,
        crate::prompting::SkillOrigin::Project => v1::SkillTier::Project,
    }
}

fn skill_tier_to_proto(tier: crate::prompting::SkillTier) -> v1::SkillTier {
    match tier {
        crate::prompting::SkillTier::User => v1::SkillTier::User,
        crate::prompting::SkillTier::Project => v1::SkillTier::Project,
    }
}

fn proto_to_skill_tier(value: i32) -> Option<crate::prompting::SkillTier> {
    match value {
        value if value == v1::SkillTier::User as i32 => Some(crate::prompting::SkillTier::User),
        value if value == v1::SkillTier::Project as i32 => {
            Some(crate::prompting::SkillTier::Project)
        }
        _ => None,
    }
}

fn parse_skill_tier_query(query: Option<&str>) -> Option<crate::prompting::SkillTier> {
    let query = query?;
    if query.len() > 64 {
        return None;
    }
    let mut seen = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return None;
        };
        if key != "tier" {
            continue;
        }
        if seen.is_some() {
            return None;
        }
        seen = Some(match value {
            "user" => crate::prompting::SkillTier::User,
            "project" => crate::prompting::SkillTier::Project,
            _ => return None,
        });
    }
    seen
}

async fn paths() -> Response {
    let paths = crate::plugins::tools_core::mention_paths().await;
    protobuf(harn_protocol::v1::PathList { paths }.encode_to_vec())
}

async fn config_view(State(state): State<AppState>) -> Response {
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

async fn update_core_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::CoreConfigUpdate>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let Some(store) = &state.config_store else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "config file is unavailable",
        );
    };
    let store = Arc::clone(store);
    let swarm = core_swarm_fields(&request);
    let update = crate::config::CoreFileUpdate {
        skip_approvals: request.skip_approvals,
        shell_host: request.shell_host,
        coordination: request.coordination,
        swarm,
        max_tool_rounds: request.max_tool_rounds.map(u64::from),
        tool_loop_rounds: request.tool_loop_rounds.map(u64::from),
        delegate_client_capabilities: request.delegate_client_capabilities,
    };
    let saved = match tokio::task::spawn_blocking(move || store.save_core(update)).await {
        Ok(result) => result,
        Err(_) => return text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    };
    if let Err(error) = saved {
        return core_write_error(error);
    }
    if request.skip_approvals == Some(true) {
        tracing::warn!(skip_approvals = true, "tool approval setting saved");
    }
    if request.shell_host == Some(true) {
        tracing::warn!(shell_host = true, "host shell setting saved");
    }
    protobuf(
        v1::ConfigUpdateResult {
            saved: true,
            restart_required: true,
        }
        .encode_to_vec(),
    )
}

fn core_config_message(core: &crate::config::CoreSettings) -> v1::CoreConfig {
    v1::CoreConfig {
        skip_approvals: core.skip_approvals,
        shell_host: core.shell_host,
        coordination: Some(core.coordination.clone()),
        max_parallel_agents: Some(core.max_parallel_agents),
        task_retries: Some(core.task_retries),
        task_max_steps: Some(core.task_max_steps),
        task_max_tokens: Some(core.task_max_tokens),
        task_timeout_secs: u32::try_from(core.task_timeout_secs).ok(),
        run_max_steps: Some(core.run_max_steps),
        run_max_tokens: Some(core.run_max_tokens),
        run_timeout_secs: u32::try_from(core.run_timeout_secs).ok(),
        max_tool_rounds: Some(core.max_tool_rounds),
        tool_loop_rounds: Some(core.tool_loop_rounds),
        delegate_client_capabilities: Some(core.delegate_client_capabilities),
    }
}

fn core_write_error(error: crate::ConfigError) -> Response {
    match error {
        crate::ConfigError::TooLarge => {
            text(StatusCode::PAYLOAD_TOO_LARGE, "config file is too large")
        }
        crate::ConfigError::InvalidCoordination
        | crate::ConfigError::InvalidParallelAgents
        | crate::ConfigError::InvalidSwarmLimit
        | crate::ConfigError::InvalidToolRounds
        | crate::ConfigError::InvalidToolLoopRounds => {
            text(StatusCode::BAD_REQUEST, "invalid core setting")
        }
        _ => text(StatusCode::INTERNAL_SERVER_ERROR, "config write failed"),
    }
}

fn core_swarm_fields(request: &v1::CoreConfigUpdate) -> Vec<(crate::config::SwarmLimitField, u64)> {
    use crate::config::SwarmLimitField;
    [
        (
            request.max_parallel_agents.map(u64::from),
            SwarmLimitField::MaxParallel,
        ),
        (
            request.task_retries.map(u64::from),
            SwarmLimitField::TaskRetries,
        ),
        (
            request.task_max_steps.map(u64::from),
            SwarmLimitField::TaskMaxSteps,
        ),
        (
            request.task_max_tokens.map(u64::from),
            SwarmLimitField::TaskMaxTokens,
        ),
        (
            request.task_timeout_secs.map(u64::from),
            SwarmLimitField::TaskTimeout,
        ),
        (
            request.run_max_steps.map(u64::from),
            SwarmLimitField::RunMaxSteps,
        ),
        (
            request.run_max_tokens.map(u64::from),
            SwarmLimitField::RunMaxTokens,
        ),
        (
            request.run_timeout_secs.map(u64::from),
            SwarmLimitField::RunTimeout,
        ),
    ]
    .into_iter()
    .filter_map(|(value, field)| value.map(|value| (field, value)))
    .collect()
}

async fn update_config(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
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

async fn update_plugin_enabled(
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

fn setting_descriptor(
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

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if !header_matches(&headers, header::ACCEPT, EVENT_STREAM_CONTENT_TYPE) {
        tracing::warn!("event stream rejected: accept header is required");
        return text(StatusCode::NOT_ACCEPTABLE, ACCEPT_REQUIRED);
    }
    let Ok(after) = parse_after(query.as_deref()) else {
        tracing::warn!("event stream rejected: invalid after");
        return text(StatusCode::BAD_REQUEST, INVALID_AFTER);
    };
    let Some(permit) = SubscriberPermit::acquire(&state.subscribers) else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "too many streams");
    };
    let subscription = state.log.lock().await.subscribe(after);
    tracing::debug!(
        after,
        replay = subscription.replay.len(),
        gap = subscription.gap,
        "event subscribe"
    );
    let gap = if subscription.gap {
        match error_frame(EVENT_GAP) {
            Ok(frame) => Some(frame),
            Err(()) => return text(StatusCode::INTERNAL_SERVER_ERROR, ENCODE_FAILED),
        }
    } else {
        None
    };
    let body = Body::from_stream(event_stream(
        subscription,
        gap,
        after,
        state.shutdown.clone(),
        String::new(),
        permit,
    ));
    ([(header::CONTENT_TYPE, EVENT_STREAM_CONTENT_TYPE)], body).into_response()
}

async fn command(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        tracing::warn!("command rejected: content type is required");
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let command = match decode_message::<UiCommand>(&body) {
        Ok(command) => command,
        Err(_) => {
            tracing::warn!("command rejected: invalid protobuf");
            return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF);
        }
    };
    let kind = command_kind(&command);
    let requested_model = match command.command.as_ref() {
        Some(v1::ui_command::Command::SetModel(set)) => Some(set.model.clone()),
        _ => None,
    };
    let outcome = if turn_command(&command) {
        if let Some(id) = state.conversations.command_target().await {
            match state.conversations.handle(&id, command).await {
                Ok(outcome) => outcome,
                Err(err) => CommandOutcome::BadRequest(err.message()),
            }
        } else {
            state.hub.handle(command).await
        }
    } else {
        state.log.lock().await.apply(command)
    };
    match outcome {
        CommandOutcome::Ack(ack) => {
            if ack.accepted
                && let Some(model) = requested_model
            {
                state.conversations.remember_model(&model);
            }
            tracing::debug!(command_id = %ack.command_id, "command");
            if ack.accepted {
                tracing::info!(kind, accepted = true, event_seq = ack.event_seq, "command");
            } else {
                tracing::info!(kind, accepted = false, event_seq = ack.event_seq, "command");
            }
            protobuf(ack.encode_to_vec())
        }
        CommandOutcome::BadRequest(reason) => {
            tracing::warn!(reason, "command rejected");
            text(StatusCode::BAD_REQUEST, reason)
        }
    }
}

/// Empty is valid. A NUL or a prompt past the cap is rejected without echoing it.
fn client_prompt(text: &str) -> Result<String, &'static str> {
    const LIMIT: usize = 16 * 1024;
    if text.as_bytes().contains(&0) || text.len() > LIMIT {
        return Err("system prompt is invalid");
    }
    Ok(text.trim().to_string())
}

async fn conversations(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let include_internal = match parse_include_internal(query.as_deref()) {
        Ok(value) => value,
        Err(()) => return text(StatusCode::BAD_REQUEST, "invalid include_internal"),
    };
    match state.conversations.list(include_internal).await {
        Ok(list) => protobuf(list.encode_to_vec()),
        Err(err) => conversation_error(err),
    }
}

async fn create_conversation(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = if body.is_empty() {
        v1::CreateConversation {
            visibility: v1::ConversationVisibility::User as i32,
            ..Default::default()
        }
    } else {
        match decode_message::<v1::CreateConversation>(&body) {
            Ok(request) => request,
            Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
        }
    };
    let visibility = match request.visibility {
        value if value == v1::ConversationVisibility::Internal as i32 => {
            crate::plugins::sessions::ConversationVisibility::Internal
        }
        value if value == v1::ConversationVisibility::User as i32 || value == 0 => {
            crate::plugins::sessions::ConversationVisibility::User
        }
        _ => return text(StatusCode::BAD_REQUEST, "invalid visibility"),
    };
    let workspace = if request.workspace.is_empty() {
        None
    } else {
        let raw = request.workspace.clone();
        match tokio::task::spawn_blocking(move || crate::turns::validate_workspace(&raw)).await {
            Ok(Ok(path)) => Some(path),
            Ok(Err(reason)) => return text(StatusCode::BAD_REQUEST, reason),
            Err(_) => return text(StatusCode::BAD_REQUEST, "invalid workspace"),
        }
    };
    let mcp = match crate::plugins::mcp::parse_servers(&request.mcp_servers) {
        Ok(servers) => servers,
        Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
    };
    let caps = request.client_capabilities.unwrap_or_default();
    let offer = crate::turns::ClientOffer {
        fs_read: caps.fs_read,
        fs_write: caps.fs_write,
        terminal: caps.terminal,
        elicitation: caps.elicitation,
        mcp,
        external_host: request.client_capabilities.is_some(),
        system_prompt: match client_prompt(&request.system_prompt) {
            Ok(text) => text,
            Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
        },
    };
    let runtime = match state
        .conversations
        .create_with_client(
            visibility,
            crate::plugins::sessions::ConversationOrigin::User,
            workspace,
            offer,
        )
        .await
    {
        Ok(runtime) => runtime,
        Err(err) => return conversation_error(err),
    };
    let Some(snapshot) = runtime.snapshot().await else {
        return text(
            StatusCode::INTERNAL_SERVER_ERROR,
            "conversation unavailable",
        );
    };
    protobuf(
        v1::ConversationRef {
            id: snapshot.id,
            visibility: if snapshot.visibility == v1::ConversationVisibility::Internal as i32 {
                v1::ConversationVisibility::Internal as i32
            } else {
                v1::ConversationVisibility::User as i32
            },
            origin: v1::ConversationOrigin::User as i32,
        }
        .encode_to_vec(),
    )
}

async fn attach_client(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let request = match decode_message::<v1::CreateConversation>(&body) {
        Ok(request) => request,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    let mcp = match crate::plugins::mcp::parse_servers(&request.mcp_servers) {
        Ok(servers) => servers,
        Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
    };
    let caps = request.client_capabilities.unwrap_or_default();
    let offer = crate::turns::ClientOffer {
        fs_read: caps.fs_read,
        fs_write: caps.fs_write,
        terminal: caps.terminal,
        elicitation: caps.elicitation,
        mcp,
        external_host: request.client_capabilities.is_some(),
        system_prompt: match client_prompt(&request.system_prompt) {
            Ok(text) => text,
            Err(reason) => return text(StatusCode::BAD_REQUEST, reason),
        },
    };
    match state
        .conversations
        .open_with_client(&conversation_id, offer)
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

async fn clear_conversations(State(state): State<AppState>) -> Response {
    match state.conversations.clear_user().await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

async fn delete_conversation(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.delete(&conversation_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

async fn conversation_view(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.snapshot(&conversation_id).await {
        Ok(snapshot) => protobuf(snapshot.encode_to_vec()),
        Err(err) => conversation_error(err),
    }
}

async fn focus_conversation(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.conversations.focus(&conversation_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => conversation_error(err),
    }
}

async fn conversation_events(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if !header_matches(&headers, header::ACCEPT, EVENT_STREAM_CONTENT_TYPE) {
        return text(StatusCode::NOT_ACCEPTABLE, ACCEPT_REQUIRED);
    }
    let Ok(after) = parse_after(query.as_deref()) else {
        return text(StatusCode::BAD_REQUEST, INVALID_AFTER);
    };
    let Some(permit) = SubscriberPermit::acquire(&state.subscribers) else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "too many streams");
    };
    let subscription = match state.conversations.subscribe(&conversation_id, after).await {
        Ok(subscription) => subscription,
        Err(err) => return conversation_error(err),
    };
    let gap = if subscription.gap {
        match error_frame_for(EVENT_GAP, &conversation_id) {
            Ok(frame) => Some(frame),
            Err(()) => return text(StatusCode::INTERNAL_SERVER_ERROR, ENCODE_FAILED),
        }
    } else {
        None
    };
    let body = Body::from_stream(event_stream(
        subscription,
        gap,
        after,
        state.shutdown.clone(),
        conversation_id,
        permit,
    ));
    ([(header::CONTENT_TYPE, EVENT_STREAM_CONTENT_TYPE)], body).into_response()
}

async fn conversation_command(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !header_matches(&headers, header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, CONTENT_TYPE_REQUIRED);
    }
    let mut command = match decode_message::<UiCommand>(&body) {
        Ok(command) => command,
        Err(_) => return text(StatusCode::BAD_REQUEST, INVALID_PROTOBUF),
    };
    if !crate::turns::valid_conversation_id(&conversation_id) {
        return text(StatusCode::BAD_REQUEST, "invalid conversation id");
    }
    command.conversation_id = conversation_id.clone();
    if let Some(v1::ui_command::Command::Fork(fork)) = &command.command {
        if !crate::server::log::valid_command_id(&command.command_id)
            || !crate::server::log::valid_token(&command.source)
            || (!fork.entry_id.is_empty() && !crate::server::log::valid_token(&fork.entry_id))
        {
            return text(StatusCode::BAD_REQUEST, INVALID_FIELD);
        }
        if fork.entry_id.len() > 128 {
            return text(StatusCode::BAD_REQUEST, "invalid entry id");
        }
        let target = (!fork.entry_id.is_empty()).then_some(fork.entry_id.as_str());
        return match state
            .conversations
            .fork(&conversation_id, target, &command.command_id)
            .await
        {
            Ok(ack) => protobuf(ack.encode_to_vec()),
            Err(err) => conversation_error(err),
        };
    }
    match state.conversations.handle(&conversation_id, command).await {
        Ok(CommandOutcome::Ack(mut ack)) => {
            ack.conversation_id = conversation_id;
            protobuf(ack.encode_to_vec())
        }
        Ok(CommandOutcome::BadRequest(reason)) => text(StatusCode::BAD_REQUEST, reason),
        Err(err) => conversation_error(err),
    }
}

fn conversation_error(error: crate::turns::ConversationManagerError) -> Response {
    let status = match error {
        crate::turns::ConversationManagerError::Disabled => StatusCode::NOT_FOUND,
        crate::turns::ConversationManagerError::NotFound => StatusCode::NOT_FOUND,
        crate::turns::ConversationManagerError::Capacity => StatusCode::SERVICE_UNAVAILABLE,
        crate::turns::ConversationManagerError::Busy => StatusCode::CONFLICT,
        crate::turns::ConversationManagerError::Build => StatusCode::SERVICE_UNAVAILABLE,
        crate::turns::ConversationManagerError::Invalid => StatusCode::BAD_REQUEST,
    };
    text(status, error.message())
}

fn turn_command(command: &UiCommand) -> bool {
    matches!(
        &command.command,
        Some(
            v1::ui_command::Command::Submit(_)
                | v1::ui_command::Command::InvokeSkill(_)
                | v1::ui_command::Command::QueuePrompt(_)
                | v1::ui_command::Command::SteerPrompt(_)
                | v1::ui_command::Command::CancelPending(_)
                | v1::ui_command::Command::Cancel(_)
                | v1::ui_command::Command::SetModel(_)
                | v1::ui_command::Command::SetThinking(_)
                | v1::ui_command::Command::NewSession(_)
                | v1::ui_command::Command::Branch(_)
                | v1::ui_command::Command::Fork(_)
                | v1::ui_command::Command::Compact(_)
                | v1::ui_command::Command::AnswerInput(_)
                | v1::ui_command::Command::SetSessionMode(_)
                | v1::ui_command::Command::ClientResponse(_)
                | v1::ui_command::Command::SubAgentCancel(_)
                | v1::ui_command::Command::SubAgentResume(_)
        )
    )
}

fn command_kind(command: &UiCommand) -> &'static str {
    match &command.command {
        Some(v1::ui_command::Command::Hello(_)) => "hello",
        Some(v1::ui_command::Command::Ping(_)) => "ping",
        Some(v1::ui_command::Command::Send(_)) => "send",
        Some(v1::ui_command::Command::Submit(_)) => "submit",
        Some(v1::ui_command::Command::InvokeSkill(_)) => "invoke_skill",
        Some(v1::ui_command::Command::Cancel(_)) => "cancel",
        Some(v1::ui_command::Command::SetModel(_)) => "set_model",
        Some(v1::ui_command::Command::SetThinking(_)) => "set_thinking",
        Some(v1::ui_command::Command::NewSession(_)) => "new_session",
        Some(v1::ui_command::Command::Branch(_)) => "branch",
        Some(v1::ui_command::Command::Fork(_)) => "fork",
        Some(v1::ui_command::Command::Compact(_)) => "compact",
        Some(v1::ui_command::Command::AnswerInput(_)) => "answer_input",
        Some(v1::ui_command::Command::QueuePrompt(_)) => "queue_prompt",
        Some(v1::ui_command::Command::SteerPrompt(_)) => "steer_prompt",
        Some(v1::ui_command::Command::CancelPending(_)) => "cancel_pending",
        Some(v1::ui_command::Command::SubAgentCancel(_)) => "sub_agent_cancel",
        Some(v1::ui_command::Command::SubAgentResume(_)) => "sub_agent_resume",
        Some(v1::ui_command::Command::SetSessionMode(_)) => "set_session_mode",
        Some(v1::ui_command::Command::ClientResponse(_)) => "client_response",
        None => "unknown",
    }
}

fn event_stream(
    subscription: Subscription,
    gap: Option<Bytes>,
    after: u64,
    shutdown: CancellationToken,
    conversation_id: String,
    permit: SubscriberPermit,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send {
    let state = StreamState {
        gap,
        replay: std::collections::VecDeque::from(subscription.replay),
        rx: subscription.live,
        last_seq: after,
        stop: false,
        shutdown,
        conversation_id,
        permit,
    };
    stream::unfold(state, next_frame)
}

const MAX_EVENT_SUBSCRIBERS: usize = 32;

struct SubscriberPermit {
    counter: Option<Arc<AtomicUsize>>,
}

impl SubscriberPermit {
    fn acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        loop {
            let current = counter.load(Ordering::Acquire);
            if current >= MAX_EVENT_SUBSCRIBERS {
                return None;
            }
            if counter
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(Self {
                    counter: Some(Arc::clone(counter)),
                });
            }
        }
    }
}

impl Drop for SubscriberPermit {
    fn drop(&mut self) {
        if let Some(counter) = &self.counter {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

struct StreamState {
    gap: Option<Bytes>,
    replay: std::collections::VecDeque<LiveEvent>,
    rx: broadcast::Receiver<LiveEvent>,
    last_seq: u64,
    stop: bool,
    shutdown: CancellationToken,
    conversation_id: String,
    permit: SubscriberPermit,
}

async fn next_frame(mut state: StreamState) -> Option<(Result<Bytes, Infallible>, StreamState)> {
    let _permit = &state.permit;
    if state.stop {
        return None;
    }
    if let Some(frame) = state.gap.take() {
        log_frame(&frame);
        return Some((Ok(frame), state));
    }
    if let Some(event) = state.replay.pop_front() {
        state.last_seq = event.seq;
        log_frame(&event.frame);
        return Some((Ok(event.frame), state));
    }
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => return None,
            received = state.rx.recv() => {
                match received {
                    Ok(event) => {
                        if event.seq <= state.last_seq {
                            continue;
                        }
                        state.last_seq = event.seq;
                        log_frame(&event.frame);
                        return Some((Ok(event.frame), state));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        state.stop = true;
                        let frame = match error_frame_for(EVENT_LAGGED, &state.conversation_id) {
                            Ok(frame) => frame,
                            Err(()) => return None,
                        };
                        log_frame(&frame);
                        return Some((Ok(frame), state));
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    }
}

fn log_frame(frame: &Bytes) {
    tracing::debug!(bytes = frame.len(), "event frame");
}

fn error_frame(message: &str) -> Result<Bytes, ()> {
    // Sequence 0 is not stored in the log. It marks a gap or a lagged stream.
    let frame = encode_frame(&envelope(0, SOURCE_SERVER, error_event(message))).map_err(|_| ())?;
    Ok(Bytes::from(frame))
}

fn error_frame_for(message: &str, conversation_id: &str) -> Result<Bytes, ()> {
    let frame = encode_frame(&harn_protocol::conversation_envelope(
        0,
        SOURCE_SERVER,
        conversation_id,
        error_event(message),
    ))
    .map_err(|_| ())?;
    Ok(Bytes::from(frame))
}

fn protobuf(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE)], bytes).into_response()
}

fn text(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message,
    )
        .into_response()
}

fn header_matches(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let Some(value) = headers.get(name) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    value.split(',').any(|part| {
        let mime = match part.split(';').next() {
            Some(mime) => mime.trim(),
            None => "",
        };
        mime.eq_ignore_ascii_case(expected)
    })
}

/// Read `after` from the raw query string.
///
/// Missing `after` means 0. A value that is not a `u64`, or a query longer
/// than 64 bytes, is rejected.
pub(crate) fn parse_after(query: Option<&str>) -> Result<u64, ()> {
    let Some(query) = query else {
        return Ok(0);
    };
    if query.len() > 64 {
        return Err(());
    }
    let mut after = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(());
        };
        if key != "after" {
            continue;
        }
        if after.is_some() {
            return Err(());
        }
        let Ok(parsed) = value.parse::<u64>() else {
            return Err(());
        };
        after = Some(parsed);
    }
    match after {
        Some(value) => Ok(value),
        None => Ok(0),
    }
}

fn parse_include_internal(query: Option<&str>) -> Result<bool, ()> {
    let Some(query) = query else {
        return Ok(false);
    };
    if query.len() > 64 {
        return Err(());
    }
    let mut seen = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(());
        };
        if key != "include_internal" {
            return Err(());
        }
        if seen.is_some() {
            return Err(());
        }
        seen = Some(match value {
            "true" => true,
            "false" => false,
            _ => return Err(()),
        });
    }
    Ok(seen.unwrap_or(false))
}

#[cfg(test)]
mod tests {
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
}
