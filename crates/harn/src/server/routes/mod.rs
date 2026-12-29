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

mod conversation;
mod core_event;
mod descriptor;
mod frame;

use conversation::{
    attach_client, clear_conversations, conversation_command, conversation_events,
    conversation_view, conversations, create_conversation, delete_conversation, focus_conversation,
};
use core_event::{command, events, update_core_config};
#[cfg(test)]
use descriptor::{StreamState, setting_descriptor};
use descriptor::{config_view, update_config, update_plugin_enabled};
#[cfg(test)]
use frame::next_frame;
pub(crate) use frame::parse_after;
use frame::{header_matches, protobuf, text};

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
        let (key, value) = pair.split_once('=')?;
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

struct SubscriberPermit {
    counter: Option<Arc<AtomicUsize>>,
}

#[cfg(test)]
mod tests;
