use std::collections::{HashMap, VecDeque};

use axum::body::Bytes;
use harn_protocol::v1::{self, AgentEvent, CommandAck, UiCommand};
use harn_protocol::{
    SeqCounter, conversation_envelope, encode_frame, envelope, hello_event, pong_event,
    server_ready, user_event,
};
use tokio::sync::broadcast;

const EVENT_CAPACITY: usize = 256;
const ACK_CAPACITY: usize = 1024;
const BROADCAST_CAPACITY: usize = 256;

const UNKNOWN_COMMAND: &str = "unknown command";
pub(crate) const INVALID_FIELD: &str = "invalid field";
pub(crate) const INVALID_COMMAND_ID: &str = "invalid command_id";
pub(crate) const ENCODE_FAILED: &str = "failed to encode event";
pub(crate) const EVENT_GAP: &str = "event log gap";
pub(crate) const EVENT_LAGGED: &str = "event stream lagged";

const MAX_ID_LEN: usize = 128;
const MAX_FIELD_LEN: usize = 128;
const MAX_META: usize = 16;

/// Origin written on events the server creates.
pub(crate) const SOURCE_SERVER: &str = "server";

/// One stored frame plus the sequence number in front of it.
#[derive(Clone)]
pub(crate) struct LiveEvent {
    pub(crate) seq: u64,
    pub(crate) frame: Bytes,
}

/// Replay plus a subscription for frames that arrive later.
///
/// Build this while the log mutex is held. A new frame cannot land between
/// the snapshot and the broadcast subscription.
pub(crate) struct Subscription {
    pub(crate) gap: bool,
    pub(crate) replay: Vec<LiveEvent>,
    pub(crate) live: broadcast::Receiver<LiveEvent>,
}

/// Result of applying one command to the log.
pub(crate) enum CommandOutcome {
    /// Command was applied or replayed. Send this ack.
    Ack(CommandAck),
    /// The command id is not safe to store. Do not write an ack.
    BadRequest(&'static str),
}

/// In-memory event log and command ack ledger.
pub(crate) struct EventLog {
    frames: VecDeque<LiveEvent>,
    event_capacity: usize,
    ack_capacity: usize,
    seqs: SeqCounter,
    live: broadcast::Sender<LiveEvent>,
    acks: HashMap<String, CommandAck>,
    ack_order: VecDeque<String>,
    conversation_id: Option<String>,
}

impl EventLog {
    /// Create an empty log with the production bounds.
    pub(crate) fn new() -> Self {
        Self::with_capacity(EVENT_CAPACITY, ACK_CAPACITY)
    }

    /// Create a log whose envelopes identify one conversation.
    pub(crate) fn new_for(conversation_id: &str) -> Self {
        let mut log = Self::with_capacity(EVENT_CAPACITY, ACK_CAPACITY);
        log.conversation_id = Some(conversation_id.to_string());
        log
    }

    fn with_capacity(event_capacity: usize, ack_capacity: usize) -> Self {
        assert!(
            event_capacity >= 1 && ack_capacity >= 1,
            "event and ack capacity are non-zero"
        );
        let (live, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            frames: VecDeque::new(),
            event_capacity,
            ack_capacity,
            seqs: SeqCounter::new(),
            live,
            acks: HashMap::new(),
            ack_order: VecDeque::new(),
            conversation_id: None,
        }
    }

    /// Append the startup ready event.
    pub(crate) fn record_ready(&mut self, server_id: &str, version: &str) -> Result<u64, ()> {
        self.append(SOURCE_SERVER, server_ready(server_id, version))
    }

    /// Last sequence written to the log. Zero when the log is empty.
    pub(crate) fn last_seq(&self) -> u64 {
        self.seqs.last_issued()
    }

    /// Snapshot frames newer than `after` and subscribe to later frames.
    pub(crate) fn subscribe(&self, after: u64) -> Subscription {
        let live = self.live.subscribe();
        let replay = self
            .frames
            .iter()
            .filter(|event| event.seq > after)
            .cloned()
            .collect();
        Subscription {
            gap: self.has_gap(after),
            replay,
            live,
        }
    }

    /// Apply `command`. The same command id returns the stored ack.
    pub(crate) fn apply(&mut self, command: UiCommand) -> CommandOutcome {
        if !valid_command_id(&command.command_id) {
            return CommandOutcome::BadRequest(INVALID_COMMAND_ID);
        }
        if let Some(ack) = self.acks.get(&command.command_id).cloned() {
            return CommandOutcome::Ack(ack);
        }
        let event = match event_for(&command) {
            Ok(event) => event,
            Err(reason) => {
                let ack = rejected(&command.command_id, self.last_seq(), reason);
                self.remember(ack.clone());
                return CommandOutcome::Ack(ack);
            }
        };
        if !valid_token(&command.source) {
            let ack = rejected(&command.command_id, self.last_seq(), INVALID_FIELD);
            self.remember(ack.clone());
            return CommandOutcome::Ack(ack);
        }
        let Ok(seq) = self.append(&command.source, event) else {
            return CommandOutcome::BadRequest(ENCODE_FAILED);
        };
        let ack = accepted(&command.command_id, seq);
        self.remember(ack.clone());
        CommandOutcome::Ack(ack)
    }

    fn has_gap(&self, after: u64) -> bool {
        if after == 0 {
            return false;
        }
        let Some(oldest) = self.frames.front() else {
            return false;
        };
        after.saturating_add(1) < oldest.seq
    }

    fn append(&mut self, source: &str, event: AgentEvent) -> Result<u64, ()> {
        self.issue_frame(source, event, true)
    }

    fn remember(&mut self, ack: CommandAck) {
        if !self.acks.contains_key(&ack.command_id) {
            while self.acks.len() >= self.ack_capacity {
                let Some(old) = self.ack_order.pop_front() else {
                    break;
                };
                self.acks.remove(&old);
            }
            self.ack_order.push_back(ack.command_id.clone());
        }
        self.acks.insert(ack.command_id.clone(), ack);
    }

    /// Return the ack stored for `command_id`, if this log has seen it.
    pub(crate) fn stored_ack(&self, command_id: &str) -> Option<CommandAck> {
        self.acks.get(command_id).cloned()
    }

    /// True when another command id can be stored.
    pub(crate) fn has_ack_room(&self) -> bool {
        self.ack_capacity > 0
    }

    /// Store a rejected ack and return it.
    pub(crate) fn store_rejection(&mut self, command_id: &str, reason: &'static str) -> CommandAck {
        let ack = rejected(command_id, self.last_seq(), reason);
        self.remember(ack.clone());
        ack
    }

    /// Append a stored event and remember the accepted ack.
    pub(crate) fn store_acceptance(
        &mut self,
        command_id: &str,
        source: &str,
        event: AgentEvent,
    ) -> Result<CommandAck, &'static str> {
        let seq = self.append(source, event).map_err(|_| ENCODE_FAILED)?;
        let ack = accepted(command_id, seq);
        self.remember(ack.clone());
        Ok(ack)
    }

    /// Append a stored event and do not change the ack map.
    pub(crate) fn append_stored(&mut self, source: &str, event: AgentEvent) -> Result<u64, ()> {
        self.append(source, event)
    }

    /// Build a rejection without storing it.
    pub(crate) fn rejection(&self, command_id: &str, reason: &'static str) -> CommandAck {
        rejected(command_id, self.last_seq(), reason)
    }

    /// Remember an ack that has no new event. Cancel uses this.
    pub(crate) fn remember_ack(&mut self, ack: CommandAck) {
        self.remember(ack);
    }

    /// Sequences kept in the deque.
    #[cfg(test)]
    pub(crate) fn stored_seqs(&self) -> Vec<u64> {
        self.frames.iter().map(|event| event.seq).collect()
    }

    /// Issue a sequence and broadcast `event` without keeping it in the deque.
    pub(crate) fn publish_live(&mut self, source: &str, event: AgentEvent) -> Result<u64, ()> {
        self.issue_frame(source, event, false)
    }

    fn issue_frame(&mut self, source: &str, event: AgentEvent, store: bool) -> Result<u64, ()> {
        let seq = self.seqs.peek();
        let envelope = match self.conversation_id.as_deref() {
            Some(conversation_id) => conversation_envelope(seq, source, conversation_id, event),
            None => envelope(seq, source, event),
        };
        let frame = encode_frame(&envelope).map_err(|_| ())?;
        let seq = self.seqs.issue();
        let live = LiveEvent {
            seq,
            frame: Bytes::from(frame),
        };
        if store {
            self.frames.push_back(live.clone());
            while self.frames.len() > self.event_capacity {
                self.frames.pop_front();
            }
        }
        self.live.send(live).ok();
        Ok(seq)
    }
}

fn event_for(command: &UiCommand) -> Result<AgentEvent, &'static str> {
    match &command.command {
        None => Err(UNKNOWN_COMMAND),
        Some(v1::ui_command::Command::Hello(hello)) => {
            if !valid_field(&hello.client_name) || !valid_field(&hello.client_version) {
                return Err(INVALID_FIELD);
            }
            Ok(hello_event(
                &hello.client_name,
                &hello.client_version,
                &command.command_id,
            ))
        }
        Some(v1::ui_command::Command::Ping(ping)) => {
            if !valid_field(&ping.nonce) {
                return Err(INVALID_FIELD);
            }
            Ok(pong_event(&ping.nonce, &command.command_id))
        }
        Some(v1::ui_command::Command::Send(send)) => {
            if !valid_event_name(&send.name) || !valid_meta(&send.meta) {
                return Err(INVALID_FIELD);
            }
            Ok(user_event(&send.name, &command.command_id, &send.meta))
        }
        // Submit and cancel run in the turn hub. `apply` must not start a model call.
        Some(
            v1::ui_command::Command::Submit(_)
            | v1::ui_command::Command::InvokeSkill(_)
            | v1::ui_command::Command::Cancel(_)
            | v1::ui_command::Command::SetModel(_)
            | v1::ui_command::Command::SetThinking(_)
            | v1::ui_command::Command::NewSession(_)
            | v1::ui_command::Command::Branch(_)
            | v1::ui_command::Command::Fork(_)
            | v1::ui_command::Command::Compact(_)
            | v1::ui_command::Command::AnswerInput(_)
            | v1::ui_command::Command::QueuePrompt(_)
            | v1::ui_command::Command::SteerPrompt(_)
            | v1::ui_command::Command::CancelPending(_)
            | v1::ui_command::Command::SubAgentCancel(_)
            | v1::ui_command::Command::SubAgentResume(_)
            | v1::ui_command::Command::SetSessionMode(_)
            | v1::ui_command::Command::ClientResponse(_),
        ) => Err(UNKNOWN_COMMAND),
    }
}

fn valid_event_name(value: &str) -> bool {
    valid_token(value)
}

fn valid_meta(meta: &std::collections::HashMap<String, String>) -> bool {
    meta.len() <= MAX_META
        && meta
            .iter()
            .all(|(key, value)| valid_token(key) && valid_meta_value(value))
}

fn valid_meta_value(value: &str) -> bool {
    valid_field(value) && !value.chars().any(|c| c.is_whitespace())
}

pub(crate) fn valid_token(value: &str) -> bool {
    !value.is_empty() && valid_field(value) && !value.chars().any(|c| c.is_whitespace())
}

pub(crate) fn valid_command_id(value: &str) -> bool {
    !value.is_empty() && valid_field(value) && value.len() <= MAX_ID_LEN
}

fn valid_field(value: &str) -> bool {
    value.len() <= MAX_FIELD_LEN && !value.chars().any(|c| c.is_control())
}

fn accepted(command_id: &str, event_seq: u64) -> CommandAck {
    CommandAck {
        command_id: command_id.to_string(),
        accepted: true,
        event_seq,
        error: String::new(),
        conversation_id: String::new(),
        code: 0,
    }
}

fn rejected(command_id: &str, event_seq: u64, error: &str) -> CommandAck {
    CommandAck {
        command_id: command_id.to_string(),
        accepted: false,
        event_seq,
        error: error.to_string(),
        conversation_id: String::new(),
        code: 0,
    }
}

#[cfg(test)]
mod tests {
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
}
