//! Port of apps/daemon/src/devices/hosts/vphone/screen-protocol.ts: the two wire formats the vphone bridge translates between (phase 3
//! §2.3):
//!
//! - vphone `GET /v1/host/screen` (a WebSocket `vphone-vm` serves on the `--api-listen` proxy): the client pulls one frame per text request
//!   `{"id","codec","box":[w,h],"fps","bitrate","key"}`; each answer is one binary message, a 4-byte LITTLE-endian header length, the JSON
//!   header, then the payload. A `status: "frame"` payload is one access unit of 4-byte length-prefixed NAL units without parameter sets; a
//!   key frame's header carries the `avcC` record in base64 (`record`). `unchanged` / `dropped` carry nothing; `error: {code, message}`
//!   replaces `status`.
//! - serve-sim `stream.avcc` (what the panel's `AvccDemuxer` reads, `packages/ui/src/components/device/stream/avcc.ts`): envelopes `u32
//!   BIG-endian length (tag included) | u8 tag | payload`, tag 1 the avcC description, 2 a keyframe and 3 a delta (both AVCC length-prefixed
//!   NALs, the same bytes vphone sends), 4 a JPEG seed.
//!
//! Pure: no I/O. The bridge (`bridge.rs`) drives the sockets.
use bytes::Bytes;
use rt::Error;
use rt::json::Value;
use serde::Serialize;
use std::cell::{Cell, RefCell};

/// serve-sim avcc envelope tags.
const AVCC_TAG_DESCRIPTION: u8 = 1;
const AVCC_TAG_KEYFRAME: u8 = 2;
const AVCC_TAG_DELTA: u8 = 3;

rt::string_enum! {
    /// [`HostScreenRequest::codec`].
    pub enum HostScreenCodec { H264 = "h264" }
}

/// A `/v1/host/screen` request. vphone requires every field (`bitrate` too).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HostScreenRequest {
    pub id: i64,
    pub codec: HostScreenCodec,
    #[serde(rename = "box")]
    pub box_: [i64; 2],
    pub fps: i64,
    pub bitrate: i64,
    pub key: bool,
}

/// [`HostScreenHeader::error`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostScreenError {
    pub code: String,
    pub message: String,
}

rt::string_enum! {
    /// [`HostScreenHeader::status`].
    pub enum HostScreenStatus { Frame = "frame", Unchanged = "unchanged", Dropped = "dropped" }
}

/// A `/v1/host/screen` answer's header (only the fields the bridge reads).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostScreenHeader {
    pub id: Option<f64>,
    pub status: Option<HostScreenStatus>,
    pub error: Option<HostScreenError>,
    pub key: bool,
    /// The decoder configuration record (avcC), decoded; key frames only.
    pub record: Option<Bytes>,
    pub session: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub source_width: Option<f64>,
    pub source_height: Option<f64>,
    pub scale: Option<f64>,
}

/// One answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostScreenReply {
    pub header: HostScreenHeader,
    pub payload: Bytes,
}

/// Headers longer than this are not vphone's: the reply is refused.
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// The text message of a request.
pub fn encode_screen_request(request: &HostScreenRequest) -> String {
    rt::json::stringify(request)
}

/// Parse one binary answer. Fails on a malformed message (the bridge drops the socket).
pub fn decode_screen_reply(message: &Bytes) -> rt::Result<HostScreenReply> {
    let Some(length) = message.first_chunk::<4>() else { return Err(Error::new("host screen reply shorter than its header length")) };
    let header_length = u32::from_le_bytes(*length) as usize;
    if header_length > MAX_HEADER_BYTES || 4 + header_length > message.len() {
        return Err(Error::new(format!("host screen reply header of {header_length} bytes")));
    }
    let raw = rt::json::parse_bytes(&message[4..4 + header_length]).map_err(|_| Error::new("host screen reply header is not JSON"))?;
    let Value::Object(record) = raw else { return Err(Error::new("host screen reply header is not an object")) };
    let num = |key: &str| record.get(key).and_then(rt::json::num).filter(|value| value.is_finite());
    let error = record.get("error").filter(|error| error.is_object() || error.is_array()).map(|error| {
        let text = |key: &str, fallback: &str| error.get(key).and_then(Value::as_str).unwrap_or(fallback).to_owned();
        HostScreenError { code: text("code", "unknown"), message: text("message", "") }
    });
    let header = HostScreenHeader {
        id: num("id"),
        status: record.get("status").and_then(Value::as_str).and_then(HostScreenStatus::from_name),
        error,
        key: record.get("key") == Some(&Value::Bool(true)),
        record: record.get("record").and_then(Value::as_str).filter(|text| !text.is_empty()).map(|text| rt::base64::decode(text).into()),
        session: num("session"),
        width: num("width"),
        height: num("height"),
        source_width: num("sourceWidth"),
        source_height: num("sourceHeight"),
        scale: num("scale"),
    };
    if header.error.is_none() && header.status.is_none() {
        return Err(Error::new("host screen reply has neither status nor error"));
    }
    Ok(HostScreenReply { header, payload: message.slice(4 + header_length..) })
}

/// One serve-sim envelope.
fn avcc_envelope(tag: u8, payload: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.extend_from_slice(&(payload.len() as u32 + 1).to_be_bytes());
    out.push(tag);
    out.extend_from_slice(payload);
    out.into()
}

/// Whether `payload` is a run of 4-byte big-endian length-prefixed NAL units that ends exactly.
fn is_length_prefixed_access_unit(payload: &[u8]) -> bool {
    if payload.is_empty() {
        return false;
    }
    let mut rest = payload;
    while !rest.is_empty() {
        let Some((length, after)) = rest.split_first_chunk::<4>() else { return false };
        let length = u32::from_be_bytes(*length) as usize;
        if length == 0 || length > after.len() {
            return false;
        }
        rest = &after[length..];
    }
    true
}

/// Whether `record` looks like an AVCDecoderConfigurationRecord with 4-byte NAL lengths.
fn is_avcc(record: &[u8]) -> bool {
    record.len() >= 7 && record[0] == 1 && record[4] & 0x03 == 3
}

/// Turns `/v1/host/screen` answers into serve-sim envelopes for one subscriber: the avcC description goes out before the first key frame and
/// again whenever it changes (a new encoder session: size, orientation); deltas before the first key frame are dropped, as the panel's
/// decoder would.
#[derive(Debug, Default)]
pub struct HostScreenToAvcc {
    description: RefCell<Option<Bytes>>,
    keyed: Cell<bool>,
}
impl HostScreenToAvcc {
    pub fn new() -> Self {
        Self::default()
    }

    /// Envelopes for one answer (none for `unchanged`, `dropped`, errors and unusable frames).
    pub fn convert(&self, reply: &HostScreenReply) -> Vec<Bytes> {
        let HostScreenReply { header, payload } = reply;
        if header.status != Some(HostScreenStatus::Frame) || !is_length_prefixed_access_unit(payload) {
            return Vec::new();
        }
        if header.key {
            let Some(record) = header.record.as_ref().filter(|record| is_avcc(record)) else { return Vec::new() };
            let mut out = Vec::new();
            if self.description.borrow().as_ref() != Some(record) {
                *self.description.borrow_mut() = Some(record.clone());
                out.push(avcc_envelope(AVCC_TAG_DESCRIPTION, record));
            }
            self.keyed.set(true);
            out.push(avcc_envelope(AVCC_TAG_KEYFRAME, payload));
            return out;
        }
        if !self.keyed.get() {
            return Vec::new();
        }
        vec![avcc_envelope(AVCC_TAG_DELTA, payload)]
    }

    /// The next frame must be a key frame (after an encoder error, or a skipped frame).
    pub fn reset_key(&self) {
        self.keyed.set(false);
    }
}

/// The `multipart/x-mixed-replace` boundary the bridge's `stream.mjpeg` uses.
pub const MJPEG_BOUNDARY: &str = "frame";

/// One `stream.mjpeg` part, as serve-sim writes it.
pub fn mjpeg_part(jpeg: &[u8]) -> Bytes {
    let mut part = format!("--{MJPEG_BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", jpeg.len()).into_bytes();
    part.extend_from_slice(jpeg);
    part.extend_from_slice(b"\r\n");
    part.into()
}

#[cfg(test)]
#[path = "screen_protocol_test.rs"]
mod screen_protocol_test;
