use super::limits::DELTA_CHARS;
use super::plugin::ToolPoint;

pub(crate) enum StreamPiece {
    /// Visible reply text.
    Text(String),
    /// Model reasoning. This is not part of the reply.
    Reasoning(String),
    /// A tool call, result, or block. `drive` stores this after the text ahead of it.
    Tool(ToolPiece),
    /// A question waiting for an attached client.
    Input(InputPiece),
    /// A filesystem or terminal request waiting for the attached editor.
    Client(ClientPiece),
}

/// One tool notice waiting on the turn lane.
#[derive(Clone)]
pub(crate) struct ToolPiece {
    /// Tool name.
    pub(crate) name: String,
    /// Call, result, or blocked.
    pub(crate) point: ToolPoint,
    /// `true` when `point` is a successful result.
    pub(crate) ok: bool,
    /// Short reason when the call is blocked or the result is not ok.
    pub(crate) error: String,
    /// JSON arguments the model passed.
    pub(crate) arguments: String,
    /// One id for the call, the result, and a block of the same invocation.
    pub(crate) call_id: String,
    /// Tool return value. Empty on a call or a block.
    pub(crate) result: String,
}

/// One editor filesystem or terminal request waiting on the turn lane.
pub(crate) struct ClientPiece {
    /// Typed request sent to the attached editor.
    pub(crate) request: harn_protocol::v1::ClientRequest,
}

/// One user-input request waiting on the turn lane.
pub(crate) struct InputPiece {
    /// Typed request sent to the attached client.
    pub(crate) request: harn_protocol::v1::InputRequest,
}

/// Ordered pieces for one turn. The turn loop is the only publisher.
pub(crate) struct PieceLane {
    pieces: std::sync::Mutex<Vec<StreamPiece>>,
    notify: tokio::sync::Notify,
}

impl PieceLane {
    pub(crate) fn new() -> Self {
        Self {
            pieces: std::sync::Mutex::new(Vec::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Append `piece` and wake the turn loop.
    pub(crate) fn push(&self, piece: StreamPiece) {
        match self.pieces.lock() {
            Ok(mut guard) => guard.push(piece),
            Err(poisoned) => poisoned.into_inner().push(piece),
        }
        self.notify.notify_one();
    }

    /// Take every piece pushed since the last take.
    pub(crate) fn take(&self) -> Vec<StreamPiece> {
        match self.pieces.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        }
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

#[derive(Default)]
pub(super) struct DeltaBuf {
    pub(super) pending: String,
}

impl DeltaBuf {
    pub(super) fn push(&mut self, chunk: &str) -> Vec<String> {
        self.pending.push_str(chunk);
        let mut chars = 0usize;
        let mut end = 0usize;
        for (idx, ch) in self.pending.char_indices() {
            chars += 1;
            if chars.is_multiple_of(DELTA_CHARS) {
                end = idx + ch.len_utf8();
            }
        }
        if end == 0 {
            return Vec::new();
        }
        let taken = self.pending.drain(..end).collect::<String>();
        let mut out = Vec::new();
        let mut start = 0usize;
        let mut seen = 0usize;
        for (idx, _) in taken.char_indices() {
            if seen == DELTA_CHARS {
                out.push(taken[start..idx].to_string());
                start = idx;
                seen = 0;
            }
            seen += 1;
        }
        if seen == DELTA_CHARS {
            out.push(taken[start..].to_string());
        }
        out
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn flush(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_keeps_a_chunk_past_the_old_reply_limit() {
        let mut buf = DeltaBuf::default();
        let chunk = "a".repeat(64 * 1024 + 8);
        let pieces = buf.push(&chunk);
        let kept = pieces.iter().map(String::len).sum::<usize>() + buf.pending.len();
        assert_eq!(kept, chunk.len());
    }
}
