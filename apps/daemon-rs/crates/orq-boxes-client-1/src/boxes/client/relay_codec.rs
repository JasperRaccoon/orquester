//! Port of apps/daemon/src/boxes/client/relay-codec.ts
//!
//! The per-box local relay socket (`box_socket_path(appdir, box_id)`): the same control/data frames as the box link,
//! over a byte stream: `[u32 BE length][u8 0=text|1=binary][length bytes]`.
//!
//! Local-only frames (never sent to a box; not part of box_protocol.rs), all [`RelayLocalMessage`]:
//! - client → daemon, first: [`RelayHello`]; then `relay-cancel` to abort a request.
//! - daemon → client: [`RelayWelcome`] (or [`RelayReject`] and close), then [`RelayStatus`] whenever the box connects or
//!   drops.
//!
//! Everything else is box-protocol traffic. The client opens EVEN channel ids on its own socket; the daemon remaps them
//! onto the box link. Box events are broadcast to every client. Box → host requests and box-opened channels are served
//! by the daemon, never relayed.
//!
//! Authentication is the socket's place in the filesystem: the directory is 0700 and the socket 0600, owned by the
//! daemon user. The hello names the box so a client cannot end up on the wrong one.
use orq_api_5::api_pkg::{BoxDetachedProcInfo, BoxPathMap, BoxSysInfo};
use rt::stream::Bytes;
use rt::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::RefCell;

pub const RELAY_PROTOCOL_VERSION: i64 = 1;
pub const RELAY_FRAME_TEXT: u8 = 0;
pub const RELAY_FRAME_BINARY: u8 = 1;
/// Largest relay frame accepted (a control frame can carry a big `req`).
pub const RELAY_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

const HEADER_BYTES: usize = 5;

/// `t: "relay-hello"`: send it as [`RelayLocalMessage::Hello`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayHello {
    pub protocol: i64,
    pub box_id: String,
}

/// The box as the daemon sees it now. A client reads it with `box_state` of `mod.rs`, which checks what TS checks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayBoxState {
    pub box_id: String,
    pub connected: bool,
    pub sys: BoxSysInfo,
    pub paths: BoxPathMap,
    #[serde(default)]
    pub agent_version: String,
    #[serde(default)]
    pub procs: Vec<BoxDetachedProcInfo>,
}

/// `t: "relay-welcome"`: send it as [`RelayLocalMessage::Welcome`].
pub type RelayWelcome = RelayBoxState;
/// `t: "relay-status"`: send it as [`RelayLocalMessage::Status`].
pub type RelayStatus = RelayBoxState;

/// `t: "relay-reject"`: send it as [`RelayLocalMessage::Reject`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayReject {
    pub message: String,
}

/// `t: "relay-cancel"`: send it as [`RelayLocalMessage::Cancel`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayCancel {
    pub id: i64,
}

/// The local-only frames; `t` names the variant. Readers look at [`parse_relay_json`]'s object field by field instead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum RelayLocalMessage {
    #[serde(rename = "relay-hello")]
    Hello(RelayHello),
    #[serde(rename = "relay-welcome")]
    Welcome(RelayWelcome),
    #[serde(rename = "relay-status")]
    Status(RelayStatus),
    #[serde(rename = "relay-reject")]
    Reject(RelayReject),
    #[serde(rename = "relay-cancel")]
    Cancel(RelayCancel),
}

/// One frame; `kind` is [`RELAY_FRAME_TEXT`] or [`RELAY_FRAME_BINARY`].
pub fn encode_relay_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.push(kind);
    frame.extend_from_slice(payload);
    frame
}

/// A text frame.
pub fn encode_relay_text(text: &str) -> Vec<u8> {
    encode_relay_frame(RELAY_FRAME_TEXT, text.as_bytes())
}

/// A decoded frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayFrame {
    Text { text: String },
    Binary { data: Bytes },
}

/// Incremental decoder; fails on a malformed stream (the peer is then dropped). `push` takes `&self`, so a socket's
/// `on_data` listener can own one.
#[derive(Default)]
pub struct RelayFrameDecoder {
    buffer: RefCell<Bytes>,
}
impl RelayFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    /// The frames `chunk` completes. On an error the ones before the bad frame are lost, as after the TS throw.
    pub fn push(&self, chunk: &Bytes) -> Result<Vec<RelayFrame>> {
        let mut buffer = self.buffer.borrow_mut();
        *buffer = if buffer.is_empty() { chunk.clone() } else { [&buffer[..], &chunk[..]].concat().into() };
        let mut frames = Vec::new();
        while let Some(&[a, b, c, d, kind]) = buffer.first_chunk::<HEADER_BYTES>() {
            let length = u32::from_be_bytes([a, b, c, d]) as usize;
            if length > RELAY_MAX_FRAME_BYTES {
                return Err(Error::new(format!("Relay frame of {length} bytes exceeds the limit")));
            }
            if kind != RELAY_FRAME_TEXT && kind != RELAY_FRAME_BINARY {
                return Err(Error::new(format!("Bad relay frame kind {kind}")));
            }
            if buffer.len() < HEADER_BYTES + length {
                break;
            }
            let payload = buffer.split_to(HEADER_BYTES + length).slice(HEADER_BYTES..);
            frames.push(if kind == RELAY_FRAME_TEXT {
                RelayFrame::Text { text: String::from_utf8_lossy(&payload).into_owned() }
            } else {
                RelayFrame::Binary { data: payload }
            });
        }
        Ok(frames)
    }
}

/// A text frame's object, when it is one with a string `t`.
pub fn parse_relay_json(text: &str) -> Option<Map<String, Value>> {
    match rt::json::parse(text) {
        Ok(Value::Object(object)) if object.get("t").is_some_and(Value::is_string) => Some(object),
        _ => None,
    }
}
