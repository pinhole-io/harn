use harn_protocol::v1::{AgentEventEnvelope, UiCommand};
use harn_protocol::{FrameDecoder, decode_message, hello_command, ping_command, send_command};

use super::{CommandOutcome, EventLog, INVALID_FIELD, UNKNOWN_COMMAND};

fn ack_of(log: &mut EventLog, command: UiCommand) -> harn_protocol::v1::CommandAck {
    match log.apply(command) {
        CommandOutcome::Ack(ack) => ack,
        CommandOutcome::BadRequest(reason) => panic!("unexpected reject: {reason}"),
    }
}

#[test]
fn send_appends_one_named_event() {
    let mut log = EventLog::with_capacity(8, 8);
    let _ = match log.record_ready("srv", "0.1.0") {
        Ok(seq) => seq,
        Err(()) => panic!("ready"),
    };
    let ack = ack_of(&mut log, send_command("c1", "note", "cli", &[]));
    assert!(ack.accepted);
    assert_eq!(ack.event_seq, 2);
    assert_eq!(frame_source(&log, 1), super::SOURCE_SERVER);
    assert_eq!(frame_source(&log, 2), "cli");
    let again = ack_of(&mut log, send_command("c1", "note", "cli", &[]));
    assert_eq!(ack, again);
    assert_eq!(log.last_seq(), 2);
    let rejected = ack_of(&mut log, send_command("c2", "bad name", "cli", &[]));
    assert!(!rejected.accepted);
    assert_eq!(rejected.error, INVALID_FIELD);
    assert_eq!(log.last_seq(), 2);
    let bad_source = ack_of(&mut log, send_command("c3", "note", "bad source", &[]));
    assert!(!bad_source.accepted);
    assert_eq!(bad_source.error, INVALID_FIELD);
    assert_eq!(log.last_seq(), 2);
    let tagged = ack_of(
        &mut log,
        send_command("c4", "note", "cli", &[("topic", "build")]),
    );
    assert!(tagged.accepted);
    assert_eq!(
        frame_meta(&log, tagged.event_seq)
            .get("topic")
            .map(String::as_str),
        Some("build")
    );
    let bad_meta = ack_of(
        &mut log,
        send_command("c5", "note", "cli", &[("bad key", "build")]),
    );
    assert!(!bad_meta.accepted);
    assert_eq!(bad_meta.error, INVALID_FIELD);
    assert_eq!(log.last_seq(), tagged.event_seq);
    let mut meta = std::collections::HashMap::new();
    for idx in 0..17 {
        meta.insert(format!("k{idx}"), "v".to_string());
    }
    let too_many = ack_of(
        &mut log,
        UiCommand {
            command_id: "c6".to_string(),
            source: "cli".to_string(),
            conversation_id: String::new(),
            command: Some(harn_protocol::v1::ui_command::Command::Send(
                harn_protocol::v1::SendEvent {
                    name: "note".to_string(),
                    meta,
                },
            )),
        },
    );
    assert!(!too_many.accepted);
    assert_eq!(too_many.error, INVALID_FIELD);
    assert_eq!(log.last_seq(), tagged.event_seq);
}

#[test]
fn duplicate_command_does_not_append_twice() {
    let mut log = EventLog::with_capacity(8, 8);
    let ready = match log.record_ready("srv", "0.1.0") {
        Ok(seq) => seq,
        Err(()) => panic!("ready"),
    };
    assert_eq!(ready, 1);
    let command = hello_command("c1", "harn", "0.1.0", "cli");
    let first = ack_of(&mut log, command.clone());
    let second = ack_of(&mut log, command);
    assert!(first.accepted);
    assert_eq!(first, second);
    assert_eq!(log.last_seq(), first.event_seq);
    assert_eq!(log.frames.len(), 2);
}

#[test]
fn unknown_command_does_not_append() {
    let mut log = EventLog::new();
    let _ = match log.record_ready("srv", "0.1.0") {
        Ok(seq) => seq,
        Err(()) => panic!("ready"),
    };
    let command = UiCommand {
        command_id: "u1".to_string(),
        source: String::new(),
        conversation_id: String::new(),
        command: None,
    };
    let ack = ack_of(&mut log, command.clone());
    assert!(!ack.accepted);
    assert_eq!(ack.error, UNKNOWN_COMMAND);
    assert_eq!(ack.event_seq, 1);
    let again = ack_of(&mut log, command);
    assert_eq!(ack, again);
    assert_eq!(log.last_seq(), 1);
}

#[test]
fn invalid_field_is_stored_and_does_not_append() {
    let mut log = EventLog::new();
    let _ = match log.record_ready("srv", "0.1.0") {
        Ok(seq) => seq,
        Err(()) => panic!("ready"),
    };
    let command = ping_command("p1", "bad\nnonce", "cli");
    let ack = ack_of(&mut log, command);
    assert!(!ack.accepted);
    assert_eq!(ack.error, INVALID_FIELD);
    assert_eq!(log.last_seq(), 1);
}

#[test]
fn full_ack_map_drops_the_oldest_ack() {
    let mut log = EventLog::with_capacity(8, 1);
    let _ = match log.record_ready("srv", "0.1.0") {
        Ok(seq) => seq,
        Err(()) => panic!("ready"),
    };
    let first = ack_of(&mut log, hello_command("c1", "harn", "0.1.0", "cli"));
    let second = ack_of(&mut log, ping_command("c2", "1", "cli"));
    assert!(second.accepted);
    assert!(second.event_seq > first.event_seq);
    let replay = ack_of(&mut log, hello_command("c1", "harn", "0.1.0", "cli"));
    assert!(replay.accepted);
    assert!(replay.event_seq > second.event_seq);
}

#[test]
fn dropped_frames_report_a_gap_for_a_stale_cursor() {
    let mut log = EventLog::with_capacity(2, 8);
    for idx in 0..4 {
        let command = ping_command(&format!("c{idx}"), "1", "cli");
        let _ = ack_of(&mut log, command);
    }
    assert_eq!(log.frames.len(), 2);
    let stale = log.subscribe(1);
    assert!(stale.gap);
    assert!(stale.replay.iter().all(|event| event.seq > 2));
    let oldest = match log.frames.front() {
        Some(event) => event.seq,
        None => panic!("bounded log still holds frames"),
    };
    let caught_up = log.subscribe(oldest - 1);
    assert!(!caught_up.gap);
}

fn frame_source(log: &EventLog, seq: u64) -> String {
    frame_envelope(log, seq).source
}

fn frame_meta(log: &EventLog, seq: u64) -> std::collections::HashMap<String, String> {
    let envelope = frame_envelope(log, seq);
    match envelope.event.and_then(|event| event.event) {
        Some(harn_protocol::v1::agent_event::Event::User(event)) => event.meta,
        Some(_) | None => panic!("frame {seq} is not a user event"),
    }
}

fn frame_envelope(log: &EventLog, seq: u64) -> AgentEventEnvelope {
    let frame = match log.frames.iter().find(|event| event.seq == seq) {
        Some(event) => event.frame.clone(),
        None => panic!("missing frame {seq}"),
    };
    let mut decoder = FrameDecoder::new();
    let payloads = match decoder.push(&frame) {
        Ok(payloads) => payloads,
        Err(err) => panic!("frame {seq}: {err}"),
    };
    let payload = match payloads.first() {
        Some(payload) => payload.as_slice(),
        None => panic!("frame {seq} has no payload"),
    };
    match decode_message::<AgentEventEnvelope>(payload) {
        Ok(envelope) => envelope,
        Err(err) => panic!("frame {seq}: {err}"),
    }
}
