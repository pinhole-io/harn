use prost::Message;

/// Largest protobuf payload inside one event frame.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

/// Bytes in front of each event payload. The value is a little-endian length.
const LEN_PREFIX: usize = 4;

/// Reads length-prefixed frames from arbitrary chunks.
///
/// A frame is 4 little-endian bytes plus the protobuf payload.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    failed: bool,
}

impl FrameDecoder {
    /// Create an empty decoder.
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            failed: false,
        }
    }

    /// Reject a stream that ended inside a frame.
    pub fn finish(&mut self) -> Result<(), ProtocolError> {
        if self.failed || !self.buf.is_empty() {
            self.failed = true;
            return Err(ProtocolError::InvalidFrame);
        }
        Ok(())
    }

    /// Append `chunk` and return every complete payload.
    ///
    /// The returned payloads do not include the length prefix.
    /// A frame error poisons the decoder. Later calls keep failing.
    pub fn push(&mut self, mut chunk: &[u8]) -> Result<Vec<Vec<u8>>, ProtocolError> {
        if self.failed {
            return Err(ProtocolError::InvalidFrame);
        }
        let mut frames = Vec::new();
        while !chunk.is_empty() || self.buf.len() >= LEN_PREFIX {
            if self.buf.len() < LEN_PREFIX {
                let need = LEN_PREFIX - self.buf.len();
                let take = need.min(chunk.len());
                self.buf.extend_from_slice(&chunk[..take]);
                chunk = &chunk[take..];
                if self.buf.len() < LEN_PREFIX {
                    break;
                }
            }
            let len = prefix_len(&self.buf)?;
            if len > MAX_FRAME_LEN {
                self.fail();
                return Err(ProtocolError::FrameTooLarge);
            }
            let frame_len = LEN_PREFIX + len;
            if self.buf.len() < frame_len {
                let need = frame_len - self.buf.len();
                let take = need.min(chunk.len());
                self.buf.extend_from_slice(&chunk[..take]);
                chunk = &chunk[take..];
                if self.buf.len() < frame_len {
                    break;
                }
            }
            let payload = self.buf[LEN_PREFIX..frame_len].to_vec();
            self.buf.drain(..frame_len);
            if self.buf.is_empty() && self.buf.capacity() > 64 * 1024 {
                self.buf.shrink_to(4096);
            }
            frames.push(payload);
        }
        Ok(frames)
    }

    fn fail(&mut self) {
        self.failed = true;
        self.buf.clear();
    }
}

/// Encode `message` as one length-prefixed frame.
pub fn encode_frame(message: &impl Message) -> Result<Vec<u8>, ProtocolError> {
    if message.encoded_len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge);
    }
    let payload = message.encode_to_vec();
    if payload.len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge);
    }
    let len = u32::try_from(payload.len()).map_err(|_| ProtocolError::FrameTooLarge)?;
    let mut frame = Vec::with_capacity(LEN_PREFIX + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decode one protobuf message from a frame payload.
pub fn decode_message<M: Message + Default>(bytes: &[u8]) -> Result<M, ProtocolError> {
    if bytes.len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge);
    }
    M::decode(bytes).map_err(ProtocolError::Decode)
}

fn prefix_len(buf: &[u8]) -> Result<usize, ProtocolError> {
    let mut len_bytes = [0u8; LEN_PREFIX];
    let Some(prefix) = buf.get(..LEN_PREFIX) else {
        return Err(ProtocolError::InvalidFrame);
    };
    len_bytes.copy_from_slice(prefix);
    Ok(u32::from_le_bytes(len_bytes) as usize)
}

/// Frame codec failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// The declared payload is larger than [`MAX_FRAME_LEN`].
    #[error("frame too large")]
    FrameTooLarge,
    /// The length prefix is incomplete or the buffer is unusable.
    #[error("invalid frame")]
    InvalidFrame,
    /// Prost could not decode the payload.
    #[error("invalid protobuf")]
    Decode(#[source] prost::DecodeError),
}

#[cfg(test)]
mod tests {
    use super::{FrameDecoder, MAX_FRAME_LEN, ProtocolError, encode_frame};
    use crate::v1::ServerInfo;
    use prost::Message;

    fn sample() -> ServerInfo {
        ServerInfo {
            server_id: "srv".to_string(),
            version: "0.1.0".to_string(),
            last_event_seq: 7,
            model: "openai:gpt-6-luna".to_string(),
            thinking: "none".to_string(),
            workspace: String::new(),
            session_id: String::new(),
            leaf_id: String::new(),
            sessions_enabled: false,
            context_tokens: 128_000,
            reasoning_levels: vec![
                "none".into(),
                "minimal".into(),
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
            ],
        }
    }

    #[test]
    fn round_trip_one_frame() {
        let frame = match encode_frame(&sample()) {
            Ok(frame) => frame,
            Err(err) => panic!("encode failed: {err}"),
        };
        let mut decoder = FrameDecoder::new();
        let payloads = match decoder.push(&frame) {
            Ok(payloads) => payloads,
            Err(err) => panic!("decode failed: {err}"),
        };
        assert_eq!(payloads.len(), 1);
        let info = match ServerInfo::decode(payloads[0].as_slice()) {
            Ok(info) => info,
            Err(err) => panic!("protobuf failed: {err}"),
        };
        assert_eq!(info.server_id, "srv");
        assert_eq!(info.version, "0.1.0");
        assert_eq!(info.last_event_seq, 7);
    }

    #[test]
    fn split_frame_assembles() {
        let frame = match encode_frame(&sample()) {
            Ok(frame) => frame,
            Err(err) => panic!("encode failed: {err}"),
        };
        let mut decoder = FrameDecoder::new();
        let first = match decoder.push(&frame[..3]) {
            Ok(frames) => frames,
            Err(err) => panic!("first push failed: {err}"),
        };
        assert!(first.is_empty());
        let second = match decoder.push(&frame[3..]) {
            Ok(frames) => frames,
            Err(err) => panic!("second push failed: {err}"),
        };
        assert_eq!(second.len(), 1);
        assert_eq!(second[0], frame[4..]);
    }

    #[test]
    fn two_frames_in_one_chunk() {
        let frame = match encode_frame(&sample()) {
            Ok(frame) => frame,
            Err(err) => panic!("encode failed: {err}"),
        };
        let mut chunk = frame.clone();
        chunk.extend_from_slice(&frame);
        let mut decoder = FrameDecoder::new();
        let payloads = match decoder.push(&chunk) {
            Ok(payloads) => payloads,
            Err(err) => panic!("decode failed: {err}"),
        };
        assert_eq!(payloads.len(), 2);
    }

    #[test]
    fn oversize_length_is_rejected() {
        let mut frame = (MAX_FRAME_LEN as u32 + 1).to_le_bytes().to_vec();
        frame.extend_from_slice(&[0u8; 8]);
        let mut decoder = FrameDecoder::new();
        let err = match decoder.push(&frame) {
            Ok(_) => panic!("oversize frame was accepted"),
            Err(err) => err,
        };
        assert!(matches!(err, ProtocolError::FrameTooLarge));
    }

    #[test]
    fn empty_payload_round_trips() {
        let info = ServerInfo::default();
        let frame = match encode_frame(&info) {
            Ok(frame) => frame,
            Err(err) => panic!("encode failed: {err}"),
        };
        assert_eq!(&frame[..4], &0u32.to_le_bytes());
        let mut decoder = FrameDecoder::new();
        let payloads = match decoder.push(&frame) {
            Ok(payloads) => payloads,
            Err(err) => panic!("decode failed: {err}"),
        };
        assert_eq!(payloads, vec![Vec::<u8>::new()]);
    }
}
