//! Port of apps/daemon/src/agent-chat/ndjson-forward.ts
//!
//! The daemon's leg of a chat stream (§6.3): the host's NDJSON, forwarded to a client that may sit behind a slow, lossy mobile link.
//!
//! Two things happen here that the host cannot do for every client:
//! - **compression**: a cold open's `snapshot` line is the whole retained window, megabytes of JSON on a long thread, and no proxy in front
//!   of the daemon compresses it (Caddy's `encode` skips `application/x-ndjson` and honours the stream's `no-transform`). So the daemon
//!   gzips it for a client that asks (`Accept-Encoding`), flushing every write so a heartbeat or a live event is never held back for a
//!   fuller deflate block;
//! - **a faster heartbeat**: a `:hb` line every [`DAEMON_STREAM_HEARTBEAT_MS`] of silence, written only between two lines, so a client can
//!   tell a dead link from a quiet thread sooner than the host's own 15 s cadence allows, and so bytes flow while the host is still folding
//!   a cold thread.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AGENT_CHAT_DAEMON_HEARTBEAT_MS, AGENT_CHAT_HEARTBEAT_LINE};
use rt::http::HeaderValue;
use rt::stream::{AnyStream, Stream, Transform};
use std::cell::Cell;
use std::ops::Deref;
use std::rc::Rc;

/// How long a forwarded stream may stay silent before the daemon writes a `:hb` line.
pub const DAEMON_STREAM_HEARTBEAT_MS: i64 = AGENT_CHAT_DAEMON_HEARTBEAT_MS;

/// Whether an `Accept-Encoding` header admits gzip (RFC 9110 §12.5.3): listed by name, or through `*`, with a non-zero quality. An explicit
/// `gzip;q=0` refuses it whatever `*` says.
pub fn accepts_gzip(header: Option<&HeaderValue>) -> bool {
    todo!()
}

/// What the transform and [`NdjsonForwarder::heartbeat_if_idle`] share.
struct ForwardState {
    at_line_start: Cell<bool>,
    last_forward_at: Cell<i64>,
    now: Rc<dyn Fn() -> i64>,
}

/// A pass-through that knows whether the bytes it has forwarded end on a line boundary, so a heartbeat can be slipped in without splitting a
/// line. TS `extends Transform`: it derefs to one. A clone is the same stream.
#[derive(Clone)]
pub struct NdjsonForwarder {
    transform: Transform,
    state: Rc<ForwardState>,
}
impl NdjsonForwarder {
    /// `new NdjsonForwarder()`: on `Date.now`.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self::with_clock(Rc::new(rt::time::now_ms))
    }
    /// `new NdjsonForwarder(now)`: `now` answers epoch ms.
    pub fn with_clock(now: Rc<dyn Fn() -> i64>) -> Self {
        todo!()
    }
    /// Write a `:hb` line when the stream has been quiet for `idle_ms` and sits between two lines; whether it did. Mid-line (a long
    /// `snapshot` still crossing) it waits: bytes are flowing anyway, and a comment there would corrupt the line.
    pub fn heartbeat_if_idle(&self, idle_ms: i64) -> bool {
        todo!()
    }
}
impl Deref for NdjsonForwarder {
    type Target = Transform;
    fn deref(&self) -> &Transform {
        &self.transform
    }
}
impl AnyStream for NdjsonForwarder {
    fn stream(&self) -> Stream {
        self.transform.stream()
    }
}

/// A gzip encoder that flushes every write (`Z_SYNC_FLUSH`), so a stream's lines leave at once.
pub fn create_streaming_gzip() -> Transform {
    todo!()
}
