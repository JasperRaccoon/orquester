//! Port of apps/daemon/src/desktops/ws-routes.ts
//!
//! Desktop WebSockets (spec §7.2), following the `/ws-devtools` proxy pattern: a child context under the root WebSocket plugin, `?token=`
//! checked after the upgrade (close 1008), a bounded pre-open queue and high-water-mark backpressure.
//!
//! - `/ws-desktop/:id`: opaque RFB relay to the desktop's `vnc.sock`. Binary frames are RFB bytes both ways; client text frames are a control
//!   side channel (`{type:"ping",t}` → `{type:"pong",t}`), never forwarded to the VNC socket.
//! - `/ws-desktop-audio/:id`: the desktop's Opus stream from the audio hub.
//! - `/ws-desktop-voxl/:id` (spec 2026-11-10 §5, R4.4): a `voxl` desktop's voxl `/ws`, frames 1:1 (type and boundaries kept) both ways. The
//!   daemon dials voxl itself on 127.0.0.1 (a VM's through the box link's `tcp` channel) with its password as a Bearer token, a loopback Host
//!   and no Origin; the browser never sees voxl or its password. A viewer's `sz,w,h` is clamped to the desktop size limits. The first viewer
//!   starts voxl, the last one leaving lets it stop.
//!
//! boxes: a VM desktop's RFB socket is in its VM; the relay's upstream is then a stream through the box link (`vnc_stream`) instead of a local
//! connection.
use super::audio::{DesktopAudioSource, DesktopAudioSubscribe};
use super::voxl_streams::AcquireVoxl;
use fastify::Fastify;
use rt::stream::Duplex;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;
use ws::WebSocket;

/// Opens a VM desktop's RFB stream (through its box link).
pub type OpenVncStream = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>;

/// What the desktop sockets reach the desktops through. Each function takes the desktop's id, but `authorize`.
#[derive(Clone)]
pub struct DesktopWsDeps {
    /// True when the token (the `?token=` query value) is a valid credential. The socket is the accepted connection, so the caller can close it
    /// when that credential is revoked.
    pub authorize: Rc<dyn Fn(Option<&str>, &WebSocket) -> bool>,
    /// Path of a RUNNING desktop's RFB unix socket; `None` when unknown or not running.
    pub vnc_socket_path: Rc<dyn Fn(&str) -> Option<String>>,
    /// boxes: how to open a RUNNING VM desktop's RFB stream; answers `None` when it is not one.
    pub vnc_stream: Option<Rc<dyn Fn(&str) -> Option<OpenVncStream>>>,
    /// Audio source of a desktop: its pulse socket when it is running with audio (and, in a VM, how to start the encoder there), the reason
    /// when running without audio, `None` when unknown or not running.
    pub audio_source: Rc<dyn Fn(&str) -> Option<DesktopAudioSource>>,
    pub audio: Rc<dyn DesktopAudioSubscribe>,
    /// voxl: how to get a RUNNING `voxl` desktop's voxl (started for the viewer); answers `None` when it is not one.
    pub voxl_upstream: Option<Rc<dyn Fn(&str) -> Option<AcquireVoxl>>>,
}

/// RFB is stateful: never drop bytes; pause and resume on a high-water mark instead.
const SEND_HWM: usize = 8 * 1024 * 1024;
/// The pre-open client queue is bounded by bytes AND count (fail-closed).
const PENDING_MAX_BYTES: usize = 8 * 1024 * 1024;
const PENDING_MAX_MSGS: usize = 512;
const NOT_RUNNING: &str = "desktop not running";
/// voxl's own cap on one message.
const VOXL_MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const VOXL_UNAVAILABLE: &str = "voxl unavailable";
/// voxl's answer to the relay's upgrade. With the streams' 30 s acquire budget (voxl_streams.rs) the relay has given up before the browser
/// client's 45 s wait for `hello` ends.
const VOXL_HANDSHAKE_TIMEOUT_MS: i64 = 10_000;

/// Register the desktop WebSocket routes on a child context (`fastify::register_websocket` already loaded on `app`).
pub async fn register_desktop_ws_routes(app: &Fastify, deps: DesktopWsDeps) -> Result<()> {
    todo!()
}
