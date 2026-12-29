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
    pending_error: Option<ProtocolError>,
}

impl FrameDecoder {
    /// Create an empty decoder.
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            failed: false,
            pending_error: None,
        }
    }

    /// Reject a stream that ended inside a frame.
    pub fn finish(&mut self) -> Result<(), ProtocolError> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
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
    /// Frames completed before the error are returned first. The next call
    /// reports the error.
    pub fn push(&mut self, mut chunk: &[u8]) -> Result<Vec<Vec<u8>>, ProtocolError> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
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
                return self.fail_after(frames, ProtocolError::FrameTooLarge);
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

    fn fail_after(
        &mut self,
        frames: Vec<Vec<u8>>,
        err: ProtocolError,
    ) -> Result<Vec<Vec<u8>>, ProtocolError> {
        self.fail();
        if frames.is_empty() {
            Err(err)
        } else {
            self.pending_error = Some(err);
            Ok(frames)
        }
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
    use super::{
        FrameDecoder, LEN_PREFIX, MAX_FRAME_LEN, ProtocolError, decode_message, encode_frame,
    };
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
    fn frames_before_an_oversize_length_are_kept() {
        let mut stream = match encode_frame(&ServerInfo::default()) {
            Ok(frame) => frame,
            Err(err) => panic!("encode failed: {err}"),
        };
        stream.extend_from_slice(&(MAX_FRAME_LEN as u32 + 1).to_le_bytes());
        let mut whole = FrameDecoder::new();
        let whole_payloads = match whole.push(&stream) {
            Ok(payloads) => payloads,
            Err(err) => panic!("whole push dropped a complete frame: {err}"),
        };
        assert_eq!(whole_payloads.len(), 1);
        let err = match whole.push(&[]) {
            Ok(_) => panic!("oversize frame was accepted"),
            Err(err) => err,
        };
        assert!(matches!(err, ProtocolError::FrameTooLarge));

        let mut split = FrameDecoder::new();
        let mut split_payloads = Vec::new();
        for chunk in stream.chunks(1) {
            match split.push(chunk) {
                Ok(payloads) => split_payloads.extend(payloads),
                Err(ProtocolError::FrameTooLarge) => break,
                Err(err) => panic!("split push failed: {err}"),
            }
        }
        assert_eq!(split_payloads, whole_payloads);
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

    fn info_with_encoded_len(target: usize) -> ServerInfo {
        let mut info = ServerInfo::default();
        let mut len = 0usize;
        while info.encoded_len() < target {
            info.server_id.push('x');
            len += 1;
            if len > target {
                panic!("encoded length did not reach {target}");
            }
        }
        while info.encoded_len() > target {
            if info.server_id.pop().is_none() {
                panic!("encoded length passed {target}");
            }
        }
        if info.encoded_len() != target {
            // A length varint can skip one size. Fill the gap with `model`.
            info.model.push('m');
            while info.encoded_len() > target {
                if info.server_id.pop().is_none() {
                    panic!("encoded length passed {target}");
                }
            }
        }
        assert_eq!(info.encoded_len(), target);
        info
    }

    #[test]
    fn max_frame_len_is_one_mebibyte() {
        assert_eq!(MAX_FRAME_LEN, 1024 * 1024);
    }

    #[test]
    fn a_max_size_frame_is_accepted() {
        let info = info_with_encoded_len(MAX_FRAME_LEN);
        let frame = match encode_frame(&info) {
            Ok(frame) => frame,
            Err(err) => panic!("max-size encode failed: {err}"),
        };
        assert_eq!(frame.len(), LEN_PREFIX + MAX_FRAME_LEN);
        let mut decoder = FrameDecoder::new();
        let payloads = match decoder.push(&frame) {
            Ok(payloads) => payloads,
            Err(err) => panic!("max-size decode failed: {err}"),
        };
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].len(), MAX_FRAME_LEN);
        match decoder.finish() {
            Ok(()) => {}
            Err(err) => panic!("finish failed: {err}"),
        }
        let decoded = match decode_message::<ServerInfo>(&payloads[0]) {
            Ok(decoded) => decoded,
            Err(err) => panic!("protobuf failed: {err}"),
        };
        assert_eq!(decoded, info);
    }

    #[test]
    fn encode_and_decode_reject_an_oversize_payload() {
        let info = info_with_encoded_len(MAX_FRAME_LEN + 1);
        let err = match encode_frame(&info) {
            Ok(_) => panic!("oversize encode was accepted"),
            Err(err) => err,
        };
        assert!(matches!(err, ProtocolError::FrameTooLarge));
        let payload = vec![0u8; MAX_FRAME_LEN + 1];
        let err = match decode_message::<ServerInfo>(&payload) {
            Ok(_) => panic!("oversize decode was accepted"),
            Err(err) => err,
        };
        assert!(matches!(err, ProtocolError::FrameTooLarge));
        let max_payload = vec![0u8; MAX_FRAME_LEN];
        match decode_message::<ServerInfo>(&max_payload) {
            Err(ProtocolError::FrameTooLarge) => panic!("max-size payload was rejected"),
            Ok(_) | Err(_) => {}
        }
    }

    fn split_at_points(bytes: &[u8], mut points: Vec<usize>) -> Vec<&[u8]> {
        points.retain(|point| *point <= bytes.len());
        points.sort_unstable();
        points.dedup();
        let mut chunks = Vec::new();
        let mut start = 0;
        for point in points {
            chunks.push(&bytes[start..point]);
            start = point;
        }
        chunks.push(&bytes[start..]);
        chunks
    }

    fn decode_chunks(chunks: &[&[u8]]) -> Result<(Vec<Vec<u8>>, bool), ProtocolError> {
        let mut decoder = FrameDecoder::new();
        let mut payloads = Vec::new();
        for chunk in chunks {
            payloads.extend(decoder.push(chunk)?);
        }
        let finished = decoder.finish().is_ok();
        Ok((payloads, finished))
    }

    proptest::proptest! {
        #[test]
        fn chunk_split_does_not_change_payloads(
            bodies in proptest::collection::vec(proptest::collection::vec(proptest::prelude::any::<u8>(), 0..48), 0..6),
            points in proptest::collection::vec(0usize..400, 0..12),
        ) {
            let mut stream = Vec::new();
            for body in &bodies {
                let len = u32::try_from(body.len()).unwrap_or_else(|_| panic!("body length"));
                stream.extend_from_slice(&len.to_le_bytes());
                stream.extend_from_slice(body);
            }
            let whole = decode_chunks(&[stream.as_slice()]).unwrap_or_else(|err| panic!("whole: {err}"));
            let split = decode_chunks(&split_at_points(&stream, points))
                .unwrap_or_else(|err| panic!("split: {err}"));
            proptest::prop_assert_eq!(&whole, &split);
            proptest::prop_assert_eq!(whole.0, bodies);
            proptest::prop_assert!(whole.1);
        }

        #[test]
        fn encode_and_decode_round_trip(
            server_id in "[a-z0-9]{0,16}",
            version in "[0-9.]{0,8}",
            last_event_seq in proptest::prelude::any::<u64>(),
        ) {
            let info = ServerInfo {
                server_id,
                version,
                last_event_seq,
                ..ServerInfo::default()
            };
            let frame = encode_frame(&info).unwrap_or_else(|err| panic!("encode: {err}"));
            let mut decoder = FrameDecoder::new();
            let payloads = decoder.push(&frame).unwrap_or_else(|err| panic!("push: {err}"));
            proptest::prop_assert_eq!(payloads.len(), 1);
            decoder.finish().unwrap_or_else(|err| panic!("finish: {err}"));
            let decoded = super::decode_message::<ServerInfo>(&payloads[0])
                .unwrap_or_else(|err| panic!("decode: {err}"));
            proptest::prop_assert_eq!(decoded, info);
        }

        #[test]
        fn oversize_length_fails_and_poisons(
            extra in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..16),
        ) {
            let mut frame = (MAX_FRAME_LEN as u32 + 1).to_le_bytes().to_vec();
            frame.extend_from_slice(&extra);
            let mut decoder = FrameDecoder::new();
            let err = match decoder.push(&frame) {
                Ok(_) => panic!("oversize frame was accepted"),
                Err(err) => err,
            };
            proptest::prop_assert!(matches!(err, ProtocolError::FrameTooLarge));
            let again = decoder.push(&[]);
            proptest::prop_assert!(matches!(again, Err(ProtocolError::InvalidFrame)));
            proptest::prop_assert!(decoder.finish().is_err());
        }

        #[test]
        fn finish_fails_inside_a_frame(
            body in proptest::collection::vec(proptest::prelude::any::<u8>(), 1..32),
            cut in 1usize..36,
        ) {
            let len = u32::try_from(body.len()).unwrap_or_else(|_| panic!("body length"));
            let mut frame = len.to_le_bytes().to_vec();
            frame.extend_from_slice(&body);
            let cut = cut.min(frame.len().saturating_sub(1)).max(1);
            let mut decoder = FrameDecoder::new();
            let payloads = decoder
                .push(&frame[..cut])
                .unwrap_or_else(|err| panic!("push: {err}"));
            proptest::prop_assert!(payloads.is_empty());
            proptest::prop_assert!(decoder.finish().is_err());
        }
    }
}
