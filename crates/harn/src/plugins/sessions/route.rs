use axum::response::{IntoResponse, Response};
use harn_protocol::PROTOBUF_CONTENT_TYPE;
use prost::Message;

use crate::turns::SessionHandle;

pub(super) async fn session_view(session: SessionHandle) -> Response {
    let guard = match session.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    (
        [(axum::http::header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE)],
        guard.snapshot().encode_to_vec(),
    )
        .into_response()
}
