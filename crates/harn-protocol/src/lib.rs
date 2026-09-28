//! Protobuf codec and length-prefixed event frames.

mod frame;
mod messages;
mod seq;

pub use frame::{FrameDecoder, MAX_FRAME_LEN, ProtocolError, decode_message, encode_frame};
pub use messages::{
    EVENT_STREAM_CONTENT_TYPE, PROTOBUF_CONTENT_TYPE, envelope, error_event, hello_command,
    hello_event, ping_command, pong_event, send_command, server_ready, user_event,
};
pub use seq::SeqCounter;

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/harn.v1.rs"));
}
