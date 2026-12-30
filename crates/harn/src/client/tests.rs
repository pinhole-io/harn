use super::{
    EventStream, IDLE_EVENT_STREAM_TIMEOUT, format_ack, format_envelope, format_info, one_line,
    parse_meta,
};
use std::time::Duration;

use harn_protocol::v1::{CommandAck, ServerInfo};
use harn_protocol::{FrameDecoder, encode_frame, envelope, error_event};

#[test]
fn idle_event_stream_timeout_covers_a_full_run() {
    assert_eq!(
        IDLE_EVENT_STREAM_TIMEOUT,
        Duration::from_secs(crate::config::DEFAULT_RUN_TIMEOUT_SECS)
    );
    assert!(IDLE_EVENT_STREAM_TIMEOUT > Duration::from_secs(60));
}

fn event_frame() -> prost::bytes::Bytes {
    let event = envelope(1, "server", error_event("ready"));
    let frame = match encode_frame(&event) {
        Ok(frame) => frame,
        Err(err) => panic!("frame: {err}"),
    };
    prost::bytes::Bytes::from(frame)
}

fn stream_from(
    stream: impl futures_util::Stream<Item = Result<prost::bytes::Bytes, reqwest::Error>>
    + Send
    + 'static,
    idle_timeout: Duration,
) -> EventStream {
    EventStream {
        stream: Box::pin(stream),
        decoder: FrameDecoder::new(),
        idle_timeout,
    }
}

#[tokio::test]
async fn next_batch_returns_an_event_after_silence() {
    let frame = event_frame();
    let stream = futures_util::stream::once(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(frame)
    });
    let mut live = stream_from(stream, Duration::from_secs(1));
    let batch = match live.next_batch().await {
        Ok(batch) => batch,
        Err(err) => panic!("batch: {err}"),
    };
    let events = match batch {
        Some(events) => events,
        None => panic!("events"),
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_seq, 1);
}

#[tokio::test]
async fn next_batch_times_out_when_the_stream_stays_silent() {
    let stream = futures_util::stream::pending();
    let mut live = stream_from(stream, Duration::from_millis(40));
    let err = match live.next_batch().await {
        Ok(_) => panic!("timeout"),
        Err(err) => err,
    };
    assert!(matches!(err, super::ClientError::Timeout(message) if message == "idle event stream"));
}

#[tokio::test]
async fn next_batch_reports_a_body_cut_mid_chunk() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|err| panic!("bind: {err}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|err| panic!("addr: {err}"));
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener
            .accept()
            .await
            .unwrap_or_else(|err| panic!("accept: {err}"));
        let mut request = [0u8; 1024];
        let _ = socket.read(&mut request).await;
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n10\r\nabc")
            .await;
    });
    let mut live = EventStream::open(&format!("http://{addr}"), 0)
        .await
        .unwrap_or_else(|err| panic!("open: {err}"));
    let err = match live.next_batch().await {
        Ok(_) => panic!("cut body was accepted"),
        Err(err) => err,
    };
    assert!(
        matches!(&err, super::ClientError::Connection(message) if message.contains("error decoding response body")),
        "{err}"
    );
    let _ = server.await;
}

#[test]
fn display_lines_have_no_newline() {
    let info = format_info(&ServerInfo {
        server_id: "srv".to_string(),
        version: "0.1.0".to_string(),
        last_event_seq: 1,
        model: String::new(),
        thinking: String::new(),
        workspace: String::new(),
        session_id: "s1".to_string(),
        leaf_id: String::new(),
        sessions_enabled: true,
        context_tokens: 0,
        reasoning_levels: Vec::new(),
    });
    assert_eq!(
        info,
        "server_id=srv version=0.1.0 last_event_seq=1 sessions_enabled=true session_id=s1 leaf_id="
    );

    let ack = format_ack(&CommandAck {
        command_id: "c1".to_string(),
        accepted: false,
        event_seq: 1,
        error: "unknown command".to_string(),
        conversation_id: String::new(),
        code: 0,
    });
    assert_eq!(
        ack,
        "command_id=c1 accepted=false event_seq=1 error=unknown command"
    );

    let event = format_envelope(&envelope(4, "server", error_event("bad\nline")));
    assert_eq!(event, "seq=4 source=server error message=bad line");
    assert!(!event.contains('\n'));
    assert_eq!(one_line("a\r\nb"), "a  b");
}

#[test]
fn parse_meta_keeps_pairs_and_rejects_a_bad_item() {
    let pairs = vec!["topic=build".to_string(), "empty=".to_string()];
    let meta = match parse_meta(&pairs) {
        Ok(meta) => meta,
        Err(err) => panic!("meta: {err}"),
    };
    assert_eq!(
        meta,
        vec![
            ("topic".to_string(), "build".to_string()),
            ("empty".to_string(), String::new())
        ]
    );
    let broken = vec!["topic".to_string()];
    assert!(parse_meta(&broken).is_err());
    let duplicate = vec!["topic=a".to_string(), "topic=b".to_string()];
    assert!(parse_meta(&duplicate).is_err());
}
