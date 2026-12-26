//! Port of apps/daemon/src/desktops/x11/connection.ts
//!
//! One X11 client connection: handshake, request sequencing and reply/error matching, event dispatch. Encoding and decoding
//! are in `protocol` and `xres`.
//!
//! Sequence numbers: every request increments a counter; replies, errors and events carry the low 16 bits of the last request
//! the server processed. Replies and errors are matched to pending requests by widening those 16 bits against the counter.
//! Requests without a reply ("void") are sent "checked": a GetInputFocus follows them, and since the server answers in order,
//! the sync reply arriving without an error for the void request means it succeeded. `post` sends a void request without its
//! own sync, so a burst (XTEST input) shares one `sync()` barrier.
//!
//! Incoming bytes are gathered as a list of chunks and joined once per message, so a reply of several MiB (GetImage) arriving
//! in many small reads is not copied once per read.
//!
//! Every request method writes its bytes BEFORE it returns, as in TS, and gives a [`Promise`]: the order of the calls is the
//! order on the wire whether or not (and whenever) the promise is awaited.

use super::protocol::{
    GeometryReply, GetImageReply, GetPropertyReply, KeyboardMapping, QueryExtensionReply, QueryPointerReply, SetupInfo, TranslateCoordinatesReply, XAuthData,
    XErrorInfo, XEvent, ExtensionVersion,
};
use bytes::Bytes;
use orq_api_5::api_pkg::DesktopRect;
use rt::events::Emitter;
use rt::stream::Duplex;
use rt::{Error, ErrorClass, Promise, Result};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::rc::Rc;

/// The Unix socket of X display `:<display>`.
pub fn x11_socket_path(display: i64) -> String {
    format!("/tmp/.X11-unix/X{display}")
}

/// The server's error answer to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X11Error {
    /// The X error code (TS `error.code`, a number: read it here, not with `rt::Error::code`).
    pub code: u8,
    pub sequence: u16,
    pub bad_value: u32,
    pub major_opcode: u8,
    pub minor_opcode: u16,
}
impl X11Error {
    pub fn new(info: XErrorInfo) -> Self {
        Self { code: info.code, sequence: info.sequence, bad_value: info.bad_value, major_opcode: info.major_opcode, minor_opcode: info.minor_opcode }
    }
}
impl ErrorClass for X11Error {
    fn name(&self) -> Cow<'static, str> {
        "X11Error".into()
    }
    fn message(&self) -> String {
        format!("X11 error {} (request {}.{}, value 0x{:x})", self.code, self.major_opcode, self.minor_opcode, self.bad_value)
    }
    fn props(&self) -> Map<String, Value> {
        object(json!({
            "code": self.code,
            "sequence": self.sequence,
            "badValue": self.bad_value,
            "majorOpcode": self.major_opcode,
            "minorOpcode": self.minor_opcode,
        }))
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

rt::string_enum! {
    /// How the server refused a connection.
    pub enum X11SetupStatus { Failed = "failed", Authenticate = "authenticate" }
}

/// The server refused the connection (bad or missing authorization, wrong protocol).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11SetupError {
    pub status: X11SetupStatus,
    pub reason: String,
}
impl X11SetupError {
    pub fn new(status: X11SetupStatus, reason: impl Into<String>) -> Self {
        Self { status, reason: reason.into() }
    }
}
impl ErrorClass for X11SetupError {
    fn name(&self) -> Cow<'static, str> {
        "X11SetupError".into()
    }
    fn message(&self) -> String {
        format!("X11 connection refused: {}", if self.reason.is_empty() { self.status.as_str() } else { &self.reason })
    }
    fn props(&self) -> Map<String, Value> {
        object(json!({ "status": self.status, "reason": self.reason }))
    }
}

/// The connection is closed; `cause` is the stream's error, when there was one.
#[derive(Clone, Debug, Default)]
pub struct X11ConnectionClosedError {
    pub cause: Option<Error>,
}
impl X11ConnectionClosedError {
    pub fn new(cause: Option<Error>) -> Self {
        Self { cause }
    }
}
impl ErrorClass for X11ConnectionClosedError {
    fn name(&self) -> Cow<'static, str> {
        "X11ConnectionClosedError".into()
    }
    fn message(&self) -> String {
        match &self.cause {
            Some(cause) => format!("X11 connection closed: {}", cause.message()),
            None => "X11 connection closed".into(),
        }
    }
    fn cause(&self) -> Option<Error> {
        self.cause.clone()
    }
}

/// The server declared a message longer than [`MAX_SERVER_MESSAGE_BYTES`]: the connection is closed instead of buffering it (a
/// VM's X server is not trusted to stay within what this client ever asks for).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X11MessageTooLargeError {
    pub length: i64,
}
impl X11MessageTooLargeError {
    pub fn new(length: i64) -> Self {
        Self { length }
    }
}
impl ErrorClass for X11MessageTooLargeError {
    fn name(&self) -> Cow<'static, str> {
        "X11MessageTooLargeError".into()
    }
    fn message(&self) -> String {
        format!("X11 server sent a {}-byte message (more than {MAX_SERVER_MESSAGE_BYTES} bytes)", self.length)
    }
    fn props(&self) -> Map<String, Value> {
        object(json!({ "length": self.length }))
    }
}

/// The longest reply or event this client accepts (property reads ask for 64 KiB at a time, a screen capture is read in bands
/// that fit).
pub const MAX_SERVER_MESSAGE_BYTES: i64 = 4 * 1024 * 1024;

/// The connection's events, one emitter each: `conn.events.event.on(|event| …)`.
#[derive(Clone, Default)]
pub struct X11ConnectionEvents {
    pub event: Emitter<XEvent>,
    /// An error for a request nobody is waiting on.
    pub protocol_error: Emitter<X11Error>,
    /// The socket closed; the payload is `None` when `close()` was called, else an [`X11ConnectionClosedError`].
    pub close: Emitter<Option<Error>>,
}

#[derive(Clone, Debug)]
pub struct X11ConnectOptions {
    /// Unix socket path, usually `x11_socket_path(display)`.
    pub path: String,
    pub auth: Option<XAuthData>,
    /// Default 5000.
    pub timeout_ms: Option<i64>,
}

/// An open connection, shared as `Rc<X11Connection>`. It lives until its stream closes, whoever still holds it.
pub struct X11Connection {
    pub setup: SetupInfo,
    pub events: X11ConnectionEvents,
    stream: Duplex,
}

impl X11Connection {
    /// Connect to a Unix socket and complete the handshake.
    pub fn connect(options: X11ConnectOptions) -> Promise<Result<Rc<X11Connection>>> {
        let _ = options;
        todo!()
    }

    /// Complete the handshake over an already-open stream (tests use an in-memory duplex). The setup request is written before
    /// this returns; `timeout_ms` defaults to 5000. On a failure the stream is destroyed.
    pub fn handshake(stream: impl Into<Duplex>, auth: Option<&XAuthData>, timeout_ms: Option<i64>) -> Promise<Result<Rc<X11Connection>>> {
        let _ = (stream.into(), auth, timeout_ms);
        todo!()
    }

    /// The first screen's root window (a connection always has one screen or more).
    pub fn root(&self) -> u32 {
        self.setup.screens.first().map_or(0, |screen| screen.root)
    }

    /// True once `close()` was called or the socket closed.
    pub fn is_closed(&self) -> bool {
        todo!()
    }

    /// Close the connection; `close` is emitted with `None` once the stream has closed.
    pub fn close(&self) {
        let _ = &self.stream;
        todo!()
    }

    /// Send a request that has a reply; the whole reply message.
    pub fn request(&self, buf: impl Into<Bytes>) -> Promise<Result<Bytes>> {
        let _ = buf.into();
        todo!()
    }

    /// Send a request without a reply, followed by a sync, resolving once the server processed it without error.
    pub fn request_void(&self, buf: impl Into<Bytes>) -> Promise<Result<()>> {
        let _ = buf.into();
        todo!()
    }

    /// Send a request without a reply and without a sync: it settles once a later reply or error shows the server processed it
    /// (rejecting with its own error), so a `sync()` must follow.
    pub fn post(&self, buf: impl Into<Bytes>) -> Promise<Result<()>> {
        let _ = buf.into();
        todo!()
    }

    /// A round trip (GetInputFocus): resolves once the server has processed every earlier request.
    pub fn sync(&self) -> Promise<Result<()>> {
        todo!()
    }

    /// A new resource id (window, damage, …) from the setup's range; fails when they are used up.
    pub fn allocate_id(&self) -> Result<u32> {
        todo!()
    }

    /// The atom named `name` (TS default for `only_if_exists`: false).
    pub fn intern_atom(&self, name: &str, only_if_exists: bool) -> Promise<Result<u32>> {
        let _ = (name, only_if_exists);
        todo!()
    }

    /// The whole value of a property (reading it in chunks when it is long), or `None` when it does not exist. `type` defaults
    /// to any; values past `max_bytes` (default 1 MiB) are cut off.
    pub fn get_property(self: &Rc<Self>, window: u32, property: u32, r#type: Option<u32>, max_bytes: Option<i64>) -> Promise<Result<Option<GetPropertyReply>>> {
        let _ = (window, property, r#type, max_bytes);
        todo!()
    }

    /// Select the events of `window` to receive.
    pub fn select_input(&self, window: u32, event_mask: u32) -> Promise<Result<()>> {
        let _ = (window, event_mask);
        todo!()
    }

    /// GetGeometry.
    pub fn get_geometry(&self, drawable: u32) -> Promise<Result<GeometryReply>> {
        let _ = drawable;
        todo!()
    }

    /// QueryExtension.
    pub fn query_extension(&self, name: &str) -> Promise<Result<QueryExtensionReply>> {
        let _ = name;
        todo!()
    }

    /// SendEvent. An event that is not 32 bytes is a rejection here (TS throws it at the call).
    pub fn send_event(&self, propagate: bool, destination: u32, event_mask: u32, event: &[u8]) -> Promise<Result<()>> {
        let _ = (propagate, destination, event_mask, event);
        todo!()
    }

    /// QueryPointer.
    pub fn query_pointer(&self, window: u32) -> Promise<Result<QueryPointerReply>> {
        let _ = window;
        todo!()
    }

    /// TranslateCoordinates.
    pub fn translate_coordinates(&self, source: u32, destination: u32, x: i64, y: i64) -> Promise<Result<TranslateCoordinatesReply>> {
        let _ = (source, destination, x, y);
        todo!()
    }

    /// GetImage in ZPixmap format with every plane; the reply must fit [`MAX_SERVER_MESSAGE_BYTES`].
    pub fn get_image(&self, drawable: u32, rect: &DesktopRect) -> Promise<Result<GetImageReply>> {
        let _ = (drawable, rect);
        todo!()
    }

    /// The keysyms of every keycode the server has (`setup.min_keycode` … `setup.max_keycode`).
    pub fn get_keyboard_mapping(&self) -> Promise<Result<KeyboardMapping>> {
        todo!()
    }

    /// The keycodes of the eight modifiers.
    pub fn get_modifier_mapping(&self) -> Promise<Result<Vec<Vec<u8>>>> {
        todo!()
    }

    /// The window owning `selection`, or `NONE`.
    pub fn get_selection_owner(&self, selection: u32) -> Promise<Result<u32>> {
        let _ = selection;
        todo!()
    }

    /// X-Resource QueryVersion.
    pub fn xres_query_version(&self, major_opcode: u8) -> Promise<Result<ExtensionVersion>> {
        let _ = major_opcode;
        todo!()
    }

    /// The pid of the local client owning `xid`, via X-Resource QueryClientIds; `None` if unknown.
    pub fn xres_client_pid(&self, major_opcode: u8, xid: u32) -> Promise<Result<Option<i64>>> {
        let _ = (major_opcode, xid);
        todo!()
    }
}
