use std::sync::Arc;

use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde_json::json;

use super::coordinator::DispatcherCoordinator;
use super::job::{DispatchError, DispatchRequest, JobView};
use crate::turns::PluginRouter;

pub(super) fn router(coordinator: Arc<DispatcherCoordinator>) -> PluginRouter {
    let dispatch = Arc::clone(&coordinator);
    let list = Arc::clone(&coordinator);
    let pause = Arc::clone(&coordinator);
    let resume = Arc::clone(&coordinator);
    PluginRouter::new()
        .route(
            "/v1/dispatch",
            post(move |Json(request): Json<DispatchRequest>| {
                let coordinator = Arc::clone(&dispatch);
                async move {
                    match coordinator.dispatch(request).await {
                        Ok(view) => (StatusCode::ACCEPTED, Json(view)).into_response(),
                        Err(error) => error_response(error),
                    }
                }
            }),
        )
        .route(
            "/v1/schedules",
            get(move || {
                let coordinator = Arc::clone(&list);
                async move {
                    match coordinator.list().await {
                        Ok(schedules) => Json(json!({"schedules": schedules})).into_response(),
                        Err(error) => error_response(error),
                    }
                }
            }),
        )
        .route(
            "/v1/schedules/{id}/pause",
            post(move |Path(id): Path<String>| {
                let coordinator = Arc::clone(&pause);
                async move { job_response(coordinator.pause(&id).await) }
            }),
        )
        .route(
            "/v1/schedules/{id}/resume",
            post(move |Path(id): Path<String>| {
                let coordinator = Arc::clone(&resume);
                async move { job_response(coordinator.resume(&id).await) }
            }),
        )
        .route(
            "/v1/schedules/{id}",
            delete(move |Path(id): Path<String>| {
                let coordinator = Arc::clone(&coordinator);
                async move { job_response(coordinator.cancel(&id).await) }
            }),
        )
}

fn job_response(result: Result<JobView, DispatchError>) -> Response {
    match result {
        Ok(view) => Json(view).into_response(),
        Err(error) => error_response(error),
    }
}

fn error_response(error: DispatchError) -> Response {
    let status = match error {
        DispatchError::InvalidId
        | DispatchError::InvalidName
        | DispatchError::InvalidPrompt
        | DispatchError::InvalidSchedule
        | DispatchError::PastWake
        | DispatchError::InvalidTimezone
        | DispatchError::InvalidRRule
        | DispatchError::UnboundedRRule
        | DispatchError::UnboundedInterval
        | DispatchError::RecurrenceTooFrequent => StatusCode::BAD_REQUEST,
        DispatchError::Conflict | DispatchError::InvalidState => StatusCode::CONFLICT,
        DispatchError::NotFound => StatusCode::NOT_FOUND,
        DispatchError::Capacity => StatusCode::TOO_MANY_REQUESTS,
        DispatchError::Store | DispatchError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    (status, Json(json!({"error": error.message()}))).into_response()
}
