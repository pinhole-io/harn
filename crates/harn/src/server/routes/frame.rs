use super::descriptor::StreamState;
use super::*;

pub(super) async fn next_frame(
    mut state: StreamState,
) -> Option<(Result<Bytes, Infallible>, StreamState)> {
    let _permit = &state.permit;
    if state.stop {
        return None;
    }
    if let Some(frame) = state.gap.take() {
        tracing::warn!(
            conversation_id = state.conversation_id.as_str(),
            last_seq = state.last_seq,
            "event stream gap"
        );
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
            () = state.shutdown.cancelled() => {
                log_stream_end(&state, "shutdown");
                return None;
            }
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
                        log_stream_end(&state, "lagged");
                        state.stop = true;
                        let frame = match error_frame_for(EVENT_LAGGED, &state.conversation_id) {
                            Ok(frame) => frame,
                            Err(()) => return None,
                        };
                        log_frame(&frame);
                        return Some((Ok(frame), state));
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        log_stream_end(&state, "closed");
                        return None;
                    }
                }
            }
        }
    }
}

fn log_stream_end(state: &StreamState, reason: &'static str) {
    let conversation_id = state.conversation_id.as_str();
    let last_seq = state.last_seq;
    if reason == "lagged" {
        tracing::warn!(conversation_id, last_seq, reason, "event stream ended");
    } else {
        tracing::info!(conversation_id, last_seq, reason, "event stream ended");
    }
}

pub(super) fn log_frame(frame: &Bytes) {
    tracing::debug!(bytes = frame.len(), "event frame");
}

pub(super) fn error_frame(message: &str) -> Result<Bytes, ()> {
    // Sequence 0 is not stored in the log. It marks a gap or a lagged stream.
    let frame = encode_frame(&envelope(0, SOURCE_SERVER, error_event(message))).map_err(|_| ())?;
    Ok(Bytes::from(frame))
}

pub(super) fn error_frame_for(message: &str, conversation_id: &str) -> Result<Bytes, ()> {
    let frame = encode_frame(&harn_protocol::conversation_envelope(
        0,
        SOURCE_SERVER,
        conversation_id,
        error_event(message),
    ))
    .map_err(|_| ())?;
    Ok(Bytes::from(frame))
}

pub(super) fn protobuf(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, PROTOBUF_CONTENT_TYPE)], bytes).into_response()
}

pub(super) fn text(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message,
    )
        .into_response()
}

pub(super) fn header_matches(
    headers: &HeaderMap,
    name: header::HeaderName,
    expected: &str,
) -> bool {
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

pub(super) fn parse_include_internal(query: Option<&str>) -> Result<bool, ()> {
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
