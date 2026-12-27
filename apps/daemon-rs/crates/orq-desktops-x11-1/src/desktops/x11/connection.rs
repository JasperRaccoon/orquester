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
    ANY_PROPERTY_TYPE, ExtensionVersion, GeometryReply, GetImageReply, GetPropertyReply, KeyboardMapping, QueryExtensionReply, QueryPointerReply,
    ServerMessage, SetupInfo, SetupResponse, TranslateCoordinatesReply, XAuthData, XErrorInfo, XEvent, decode_get_geometry_reply, decode_get_image_reply,
    decode_get_keyboard_mapping_reply, decode_get_modifier_mapping_reply, decode_get_property_reply, decode_get_selection_owner_reply,
    decode_intern_atom_reply, decode_query_extension_reply, decode_query_pointer_reply, decode_server_message, decode_setup_response,
    decode_translate_coordinates_reply, encode_get_geometry, encode_get_image, encode_get_input_focus, encode_get_keyboard_mapping,
    encode_get_modifier_mapping, encode_get_property, encode_get_selection_owner, encode_intern_atom, encode_query_extension, encode_query_pointer,
    encode_select_input, encode_send_event, encode_setup_request, encode_translate_coordinates, image_format, server_message_length, setup_response_length,
};
use super::xres::{
    XResClientIdSpec, decode_x_res_query_client_ids_reply, decode_x_res_query_version_reply, encode_x_res_query_client_ids, encode_x_res_query_version,
    pid_from_client_ids, x_res_client_id_mask,
};
use bytes::{Bytes, BytesMut};
use orq_api_5::api_pkg::DesktopRect;
use rt::events::{Emitter, Subscription};
use rt::stream::Duplex;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, ErrorClass, Promise, Result};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

const DEFAULT_CONNECT_TIMEOUT_MS: i64 = 5_000;
/// GetProperty chunk size in 32-bit units (64 KiB).
const PROPERTY_CHUNK_LONGS: u32 = 16_384;
const DEFAULT_PROPERTY_MAX_BYTES: i64 = 1 << 20;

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

/// A request the server has not answered for yet.
enum Pending {
    Reply(Deferred<Result<Bytes>>),
    Void(Deferred<Result<()>>),
}
impl Pending {
    fn reject(self, error: Error) {
        match self {
            Self::Reply(done) => done.reject(error),
            Self::Void(done) => done.reject(error),
        };
    }
}

fn refused<T: Clone>(error: impl Into<Error>) -> Promise<Result<T>> {
    Promise::resolved(Err(error.into()))
}

/// The setup exchange, until it settles `done`.
struct Handshake {
    stream: Duplex,
    done: Deferred<Result<Rc<X11Connection>>>,
    buffered: RefCell<BytesMut>,
    listeners: RefCell<Vec<Subscription>>,
    timer: RefCell<Option<Timer>>,
}
impl Handshake {
    fn cleanup(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        self.listeners.take().iter().for_each(Subscription::off);
    }
    fn fail(&self, error: Error) {
        self.cleanup();
        self.stream.destroy();
        self.done.reject(error);
    }
    fn on_data(&self, chunk: &Bytes) {
        let whole = {
            let mut buffered = self.buffered.borrow_mut();
            buffered.extend_from_slice(chunk);
            if buffered.len() < 8 {
                return;
            }
            let total = setup_response_length(&buffered);
            if buffered.len() < total {
                return;
            }
            buffered.split_to(total)
        };
        let setup = match decode_setup_response(&whole) {
            Ok(SetupResponse::Success(setup)) => setup,
            Ok(SetupResponse::Failed { reason }) => return self.fail(X11SetupError::new(X11SetupStatus::Failed, reason).into()),
            Ok(SetupResponse::Authenticate { reason }) => return self.fail(X11SetupError::new(X11SetupStatus::Authenticate, reason).into()),
            Err(e) => return self.fail(e),
        };
        if setup.screens.is_empty() {
            return self.fail(Error::new("X11 server reported no screens"));
        }
        self.cleanup();
        self.stream.pause();
        let connection = X11Connection::new(self.stream.clone(), setup);
        connection.on_data(self.buffered.take().freeze());
        self.stream.resume();
        self.done.resolve(Ok(connection));
    }
}

/// An open connection, shared as `Rc<X11Connection>`. It lives until its stream closes, whoever still holds it.
pub struct X11Connection {
    pub setup: SetupInfo,
    pub events: X11ConnectionEvents,
    stream: Duplex,
    sequence: Cell<i64>,
    pending: RefCell<BTreeMap<i64, Pending>>,
    /// Received bytes not yet dispatched, in arrival order.
    chunks: RefCell<VecDeque<Bytes>>,
    buffered_bytes: Cell<usize>,
    closed: Cell<bool>,
    closed_by_us: Cell<bool>,
    next_resource_id: Cell<i64>,
}

impl X11Connection {
    fn new(stream: Duplex, setup: SetupInfo) -> Rc<Self> {
        let this = Rc::new(Self {
            setup,
            events: X11ConnectionEvents::default(),
            stream: stream.clone(),
            sequence: Cell::new(0),
            pending: RefCell::default(),
            chunks: RefCell::default(),
            buffered_bytes: Cell::new(0),
            closed: Cell::new(false),
            closed_by_us: Cell::new(false),
            next_resource_id: Cell::new(1),
        });
        // The stream's listeners hold the connection until the stream has closed.
        let conn = this.clone();
        stream.on_data(move |chunk| conn.on_data(chunk.clone()));
        let stream_error: Rc<RefCell<Option<Error>>> = Rc::default();
        let failed = stream_error.clone();
        stream.on_error(move |error| *failed.borrow_mut() = Some(error.clone()));
        let conn = this.clone();
        stream.on_close(move || conn.on_close(stream_error.borrow().clone()));
        this
    }

    /// Connect to a Unix socket and complete the handshake.
    pub fn connect(options: X11ConnectOptions) -> Promise<Result<Rc<X11Connection>>> {
        let socket = rt::net::create_connection(options.path);
        Self::handshake(socket, options.auth.as_ref(), options.timeout_ms)
    }

    /// Complete the handshake over an already-open stream (tests use an in-memory duplex). The setup request is written before
    /// this returns; `timeout_ms` defaults to 5000. On a failure the stream is destroyed.
    pub fn handshake(stream: impl Into<Duplex>, auth: Option<&XAuthData>, timeout_ms: Option<i64>) -> Promise<Result<Rc<X11Connection>>> {
        let stream: Duplex = stream.into();
        let timeout_ms = timeout_ms.unwrap_or(DEFAULT_CONNECT_TIMEOUT_MS);
        let shake = Rc::new(Handshake { stream: stream.clone(), done: Deferred::new(), buffered: RefCell::default(), listeners: RefCell::default(), timer: RefCell::default() });
        let late = shake.clone();
        let timer = set_timeout(timeout_ms, move || late.fail(Error::new(format!("X11 connection timed out after {timeout_ms} ms"))));
        *shake.timer.borrow_mut() = Some(timer);
        let (data, error, close) = (shake.clone(), shake.clone(), shake.clone());
        *shake.listeners.borrow_mut() = vec![
            stream.on_data(move |chunk| data.on_data(chunk)),
            stream.on_error(move |e| error.fail(e.clone())),
            stream.on_close(move || close.fail(X11ConnectionClosedError::new(None).into())),
        ];
        stream.write(encode_setup_request(auth));
        shake.done.promise()
    }

    /// The first screen's root window (a connection always has one screen or more).
    pub fn root(&self) -> u32 {
        self.setup.screens.first().map_or(0, |screen| screen.root)
    }

    /// True once `close()` was called or the socket closed.
    pub fn is_closed(&self) -> bool {
        self.closed.get() || self.closed_by_us.get()
    }

    /// Close the connection; `close` is emitted with `None` once the stream has closed.
    pub fn close(&self) {
        if self.closed.get() {
            return;
        }
        self.closed_by_us.set(true);
        self.stream.destroy();
    }

    /// Send a request that has a reply; the whole reply message.
    pub fn request(&self, buf: impl Into<Bytes>) -> Promise<Result<Bytes>> {
        if self.is_closed() {
            return refused(X11ConnectionClosedError::new(None));
        }
        let done = Deferred::new();
        let sequence = self.send(buf.into());
        self.pending.borrow_mut().insert(sequence, Pending::Reply(done.clone()));
        done.promise()
    }

    /// Send a request without a reply, followed by a sync, resolving once the server processed it without error.
    pub fn request_void(&self, buf: impl Into<Bytes>) -> Promise<Result<()>> {
        let done = self.post(buf);
        // The sync's own outcome is irrelevant: a close rejects `done` too.
        self.sync().detach();
        done
    }

    /// Send a request without a reply and without a sync: it settles once a later reply or error shows the server processed it
    /// (rejecting with its own error), so a `sync()` must follow.
    pub fn post(&self, buf: impl Into<Bytes>) -> Promise<Result<()>> {
        if self.is_closed() {
            return refused(X11ConnectionClosedError::new(None));
        }
        let done = Deferred::new();
        let sequence = self.send(buf.into());
        self.pending.borrow_mut().insert(sequence, Pending::Void(done.clone()));
        done.promise()
    }

    /// A round trip (GetInputFocus): resolves once the server has processed every earlier request.
    pub fn sync(&self) -> Promise<Result<()>> {
        self.ask(encode_get_input_focus(), |_| Ok(()))
    }

    /// A new resource id (window, damage, …) from the setup's range; fails when they are used up.
    pub fn allocate_id(&self) -> Result<u32> {
        let mask = self.setup.resource_id_mask.cast_signed();
        let step = i64::from(mask & mask.wrapping_neg());
        let product = self.next_resource_id.get() * step;
        let id = product as i32 & mask;
        if id == 0 || product > i64::from(self.setup.resource_id_mask) {
            return Err(Error::new("X11 resource ids exhausted"));
        }
        self.next_resource_id.set(self.next_resource_id.get() + 1);
        Ok(self.setup.resource_id_base | id.cast_unsigned())
    }

    /// The atom named `name` (TS default for `only_if_exists`: false).
    pub fn intern_atom(&self, name: &str, only_if_exists: bool) -> Promise<Result<u32>> {
        self.ask(encode_intern_atom(name, only_if_exists), |reply| Ok(decode_intern_atom_reply(reply)))
    }

    /// The whole value of a property (reading it in chunks when it is long), or `None` when it does not exist. `type` defaults
    /// to any; values past `max_bytes` (default 1 MiB) are cut off.
    pub fn get_property(self: &Rc<Self>, window: u32, property: u32, r#type: Option<u32>, max_bytes: Option<i64>) -> Promise<Result<Option<GetPropertyReply>>> {
        let r#type = r#type.unwrap_or(ANY_PROPERTY_TYPE);
        let max_bytes = max_bytes.unwrap_or(DEFAULT_PROPERTY_MAX_BYTES);
        let this = self.clone();
        rt::spawn(async move {
            let mut value = BytesMut::new();
            loop {
                // Every chunk but the last is a whole number of longs.
                let long_offset = (value.len() / 4) as u32;
                let reply = this.request(encode_get_property(window, property, r#type, long_offset, PROPERTY_CHUNK_LONGS, false)).await?;
                let reply = decode_get_property_reply(&reply);
                if reply.r#type == 0 {
                    return Ok(None);
                }
                value.extend_from_slice(&reply.value);
                if reply.bytes_after == 0 || reply.value.is_empty() || value.len() as i64 >= max_bytes {
                    value.truncate(usize::try_from(max_bytes).unwrap_or(0));
                    return Ok(Some(GetPropertyReply { bytes_after: 0, value: value.freeze(), ..reply }));
                }
            }
        })
    }

    /// Select the events of `window` to receive.
    pub fn select_input(&self, window: u32, event_mask: u32) -> Promise<Result<()>> {
        self.request_void(encode_select_input(window, event_mask))
    }

    /// GetGeometry.
    pub fn get_geometry(&self, drawable: u32) -> Promise<Result<GeometryReply>> {
        self.ask(encode_get_geometry(drawable), |reply| Ok(decode_get_geometry_reply(reply)))
    }

    /// QueryExtension.
    pub fn query_extension(&self, name: &str) -> Promise<Result<QueryExtensionReply>> {
        self.ask(encode_query_extension(name), |reply| Ok(decode_query_extension_reply(reply)))
    }

    /// SendEvent. An event that is not 32 bytes is a rejection here (TS throws it at the call).
    pub fn send_event(&self, propagate: bool, destination: u32, event_mask: u32, event: &[u8]) -> Promise<Result<()>> {
        match encode_send_event(propagate, destination, event_mask, event) {
            Ok(request) => self.request_void(request),
            Err(e) => refused(e),
        }
    }

    /// QueryPointer.
    pub fn query_pointer(&self, window: u32) -> Promise<Result<QueryPointerReply>> {
        self.ask(encode_query_pointer(window), |reply| Ok(decode_query_pointer_reply(reply)))
    }

    /// TranslateCoordinates.
    pub fn translate_coordinates(&self, source: u32, destination: u32, x: i64, y: i64) -> Promise<Result<TranslateCoordinatesReply>> {
        self.try_ask(encode_translate_coordinates(source, destination, x, y), |reply| Ok(decode_translate_coordinates_reply(reply)))
    }

    /// GetImage in ZPixmap format with every plane; the reply must fit [`MAX_SERVER_MESSAGE_BYTES`].
    pub fn get_image(&self, drawable: u32, rect: &DesktopRect) -> Promise<Result<GetImageReply>> {
        self.try_ask(encode_get_image(image_format::Z_PIXMAP, drawable, rect, None), |reply| Ok(decode_get_image_reply(reply)))
    }

    /// The keysyms of every keycode the server has (`setup.min_keycode` … `setup.max_keycode`).
    pub fn get_keyboard_mapping(&self) -> Promise<Result<KeyboardMapping>> {
        let (min, max) = (self.setup.min_keycode, self.setup.max_keycode);
        self.try_ask(encode_get_keyboard_mapping(min, i64::from(max) - i64::from(min) + 1), |reply| decode_get_keyboard_mapping_reply(reply))
    }

    /// The keycodes of the eight modifiers.
    pub fn get_modifier_mapping(&self) -> Promise<Result<Vec<Vec<u8>>>> {
        self.ask(encode_get_modifier_mapping(), |reply| decode_get_modifier_mapping_reply(reply))
    }

    /// The window owning `selection`, or `NONE`.
    pub fn get_selection_owner(&self, selection: u32) -> Promise<Result<u32>> {
        self.ask(encode_get_selection_owner(selection), |reply| Ok(decode_get_selection_owner_reply(reply)))
    }

    /// X-Resource QueryVersion.
    pub fn xres_query_version(&self, major_opcode: u8) -> Promise<Result<ExtensionVersion>> {
        self.ask(encode_x_res_query_version(major_opcode, None), |reply| Ok(decode_x_res_query_version_reply(reply)))
    }

    /// The pid of the local client owning `xid`, via X-Resource QueryClientIds; `None` if unknown.
    pub fn xres_client_pid(&self, major_opcode: u8, xid: u32) -> Promise<Result<Option<i64>>> {
        let spec = XResClientIdSpec { client: xid, mask: x_res_client_id_mask::LOCAL_CLIENT_PID };
        self.ask(encode_x_res_query_client_ids(major_opcode, &[spec]), |reply| Ok(pid_from_client_ids(&decode_x_res_query_client_ids_reply(reply)?)))
    }

    /// Sends a request now; its decoded reply.
    fn ask<T: Clone + 'static>(&self, request: Vec<u8>, decode: impl FnOnce(&Bytes) -> Result<T> + 'static) -> Promise<Result<T>> {
        let reply = self.request(request);
        rt::spawn(async move { decode(&reply.await?) })
    }
    fn try_ask<T: Clone + 'static>(&self, request: Result<Vec<u8>>, decode: impl FnOnce(&Bytes) -> Result<T> + 'static) -> Promise<Result<T>> {
        match request {
            Ok(request) => self.ask(request, decode),
            Err(e) => refused(e),
        }
    }

    fn send(&self, buf: Bytes) -> i64 {
        let sequence = self.sequence.get() + 1;
        self.sequence.set(sequence);
        self.stream.write(buf);
        sequence
    }

    /// The full sequence number of the most recent request whose low 16 bits are `low`.
    fn widen(&self, low: u16) -> i64 {
        let sequence = self.sequence.get();
        sequence - ((sequence - i64::from(low)) & 0xffff)
    }

    fn on_data(&self, chunk: Bytes) {
        if chunk.is_empty() {
            return;
        }
        self.buffered_bytes.set(self.buffered_bytes.get() + chunk.len());
        self.chunks.borrow_mut().push_back(chunk);
        while self.buffered_bytes.get() >= 32 {
            let Some(length) = self.next_length() else { return };
            if length > MAX_SERVER_MESSAGE_BYTES {
                self.chunks.borrow_mut().clear();
                self.buffered_bytes.set(0);
                self.stream.destroy_with(X11MessageTooLargeError::new(length).into());
                return;
            }
            let length = length as usize;
            if self.buffered_bytes.get() < length {
                return;
            }
            self.dispatch(self.take(length));
            if self.closed.get() {
                return;
            }
        }
    }

    /// The length of the first buffered message. Its 32-byte header may straddle reads: just the leading chunks it covers are
    /// joined.
    fn next_length(&self) -> Option<i64> {
        let mut chunks = self.chunks.borrow_mut();
        while chunks.front()?.len() < 32 {
            let (first, second) = (chunks.pop_front()?, chunks.pop_front()?);
            chunks.push_front([first, second].concat().into());
        }
        server_message_length(chunks.front()?)
    }

    /// The next `length` buffered bytes: a view when one chunk holds them, else one join.
    fn take(&self, length: usize) -> Bytes {
        self.buffered_bytes.set(self.buffered_bytes.get() - length);
        let mut chunks = self.chunks.borrow_mut();
        let mut next = |needed: usize| match chunks.front_mut() {
            Some(head) if head.len() > needed => head.split_to(needed),
            _ => chunks.pop_front().unwrap_or_default(),
        };
        let first = next(length);
        if first.len() == length {
            return first;
        }
        let mut joined = BytesMut::with_capacity(length);
        joined.extend_from_slice(&first);
        while joined.len() < length {
            let part = next(length - joined.len());
            if part.is_empty() {
                break;
            }
            joined.extend_from_slice(&part);
        }
        joined.freeze()
    }

    fn dispatch(&self, buf: Bytes) {
        let (low, answer) = match decode_server_message(&buf) {
            ServerMessage::Event(event) => {
                self.events.event.emit(&event);
                return;
            }
            ServerMessage::Reply { sequence, data } => (sequence, Ok(data)),
            ServerMessage::Error(info) => (info.sequence, Err(X11Error::new(info))),
        };
        let sequence = self.widen(low);
        // Everything sent before this sequence has been processed: void requests without an error succeeded.
        let (earlier, pending) = {
            let mut waiting = self.pending.borrow_mut();
            let from_here = waiting.split_off(&sequence);
            let earlier = std::mem::replace(&mut *waiting, from_here);
            (earlier, waiting.remove(&sequence))
        };
        for (seq, pending) in earlier {
            match pending {
                Pending::Void(done) => {
                    done.resolve(Ok(()));
                }
                Pending::Reply(done) => {
                    done.reject(Error::new(format!("X11 request {seq} got no reply")));
                }
            }
        }
        match (answer, pending) {
            (Err(error), None) => {
                self.events.protocol_error.emit(&error);
            }
            (Err(error), Some(pending)) => pending.reject(error.into()),
            (Ok(_), None) => {}
            (Ok(data), Some(Pending::Reply(done))) => {
                done.resolve(Ok(data));
            }
            (Ok(_), Some(Pending::Void(done))) => {
                done.resolve(Ok(()));
            }
        }
    }

    fn on_close(&self, stream_error: Option<Error>) {
        if self.closed.replace(true) {
            return;
        }
        let error: Error = X11ConnectionClosedError::new(stream_error).into();
        for pending in self.pending.take().into_values() {
            pending.reject(error.clone());
        }
        self.events.close.emit(&if self.closed_by_us.get() { None } else { Some(error) });
    }
}

#[cfg(test)]
#[path = "connection_test.rs"]
mod connection_test;
