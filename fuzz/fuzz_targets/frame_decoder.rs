#![no_main]

use fuzzkit::{ChunkedInput, assert_chunked_matches_whole};
use harn_protocol::{FrameDecoder, decode_message, v1::AgentEventEnvelope};
use libfuzzer_sys::fuzz_target;

/// Payloads before the first frame error, whether an error occurred, and whether
/// the stream finished on a frame boundary.
fn collect(chunks: &[&[u8]]) -> (Vec<Vec<u8>>, bool, bool) {
    let mut decoder = FrameDecoder::new();
    let mut payloads = Vec::new();
    for chunk in chunks {
        match decoder.push(chunk) {
            Ok(frames) => payloads.extend(frames),
            Err(_) => {
                let _ = decoder.finish();
                return (payloads, true, false);
            }
        }
    }
    match decoder.finish() {
        Ok(()) => (payloads, false, true),
        Err(_) => (payloads, true, false),
    }
}

fuzz_target!(|data: &[u8]| {
    let Some(input) = ChunkedInput::split(data) else {
        return;
    };

    assert_chunked_matches_whole(input.stream(), input.size(), collect);

    let (payloads, failed, _) = collect(&[input.stream()]);
    if failed {
        return;
    }
    for payload in payloads {
        let _ = decode_message::<AgentEventEnvelope>(&payload);
    }
});
