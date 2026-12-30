//! Port of packages/api/src/stream-socket.ts
//!
//! The multiplexed event streams (`/ws-streams`): one WebSocket carries the long-lived NDJSON streams a page reads (the daemon's
//! `/events` and each open chat's) instead of one streaming `fetch` each.
//!
//! Browsers drop every HTTP/2 connection of a page when the device's network configuration changes (an interface, VPN or address coming
//! or going) even if the route in use still works; an open WebSocket is left alone. Its frames are also compressed with one shared
//! context, which a repetitive event stream gains much more from than a compressor per response.
//!
//! Control frames are JSON objects ([`StreamSocketClientFrame`], [`StreamSocketServerFrame`]). Stream content travels as a text frame of
//! its own, `<id>\n<chunk>` ([`encode_stream_data`]), so it is not escaped a second time; an id never starts with `{`. A frame of an
//! unknown type is ignored.

use rt::re;
use serde::{Deserialize, Serialize};

pub const STREAM_SOCKET: &str = "/ws-streams";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StreamSocketClientFrame {
    /// Read `path` (a path [`is_stream_socket_path`] accepts) as stream `id`.
    Open {
        id: String,
        path: String,
    },
    Close {
        id: String,
    },
    Ping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StreamSocketServerFrame {
    /// The socket serves streams. A client waits for it: a daemon without this route accepts the upgrade and closes, or answers with
    /// the web app.
    Ready,
    /// The stream ended; `status` when it was refused with an HTTP error instead of opened.
    End {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
    },
    Pong,
}

/// Whether `/ws-streams` carries this path: the event bus and a chat's stream, nothing else.
pub fn is_stream_socket_path(path: &str) -> bool {
    re!(r"^\/events(?:\?|$)").test(path) || re!(r"^\/api\/sessions\/[A-Za-z0-9_-]+\/events(?:\?|$)").test(path)
}

pub fn is_stream_id(value: &str) -> bool {
    re!(r"^[A-Za-z0-9_-]{1,32}$").test(value)
}

pub fn encode_stream_data(id: &str, chunk: &str) -> String {
    format!("{id}\n{chunk}")
}

/// A content frame's parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamData<'a> {
    pub id: &'a str,
    pub chunk: &'a str,
}

/// The content frame's parts, or `None` for a control frame.
pub fn decode_stream_data(frame: &str) -> Option<StreamData<'_>> {
    if frame.starts_with('{') {
        return None;
    }
    frame.split_once('\n').map(|(id, chunk)| StreamData { id, chunk })
}

/// The first line of an `/events` stream opened with `?after=<seq>&epoch=<epoch>` (`after=0` and no epoch on a first connect). The daemon
/// numbers its events within one `epoch` (its process) and keeps the recent ones: `resumed` says every event after the cursor follows, so
/// the client missed nothing; without it the client reloads its state. A daemon that predates it sends no such line.
pub const EVENTS_HELLO_EVENT: &str = "events.hello";

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EventsHelloPayload {
    pub epoch: String,
    /// The last event published before this stream opened.
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    pub resumed: bool,
}

/// The daemon's event numbering and its last event (`ServerInfoResponse.events`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EventsPosition {
    pub epoch: String,
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
}
