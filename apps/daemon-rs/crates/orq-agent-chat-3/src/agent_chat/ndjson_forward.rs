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
use rt::str16;
use rt::stream::{AnyStream, Bytes, Stream, Transform, TransformCallback, TransformOptions};
use rt::zlib::{Zlib, ZlibOptions, constants, create_gzip};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// How long a forwarded stream may stay silent before the daemon writes a `:hb` line.
pub const DAEMON_STREAM_HEARTBEAT_MS: i64 = AGENT_CHAT_DAEMON_HEARTBEAT_MS;

const NEWLINE: u8 = 0x0a;

/// Whether an `Accept-Encoding` header admits gzip (RFC 9110 §12.5.3): listed by name, or through `*`, with a non-zero quality. An explicit
/// `gzip;q=0` refuses it whatever `*` says.
pub fn accepts_gzip(header: Option<&HeaderValue>) -> bool {
    let Some(header) = header else { return false };
    let value = header.to_string();
    let (mut gzip, mut wildcard) = (None, None);
    for part in value.split(',') {
        let mut fields = part.split(';');
        let name = str16::trim(fields.next().unwrap_or_default()).to_lowercase();
        if name.is_empty() {
            continue;
        }
        let mut quality = 1.0;
        for param in fields {
            let mut sides = param.split('=');
            if str16::trim(sides.next().unwrap_or_default()).to_lowercase() == "q" {
                let parsed = rt::num::parse_float(str16::trim(sides.next().unwrap_or_default()));
                quality = if parsed.is_finite() { parsed } else { 0.0 };
            }
        }
        if name == "gzip" || name == "x-gzip" {
            gzip = Some(quality);
        } else if name == "*" {
            wildcard = Some(quality);
        }
    }
    gzip.or(wildcard).is_some_and(|quality| quality > 0.0)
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
        let state = Rc::new(ForwardState { at_line_start: Cell::new(true), last_forward_at: Cell::new(now()), now });
        let shared = state.clone();
        let transform = Transform::new(TransformOptions::new().transform(move |_, bytes, callback| {
            if let Some(last) = bytes.last() {
                shared.at_line_start.set(*last == NEWLINE);
                shared.last_forward_at.set((shared.now)());
            }
            callback.push(bytes);
        }));
        Self { transform, state }
    }
    /// Write a `:hb` line when the stream has been quiet for `idle_ms` and sits between two lines; whether it did. Mid-line (a long
    /// `snapshot` still crossing) it waits: bytes are flowing anyway, and a comment there would corrupt the line.
    pub fn heartbeat_if_idle(&self, idle_ms: i64) -> bool {
        if !self.state.at_line_start.get() || self.transform.destroyed() || self.transform.writable_ended() {
            return false;
        }
        if (self.state.now)() - self.state.last_forward_at.get() < idle_ms {
            return false;
        }
        self.state.last_forward_at.set((self.state.now)());
        self.transform.push(format!("{AGENT_CHAT_HEARTBEAT_LINE}\n"));
        true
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
    // The encoder is out of its cell while a step runs on the thread pool; the stream hands over one chunk at a time.
    let encoder = Rc::new(RefCell::new(None::<Zlib>));
    let (writing, ending) = (encoder.clone(), encoder);
    Transform::new(
        TransformOptions::new()
            .transform(move |this, chunk, callback| compress(this, &writing, callback, chunk.len(), move |zlib| zlib.write(&chunk)))
            .flush(move |this, callback| compress(this, &ending, callback, 0, |zlib| zlib.end([]))),
    )
}

/// One step of the encoder, its output pushed to `this`: a large chunk (a cold snapshot is megabytes) on the thread pool, as Node does.
fn compress(
    this: &Transform,
    encoder: &Rc<RefCell<Option<Zlib>>>,
    callback: TransformCallback,
    length: usize,
    step: impl FnOnce(&mut Zlib) -> rt::Result<Vec<Bytes>> + Send + 'static,
) {
    const INLINE: usize = 4096;
    let (this, encoder) = (this.clone(), encoder.clone());
    let held = encoder.borrow_mut().take();
    let run = move || {
        let mut zlib = match held {
            Some(zlib) => zlib,
            None => create_gzip(ZlibOptions::flush(constants::Z_SYNC_FLUSH))?,
        };
        let output = step(&mut zlib)?;
        Ok((zlib, output))
    };
    let answer = move |result: rt::Result<(Zlib, Vec<Bytes>)>| match result {
        Ok((zlib, output)) => {
            *encoder.borrow_mut() = Some(zlib);
            for chunk in output {
                this.push(chunk);
            }
            callback.ok();
        }
        Err(error) => callback.err(error),
    };
    if length <= INLINE {
        return answer(run());
    }
    rt::spawn(async move { answer(rt::blocking(run).await) }).detach();
}

#[cfg(test)]
#[path = "ndjson_forward_test.rs"]
mod ndjson_forward_test;
