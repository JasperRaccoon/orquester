//! `Receiver`: frames coming in.
use crate::deflate::{Extension, Failure};
use crate::sender::{apply_mask, is_valid_status_code};
use crate::websocket::WebSocket;
use bytes::{Bytes, BytesMut};
use rt::promise::after_microtasks;
use rt::stream::{Callback, Writable, WritableOptions};
use rt::Error;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

pub(crate) struct ReceiverOptions {
    pub allow_synchronous_events: bool,
    pub extension: Option<Rc<Extension>>,
    pub is_server: bool,
    pub max_buffered_chunks: usize,
    pub max_fragments: usize,
    pub max_payload: i32,
    pub skip_utf8_validation: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum State {
    Info,
    Length16,
    Length64,
    Mask,
    Data,
}
/// What a step of the loop leads to.
enum Next {
    Go,
    /// It needs more bytes, or the connection is closing.
    Stop,
    Fail(Failure),
    Inflate(Bytes),
    /// An event that waits for its turn of the event loop.
    Defer(Event),
}
enum Event {
    Message(Bytes, bool),
    Ping(Bytes),
    Pong(Bytes),
}
pub(crate) struct Receiver {
    pub writable: Writable,
    /// `_writableState.errorEmitted`.
    pub error_emitted: Cell<bool>,
    parser: Rc<Parser>,
}
struct Parser {
    options: ReceiverOptions,
    /// Whom the events go to, until it closed.
    websocket: RefCell<Option<WebSocket>>,
    buffered: Cell<u64>,
    buffers: RefCell<VecDeque<Bytes>>,
    compressed: Cell<bool>,
    payload_length: Cell<u64>,
    mask: Cell<Option<[u8; 4]>>,
    fragmented: Cell<u8>,
    fin: Cell<bool>,
    opcode: Cell<u8>,
    total_payload_length: Cell<u64>,
    message_length: Cell<u64>,
    fragments: RefCell<Vec<Bytes>>,
    state: Cell<State>,
    max_payload: Cell<i32>,
    status_code: Cell<u16>,
}

/// `createError`.
fn error(name: &'static str, message: String, prefix: bool, status: u16, code: &str) -> Next {
    let message = if prefix { format!("Invalid WebSocket frame: {message}") } else { message };
    Next::Fail(Failure(Error::named(name, message).with_code(code), status))
}
fn invalid(message: impl Into<String>, code: &str) -> Next {
    error("RangeError", message.into(), true, 1002, code)
}
fn too_long() -> Next {
    error("RangeError", "Max payload size exceeded".into(), false, 1009, "WS_ERR_UNSUPPORTED_MESSAGE_LENGTH")
}
fn too_many(what: &str) -> Next {
    error("RangeError", format!("Too many {what}"), false, 1008, "WS_ERR_TOO_MANY_BUFFERED_PARTS")
}
fn invalid_utf8() -> Next {
    error("Error", "invalid UTF-8 sequence".into(), true, 1007, "WS_ERR_INVALID_UTF8")
}

impl Receiver {
    /// Its 'conclude', 'message', 'ping' and 'pong' go to `websocket` until [`Self::silence`].
    pub fn new(options: ReceiverOptions, websocket: WebSocket) -> Self {
        let parser = Rc::new(Parser {
            max_payload: Cell::new(options.max_payload),
            options,
            websocket: RefCell::new(Some(websocket)),
            buffered: Cell::new(0),
            buffers: RefCell::default(),
            compressed: Cell::new(false),
            payload_length: Cell::new(0),
            mask: Cell::new(None),
            fragmented: Cell::new(0),
            fin: Cell::new(false),
            opcode: Cell::new(0),
            total_payload_length: Cell::new(0),
            message_length: Cell::new(0),
            fragments: RefCell::default(),
            state: Cell::new(State::Info),
            status_code: Cell::new(1006),
        });
        let p = parser.clone();
        let writable = Writable::new(WritableOptions::new().write(move |w, chunk, done| p.write(w, chunk, done)));
        Self { writable, error_emitted: Cell::new(false), parser }
    }
    /// What the failure closes the connection with (`err[kStatusCode]`).
    pub fn failed_with(&self) -> u16 {
        self.parser.status_code.get()
    }
    /// `receiver._maxPayload = bytes`.
    pub fn set_max_payload(&self, bytes: i32) {
        self.parser.max_payload.set(bytes);
    }
    /// `removeAllListeners()`.
    pub fn silence(&self) {
        self.parser.websocket.take();
    }
}

impl Parser {
    fn websocket(&self) -> Option<WebSocket> {
        self.websocket.borrow().clone()
    }
    /// `_write`.
    fn write(self: &Rc<Self>, w: &Writable, chunk: Bytes, done: Callback) {
        if self.opcode.get() == 8 && self.state.get() == State::Info {
            return done.ok();
        }
        let most = self.options.max_buffered_chunks;
        if most > 0 && self.buffers.borrow().len() >= most {
            return self.fail(too_many("buffered chunks"), done);
        }
        self.buffered.set(self.buffered.get() + chunk.len() as u64);
        self.buffers.borrow_mut().push_back(chunk);
        self.run(w, done);
    }
    fn fail(&self, next: Next, done: Callback) {
        if let Next::Fail(Failure(error, status)) = next {
            self.status_code.set(status);
            done.err(error);
        }
    }
    /// `consume(n)`: never more than is buffered.
    fn consume(&self, n: usize) -> Bytes {
        self.buffered.set(self.buffered.get() - n as u64);
        let mut buffers = self.buffers.borrow_mut();
        match buffers.front_mut() {
            Some(first) if n < first.len() => return first.split_to(n),
            Some(first) if n == first.len() => return buffers.pop_front().unwrap_or_default(),
            _ => {}
        }
        let mut out = BytesMut::with_capacity(n);
        while out.len() < n {
            let Some(first) = buffers.front_mut() else { break };
            if first.len() <= n - out.len() {
                out.extend_from_slice(first);
                buffers.pop_front();
            } else {
                let part = first.split_to(n - out.len());
                out.extend_from_slice(&part);
            }
        }
        out.freeze()
    }
    fn take<const N: usize>(&self) -> Option<[u8; N]> {
        (self.buffered.get() >= N as u64).then(|| self.consume(N).as_ref().try_into().unwrap_or([0; N]))
    }
    /// `startLoop(cb)`.
    fn run(self: &Rc<Self>, w: &Writable, done: Callback) {
        loop {
            let next = match self.state.get() {
                State::Info => self.info(),
                State::Length16 => self.take().map_or(Next::Stop, |b| self.have_length(u16::from_be_bytes(b).into())),
                State::Length64 => self.take().map_or(Next::Stop, |b| self.length64(u64::from_be_bytes(b))),
                State::Mask => self.take().map_or(Next::Stop, |b| {
                    self.mask.set(Some(b));
                    self.state.set(State::Data);
                    Next::Go
                }),
                State::Data => self.data(w),
            };
            match next {
                Next::Go => {}
                Next::Stop => return done.ok(),
                Next::Fail(_) => return self.fail(next, done),
                Next::Inflate(data) => return self.decompress(w, data, done),
                Next::Defer(event) => return self.defer(w, event, done),
            }
        }
    }
    /// `setImmediate(() => { emit; startLoop(cb) })`.
    fn defer(self: &Rc<Self>, w: &Writable, event: Event, done: Callback) {
        let (this, w) = (self.clone(), w.clone());
        tokio::task::spawn_local(async move {
            after_microtasks(12).await;
            this.go_on(|| {
                this.emit(event);
                this.state.set(State::Info);
                this.run(&w, done);
            });
        });
    }
    /// Goes on with `f`, in a task of its own. When a listener panics there nothing is received any more, so the connection ends
    /// and whoever waits for its close is told.
    fn go_on(&self, f: impl FnOnce()) {
        if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
            if let Some(ws) = self.websocket() {
                ws.terminate();
            }
            resume_unwind(panic);
        }
    }
    fn emit(&self, event: Event) {
        let Some(ws) = self.websocket() else { return };
        match event {
            Event::Message(data, binary) => ws.receiver_message(data, binary),
            Event::Ping(data) => ws.receiver_ping(data),
            Event::Pong(data) => ws.receiver_pong(data),
        }
    }
    /// The event now, or in its turn with `allowSynchronousEvents: false`.
    fn event(&self, event: Event, now: bool) -> Next {
        if !now {
            return Next::Defer(event);
        }
        self.emit(event);
        self.state.set(State::Info);
        Next::Go
    }
    /// `getInfo`.
    fn info(&self) -> Next {
        let Some([first, second]) = self.take() else { return Next::Stop };
        if first & 0x30 != 0 {
            return invalid("RSV2 and RSV3 must be clear", "WS_ERR_UNEXPECTED_RSV_2_3");
        }
        let compressed = first & 0x40 != 0;
        let rsv1 = || invalid("RSV1 must be clear", "WS_ERR_UNEXPECTED_RSV_1");
        let opcode = |n: u8| invalid(format!("invalid opcode {n}"), "WS_ERR_INVALID_OPCODE");
        if compressed && self.options.extension.is_none() {
            return rsv1();
        }
        let fin = first & 0x80 != 0;
        let length = second & 0x7f;
        self.fin.set(fin);
        self.opcode.set(first & 0x0f);
        self.payload_length.set(length.into());
        match self.opcode.get() {
            0 if compressed => return rsv1(),
            0 if self.fragmented.get() == 0 => return opcode(0),
            0 => self.opcode.set(self.fragmented.get()),
            n @ (1 | 2) if self.fragmented.get() != 0 => return opcode(n),
            1 | 2 => self.compressed.set(compressed),
            n @ 8..=10 => {
                if !fin {
                    return invalid("FIN must be set", "WS_ERR_EXPECTED_FIN");
                }
                if compressed {
                    return rsv1();
                }
                if length > 125 || (n == 8 && length == 1) {
                    return invalid(format!("invalid payload length {length}"), "WS_ERR_INVALID_CONTROL_PAYLOAD_LENGTH");
                }
            }
            n => return opcode(n),
        }
        if !fin && self.fragmented.get() == 0 {
            self.fragmented.set(self.opcode.get());
        }
        let masked = second & 0x80 != 0;
        if self.options.is_server && !masked {
            return invalid("MASK must be set", "WS_ERR_EXPECTED_MASK");
        }
        if !self.options.is_server && masked {
            return invalid("MASK must be clear", "WS_ERR_UNEXPECTED_MASK");
        }
        match length {
            126 => self.state.set(State::Length16),
            127 => self.state.set(State::Length64),
            _ => return self.have_length(length.into()),
        }
        Next::Go
    }
    /// `getPayloadLength64`.
    fn length64(&self, length: u64) -> Next {
        if length >= 1 << 53 {
            let message = "Unsupported WebSocket frame: payload length > 2^53 - 1".into();
            return error("RangeError", message, false, 1009, "WS_ERR_UNSUPPORTED_DATA_PAYLOAD_LENGTH");
        }
        self.have_length(length)
    }
    /// `haveLength`.
    fn have_length(&self, length: u64) -> Next {
        self.payload_length.set(length);
        if length > 0 && self.opcode.get() < 8 {
            self.total_payload_length.set(self.total_payload_length.get() + length);
            if self.exceeds(self.total_payload_length.get()) {
                return too_long();
            }
        }
        self.state.set(if self.options.is_server { State::Mask } else { State::Data });
        Next::Go
    }
    fn exceeds(&self, length: u64) -> bool {
        let most = self.max_payload.get();
        most > 0 && length > most as u64
    }
    /// `getData`.
    fn data(&self, w: &Writable) -> Next {
        let length = self.payload_length.get();
        let mut data = Bytes::new();
        if length > 0 {
            if self.buffered.get() < length {
                return Next::Stop;
            }
            data = self.consume(length as usize);
            if let Some(mask) = self.mask.get().filter(|_| self.options.is_server) {
                let mut plain = data.try_into_mut().unwrap_or_else(|d| BytesMut::from(&d[..]));
                apply_mask(&mut plain, mask);
                data = plain.freeze();
            }
        }
        if self.opcode.get() > 7 {
            return self.control_message(w, data);
        }
        if self.compressed.get() {
            return Next::Inflate(data);
        }
        if !data.is_empty() {
            if self.too_fragmented() {
                return too_many("message fragments");
            }
            self.message_length.set(self.total_payload_length.get());
            self.fragments.borrow_mut().push(data);
        }
        self.data_message(self.options.allow_synchronous_events)
    }
    fn too_fragmented(&self) -> bool {
        let most = self.options.max_fragments;
        most > 0 && self.fragments.borrow().len() >= most
    }
    /// `decompress(data, cb)`.
    fn decompress(self: &Rc<Self>, w: &Writable, data: Bytes, done: Callback) {
        let Some(extension) = self.options.extension.clone() else { return done.ok() };
        let (this, w) = (self.clone(), w.clone());
        extension.decompress(data, self.fin.get(), move |inflated| {
            this.go_on(|| {
                let next = match inflated {
                    Err(failure) => Next::Fail(failure),
                    Ok(data) => this.inflated(data),
                };
                match next {
                    Next::Fail(_) => this.fail(next, done),
                    Next::Defer(event) => this.defer(&w, event, done),
                    _ => this.run(&w, done),
                }
            });
        });
    }
    fn inflated(&self, data: Bytes) -> Next {
        if !data.is_empty() {
            self.message_length.set(self.message_length.get() + data.len() as u64);
            if self.exceeds(self.message_length.get()) {
                return too_long();
            }
            if self.too_fragmented() {
                return too_many("message fragments");
            }
            self.fragments.borrow_mut().push(data);
        }
        // A text that was compressed already waited: it goes at once.
        self.data_message(self.options.allow_synchronous_events || self.opcode.get() == 1)
    }
    /// `dataMessage`.
    fn data_message(&self, now: bool) -> Next {
        self.state.set(State::Info);
        if !self.fin.get() {
            return Next::Go;
        }
        self.total_payload_length.set(0);
        self.message_length.set(0);
        self.fragmented.set(0);
        let mut fragments = self.fragments.take();
        let data = if fragments.len() == 1 { fragments.swap_remove(0) } else { fragments.concat().into() };
        let binary = self.opcode.get() == 2;
        if !binary && !self.options.skip_utf8_validation && std::str::from_utf8(&data).is_err() {
            return invalid_utf8();
        }
        self.event(Event::Message(data, binary), now)
    }
    /// `controlMessage`.
    fn control_message(&self, w: &Writable, data: Bytes) -> Next {
        match self.opcode.get() {
            8 => {
                let [a, b, ..] = data[..] else {
                    self.conclude(w, 1005, data);
                    return Next::Stop;
                };
                let (code, reason) = (u16::from_be_bytes([a, b]), data.slice(2..));
                if !is_valid_status_code(code) {
                    return invalid(format!("invalid status code {code}"), "WS_ERR_INVALID_CLOSE_CODE");
                }
                if !self.options.skip_utf8_validation && std::str::from_utf8(&reason).is_err() {
                    return invalid_utf8();
                }
                self.conclude(w, code, reason);
                Next::Stop
            }
            9 => self.event(Event::Ping(data), self.options.allow_synchronous_events),
            _ => self.event(Event::Pong(data), self.options.allow_synchronous_events),
        }
    }
    fn conclude(&self, w: &Writable, code: u16, reason: Bytes) {
        if let Some(ws) = self.websocket() {
            ws.receiver_conclude(code, reason);
        }
        w.end();
        self.state.set(State::Info);
    }
}
