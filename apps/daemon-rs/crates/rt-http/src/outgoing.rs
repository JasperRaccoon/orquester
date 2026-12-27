//! `http.OutgoingMessage` (`_http_outgoing.js`): what a server's response and a client's request share.
//! Header text, framing, corking and the order of events are Node's.
use crate::client::ClientRequest;
use crate::common::*;
use crate::incoming::IncomingMessage;
use crate::socket::Socket;
use indexmap::IndexMap;
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, Result, next_tick};
use rt_fs::stream::{AnyStream, Bytes, Callback, Event, IntoChunk, LegacyWritable, Stream, WeakStream, Writable, default_high_water_mark};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// How a string becomes bytes together with a header written in front of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Text {
    Bytes,
    Utf8,
    Latin1,
}
type Done = Option<Callback>;
type Tap = Rc<dyn Fn(&Bytes)>;

/// `outgoingData += …`, for the server that counts what waits.
type OnPending = Rc<dyn Fn(i64)>;
/// `kOutHeaders`: by lower-case name, the name as given and its value.
type OutHeaders = IndexMap<String, (String, HeaderValue)>;
pub(crate) struct Out {
    this: RefCell<Option<WeakStream<Writable>>>,
    output: RefCell<Vec<(Bytes, Done)>>,
    pub output_size: Cell<usize>,
    pub destroyed: Cell<bool>,
    pub last: Cell<bool>,
    pub chunked: Cell<bool>,
    pub should_keep_alive: Cell<bool>,
    pub max_requests_reached: Cell<bool>,
    default_keep_alive: Cell<bool>,
    pub use_chunked_by_default: Cell<bool>,
    pub send_date: Cell<bool>,
    removed_connection: Cell<bool>,
    removed_length: Cell<bool>,
    removed_te: Cell<bool>,
    pub strict_length: Cell<bool>,
    bytes_written: Cell<usize>,
    content_length: Cell<Option<f64>>,
    pub has_body: Cell<bool>,
    trailer: RefCell<String>,
    pub need_drain: Cell<bool>,
    pub finished: Cell<bool>,
    header_sent: Cell<bool>,
    corked: Cell<i32>,
    chunks: RefCell<Vec<(Bytes, Text, Done)>>,
    chunks_length: Cell<usize>,
    pub closed: Cell<bool>,
    socket: RefCell<Option<Socket>>,
    header: RefCell<Option<Rc<str>>>,
    pub out_headers: RefCell<Option<OutHeaders>>,
    pub keep_alive_timeout: Cell<i64>,
    pub max_requests_per_socket: Cell<i64>,
    pub on_pending_data: RefCell<Option<OnPending>>,
    /// `resOnFinish`: the server's own, which runs even for a message destroyed before its turn.
    pub on_done: RefCell<Option<Box<dyn FnOnce()>>>,
    /// `onServerResponseClose` on the socket.
    pub on_socket_close: RefCell<Option<Subscription>>,
    errored: RefCell<Option<Error>>,
    writable_finished: Cell<bool>,
    end_callbacks: RefCell<Vec<Callback>>,
    flush_error: RefCell<Option<Error>>,
    hwm: usize,
    pub reject_body: Cell<bool>,
    pub on_socket: Emitter<Socket>,
    pub on_timeout: Emitter<()>,
    // A server's response.
    pub response: bool,
    pub status_code: Cell<i64>,
    pub status_message: RefCell<Option<String>>,
    pub sent100: Cell<bool>,
    pub expect_continue: Cell<bool>,
    pub req: RefCell<Option<IncomingMessage>>,
    /// Where `inject` keeps the body.
    pub tap: RefCell<Option<Tap>>,
    // A client's request.
    pub client: RefCell<Option<Rc<crate::client::Part>>>,
}

/// `http.OutgoingMessage`. It derefs to a [`Writable`], so `pipe`, `pipeline` and `finished` take it and
/// `on_finish`, `on_close`, `on_drain`, `on_error` are there. A `write` or `end` that JS would throw from (a
/// status code out of range, …) destroys the message with that error; `write_head` and `set_header` answer it.
#[derive(Clone)]
pub struct OutgoingMessage {
    w: Writable,
    pub(crate) o: Rc<Out>,
}
impl Deref for OutgoingMessage {
    type Target = Writable;
    fn deref(&self) -> &Writable {
        &self.w
    }
}
impl AnyStream for OutgoingMessage {
    fn stream(&self) -> Stream {
        self.w.stream()
    }
}
impl std::fmt::Debug for OutgoingMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutgoingMessage")
    }
}

struct Hook(Rc<Out>);
impl Hook {
    fn message(&self) -> Option<OutgoingMessage> {
        OutgoingMessage::of(&self.0)
    }
}
impl LegacyWritable for Hook {
    fn write(&self, chunk: Bytes, done: Done) -> bool {
        self.message().is_some_and(|m| m.write_or_fail(chunk, Text::Bytes, done))
    }
    fn end(&self, chunk: Option<Bytes>, done: Done) {
        if let Some(m) = self.message() {
            m.end_or_fail(chunk.map(|c| (c, Text::Bytes)), done);
        }
    }
    fn destroy(&self, error: Option<Error>) {
        if let Some(m) = self.message() {
            m.destroy_now(error);
        }
    }
    fn abort(&self, error: Option<Error>) {
        match self.message().map(|m| (m.client(), m)) {
            Some((Some(c), _)) => c.abort(),
            Some((None, m)) => m.destroy_now(error),
            None => {}
        }
    }
    fn will_emit_close(&self) -> bool {
        self.0.response
    }
    fn cork(&self) {
        if let Some(m) = self.message() {
            m.cork_now();
        }
    }
    fn uncork(&self) {
        if let Some(m) = self.message() {
            m.uncork_now();
        }
    }
    fn destroyed(&self) -> bool {
        self.0.destroyed.get()
    }
    fn closed(&self) -> bool {
        self.0.closed.get()
    }
    fn errored(&self) -> Option<Error> {
        self.0.errored.borrow().clone()
    }
    fn writable(&self) -> bool {
        true
    }
    fn writable_ended(&self) -> bool {
        self.0.finished.get()
    }
    fn writable_finished(&self) -> bool {
        self.0.writable_finished.get()
    }
    fn writable_need_drain(&self) -> bool {
        !self.0.destroyed.get() && !self.0.finished.get() && self.0.need_drain.get()
    }
    fn writable_length(&self) -> usize {
        self.0.length()
    }
    fn writable_high_water_mark(&self) -> usize {
        self.0.high_water_mark()
    }
}
impl Out {
    fn length(&self) -> usize {
        let mut buffered = self.chunks_length.get();
        if buffered != 0 {
            buffered += format!("{buffered:x}").len() + 4;
            if !self.header_sent.get() {
                buffered += self.header.borrow().as_ref().map_or(0, |h| h.encode_utf16().count());
            }
        }
        self.output_size.get() + buffered + self.socket.borrow().as_ref().map_or(0, |s| s.writable_length())
    }
    fn high_water_mark(&self) -> usize {
        self.socket.borrow().as_ref().map_or(self.hwm, |s| s.writable_high_water_mark())
    }
}
/// `/(?:^|\W)word(?:$|\W)/i`.
pub(crate) fn has_word(value: &str, word: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    value.match_indices(word).any(|(i, _)| !is_word(value[..i].chars().next_back()) && !is_word(value[i + word.len()..].chars().next()))
}

#[derive(Default)]
struct Seen {
    connection: bool,
    length: bool,
    te: bool,
    date: bool,
    expect: bool,
    trailer: bool,
    header: String,
}

impl OutgoingMessage {
    pub(crate) fn new(response: bool, high_water_mark: Option<usize>) -> Self {
        let o = Rc::new(Out {
            this: RefCell::default(),
            output: RefCell::default(),
            output_size: Cell::new(0),
            destroyed: Cell::new(false),
            last: Cell::new(false),
            chunked: Cell::new(false),
            should_keep_alive: Cell::new(true),
            max_requests_reached: Cell::new(false),
            default_keep_alive: Cell::new(true),
            use_chunked_by_default: Cell::new(true),
            send_date: Cell::new(false),
            removed_connection: Cell::new(false),
            removed_length: Cell::new(false),
            removed_te: Cell::new(false),
            strict_length: Cell::new(false),
            bytes_written: Cell::new(0),
            content_length: Cell::new(None),
            has_body: Cell::new(true),
            trailer: RefCell::default(),
            need_drain: Cell::new(false),
            finished: Cell::new(false),
            header_sent: Cell::new(false),
            corked: Cell::new(0),
            chunks: RefCell::default(),
            chunks_length: Cell::new(0),
            closed: Cell::new(false),
            socket: RefCell::default(),
            header: RefCell::default(),
            out_headers: RefCell::default(),
            keep_alive_timeout: Cell::new(0),
            max_requests_per_socket: Cell::new(0),
            on_pending_data: RefCell::default(),
            on_done: RefCell::default(),
            on_socket_close: RefCell::default(),
            errored: RefCell::default(),
            writable_finished: Cell::new(false),
            end_callbacks: RefCell::default(),
            flush_error: RefCell::default(),
            hwm: high_water_mark.unwrap_or_else(|| default_high_water_mark(false)),
            reject_body: Cell::new(false),
            on_socket: Emitter::new(),
            on_timeout: Emitter::new(),
            response,
            status_code: Cell::new(200),
            status_message: RefCell::default(),
            sent100: Cell::new(false),
            expect_continue: Cell::new(false),
            req: RefCell::default(),
            tap: RefCell::default(),
            client: RefCell::default(),
        });
        let w = Writable::legacy(Rc::new(Hook(o.clone())));
        *o.this.borrow_mut() = Some(w.downgrade());
        Self { w, o }
    }
    pub(crate) fn of(o: &Rc<Out>) -> Option<Self> {
        let w = o.this.borrow().as_ref()?.upgrade()?;
        Some(Self { w, o: o.clone() })
    }
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.o, &other.o)
    }
    pub(crate) fn as_writable(&self) -> &Writable {
        &self.w
    }
    fn client(&self) -> Option<ClientRequest> {
        self.o.client.borrow().as_ref().map(|_| ClientRequest::from_message(self.clone()))
    }
    fn pending(&self, delta: i64) {
        let f = self.o.on_pending_data.borrow().clone();
        if let Some(f) = f {
            f(delta);
        }
    }

    // --- headers ---------------------------------------------------------------------------------
    /// `message.headersSent`.
    pub fn headers_sent(&self) -> bool {
        self.o.header.borrow().is_some()
    }
    /// `message._header`: the head as it goes on the wire, once made.
    pub fn head_text(&self) -> Option<Rc<str>> {
        self.o.header.borrow().clone()
    }
    pub(crate) fn header_was_sent(&self) -> bool {
        self.o.header_sent.get()
    }
    /// `message.setHeader(name, value)`: fails once the headers were sent, or for a name or value HTTP does not allow.
    pub fn set_header(&self, name: &str, value: impl Into<HeaderValue>) -> Result<&Self> {
        if self.headers_sent() {
            return Err(headers_sent("set"));
        }
        let value = value.into();
        validate_header_name(name, "Header name")?;
        validate_header_value(name, &value)?;
        self.o.out_headers.borrow_mut().get_or_insert_default().insert(name.to_lowercase(), (name.into(), value));
        Ok(self)
    }
    /// `message.setHeaders(headers)`: a `Headers` or a `Map`; every `set-cookie` is kept.
    pub fn set_headers(&self, headers: impl IntoIterator<Item = (String, String)>) -> Result<&Self> {
        if self.headers_sent() {
            return Err(headers_sent("set"));
        }
        let mut cookies = vec![];
        for (name, value) in headers {
            if name == "set-cookie" {
                cookies.push(value);
            } else {
                self.set_header(&name, value)?;
            }
        }
        if !cookies.is_empty() {
            self.set_header("set-cookie", cookies)?;
        }
        Ok(self)
    }
    /// `message.appendHeader(name, value)`.
    pub fn append_header(&self, name: &str, value: impl Into<HeaderValue>) -> Result<&Self> {
        if self.headers_sent() {
            return Err(headers_sent("append"));
        }
        let value = value.into();
        validate_header_name(name, "Header name")?;
        validate_header_value(name, &value)?;
        let mut all = self.o.out_headers.borrow_mut();
        let all = all.get_or_insert_default();
        match all.get_mut(&name.to_lowercase()) {
            Some((_, have)) => {
                let mut list: Vec<String> = have.values().map(str::to_string).collect();
                list.extend(value.values().map(str::to_string));
                *have = HeaderValue::Many(list);
            }
            None => {
                all.insert(name.to_lowercase(), (name.into(), value));
            }
        }
        Ok(self)
    }
    /// `message.getHeader(name)`.
    pub fn get_header(&self, name: &str) -> Option<HeaderValue> {
        self.o.out_headers.borrow().as_ref()?.get(&name.to_lowercase()).map(|(_, v)| v.clone())
    }
    /// `message.getHeaderNames()`: in lower case.
    pub fn get_header_names(&self) -> Vec<String> {
        self.o.out_headers.borrow().as_ref().map_or_else(Vec::new, |h| h.keys().cloned().collect())
    }
    /// `message.getRawHeaderNames()`: as they were set.
    pub fn get_raw_header_names(&self) -> Vec<String> {
        self.o.out_headers.borrow().as_ref().map_or_else(Vec::new, |h| h.values().map(|(n, _)| n.clone()).collect())
    }
    /// `message.getHeaders()`: lower-case names.
    pub fn get_headers(&self) -> HttpHeaders {
        let all = self.o.out_headers.borrow();
        HttpHeaders(all.iter().flatten().map(|(k, (_, v))| (k.clone(), v.clone())).collect())
    }
    /// `message.hasHeader(name)`.
    pub fn has_header(&self, name: &str) -> bool {
        self.o.out_headers.borrow().as_ref().is_some_and(|h| h.contains_key(&name.to_lowercase()))
    }
    /// `message.removeHeader(name)`; also keeps `Connection`, `Content-Length`, `Transfer-Encoding` or `Date` from being
    /// added.
    pub fn remove_header(&self, name: &str) -> Result<()> {
        if self.headers_sent() {
            return Err(headers_sent("remove"));
        }
        let key = name.to_lowercase();
        match key.as_str() {
            "connection" => self.o.removed_connection.set(true),
            "content-length" => self.o.removed_length.set(true),
            "transfer-encoding" => self.o.removed_te.set(true),
            "date" => self.o.send_date.set(false),
            _ => {}
        }
        if let Some(h) = &mut *self.o.out_headers.borrow_mut() {
            h.shift_remove(&key);
        }
        Ok(())
    }
    /// `message.addTrailers(headers)`: sent after a chunked body.
    pub fn add_trailers(&self, headers: impl Into<HeadersInit>) -> Result<()> {
        self.o.trailer.borrow_mut().clear();
        for (name, value) in headers.into().entries() {
            validate_header_name(&name, "Trailer name")?;
            for v in value.values() {
                if has_invalid_header_char(v) {
                    return Err(invalid_char("trailer content", Some(&name)));
                }
                self.o.trailer.borrow_mut().push_str(&format!("{name}: {v}\r\n"));
            }
        }
        Ok(())
    }
    /// `message.flushHeaders()`: sends them before any body.
    pub fn flush_headers(&self) {
        if !self.headers_sent()
            && let Err(e) = self.implicit_header()
        {
            return self.destroy_now(Some(e));
        }
        self.send(Bytes::new(), Text::Utf8, None);
    }
    /// `message.socket`: `None` before it has one and after the message is over.
    pub fn socket(&self) -> Option<Socket> {
        self.o.socket.borrow().clone()
    }
    pub(crate) fn set_socket(&self, socket: Option<Socket>) {
        for _ in 0..self.o.corked.get().max(0) {
            if let Some(s) = &socket {
                s.cork();
            }
            if let Some(s) = self.socket() {
                s.uncork();
            }
        }
        let old = std::mem::replace(&mut *self.o.socket.borrow_mut(), socket);
        drop(old);
    }
    /// `message.setTimeout(ms)`: of its socket, now or once it has one.
    pub fn set_timeout(&self, ms: i64) {
        match self.socket() {
            Some(s) => s.set_timeout(ms),
            None => {
                self.o.on_socket.once(move |s| s.set_timeout(ms));
            }
        }
    }
    /// `on("timeout", f)`.
    pub fn on_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.o.on_timeout.on(move |()| f())
    }
    /// `once("timeout", f)`.
    pub fn once_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.o.on_timeout.once(move |()| f())
    }
    /// `on("socket", f)`.
    pub fn on_socket(&self, f: impl Fn(&Socket) + 'static) -> Subscription {
        self.o.on_socket.on(f)
    }
    /// `message.strictContentLength = on`: a body of another size than its `Content-Length` fails.
    pub fn set_strict_content_length(&self, on: bool) {
        self.o.strict_length.set(on);
    }
    /// `message.shouldKeepAlive`.
    pub fn should_keep_alive(&self) -> bool {
        self.o.should_keep_alive.get()
    }
    /// `message.shouldKeepAlive = on`.
    pub fn set_should_keep_alive(&self, on: bool) {
        self.o.should_keep_alive.set(on);
    }
    /// `message.sendDate = on`.
    pub fn set_send_date(&self, on: bool) {
        self.o.send_date.set(on);
    }

    // --- body ------------------------------------------------------------------------------------
    /// `message.write(chunk)`: false when the buffer is full; wait for `drain`.
    pub fn write(&self, chunk: impl IntoChunk) -> bool {
        let text = if chunk.is_text() { Text::Utf8 } else { Text::Bytes };
        self.write_or_fail(chunk.into_chunk(), text, None)
    }
    /// `message.write(chunk, callback)`.
    pub fn write_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> bool {
        let text = if chunk.is_text() { Text::Utf8 } else { Text::Bytes };
        self.write_or_fail(chunk.into_chunk(), text, Some(callback(f)))
    }
    /// `message.end()`.
    pub fn end(&self) {
        self.end_or_fail(None, None);
    }
    /// `message.end(chunk)`: gives the message a `Content-Length` when nothing was sent before.
    pub fn end_with(&self, chunk: impl IntoChunk) {
        self.end_or_fail(whole(chunk), None);
    }
    /// `message.end(callback)`: called at `finish`, or with the error that prevented it.
    pub fn end_cb(&self, f: impl FnOnce(Result<()>) + 'static) {
        self.end_or_fail(None, Some(callback(f)));
    }
    /// `message.end(chunk, callback)`.
    pub fn end_with_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) {
        self.end_or_fail(whole(chunk), Some(callback(f)));
    }
    /// `message.destroy()`.
    pub fn destroy(&self) {
        self.destroy_now(None);
    }
    /// `message.destroy(error)`.
    pub fn destroy_with(&self, error: Error) {
        self.destroy_now(Some(error));
    }

    fn write_or_fail(&self, chunk: Bytes, text: Text, done: Done) -> bool {
        match self.write_now(chunk, text, done, false) {
            Ok(true) => true,
            Ok(false) => {
                self.o.need_drain.set(true);
                // `light-my-request`'s `write` always answers true: no connection ever says `drain`.
                self.o.tap.borrow().is_some()
            }
            Err(e) => {
                self.destroy_now(Some(e));
                false
            }
        }
    }
    fn end_or_fail(&self, chunk: Option<(Bytes, Text)>, done: Done) {
        let mut chunk = chunk;
        // `light-my-request` ends with a `write` first, so the head never knows the length.
        if self.o.tap.borrow().is_some()
            && let Some((data, text)) = chunk.take()
        {
            self.write_or_fail(data, text, None);
        }
        if let Err(e) = self.end_now(chunk, done) {
            self.destroy_now(Some(e));
        }
    }
    pub(crate) fn destroy_now(&self, error: Option<Error>) {
        if let Some(c) = self.client() {
            return c.destroy_now(error);
        }
        self.destroy_message(error);
    }
    /// `OutgoingMessage.prototype.destroy`.
    fn destroy_message(&self, error: Option<Error>) {
        if self.o.destroyed.replace(true) {
            return;
        }
        *self.o.errored.borrow_mut() = error.clone();
        if !self.o.chunks.borrow().is_empty() {
            self.o.corked.set(1);
            self.uncork_now();
        }
        match (self.socket(), error) {
            (Some(s), Some(e)) => s.destroy_with(e),
            (Some(s), None) => s.destroy(),
            (None, _) => {
                let this = self.clone();
                next_tick(move || this.emit_close(false));
            }
        }
    }
    pub(crate) fn set_errored(&self, error: Option<Error>) {
        *self.o.errored.borrow_mut() = error;
    }
    /// Says 'close', once. `destroy`: the message counts as destroyed from here on (`emitCloseNT`).
    pub(crate) fn emit_close(&self, destroy: bool) {
        if self.o.closed.get() {
            return;
        }
        if destroy {
            self.o.destroyed.set(true);
        }
        self.o.closed.set(true);
        self.w.emit_legacy(Event::Close);
        // Nothing more comes: let go of what the listeners hold.
        self.o.on_socket.remove_all();
        self.o.on_timeout.remove_all();
        if let Some(c) = &*self.o.client.borrow() {
            c.release();
        }
    }
    /// `setDefaultHeaders: false`.
    pub(crate) fn remove_defaults(&self) {
        self.o.removed_connection.set(true);
        self.o.removed_length.set(true);
        self.o.removed_te.set(true);
    }
    pub(crate) fn drop_output(&self) {
        let old = self.o.output.take();
        drop(old);
    }
    fn cork_now(&self) {
        self.o.corked.set(self.o.corked.get() + 1);
        if let Some(s) = self.socket() {
            s.cork();
        }
    }
    fn uncork_now(&self) {
        let o = &self.o;
        o.corked.set(o.corked.get() - 1);
        let socket = self.socket();
        let go_on = o.corked.get() == 0 && !o.chunks.borrow().is_empty();
        if go_on {
            let len = o.chunks_length.replace(0);
            let chunks = std::mem::take(&mut *o.chunks.borrow_mut());
            if o.destroyed.get() || socket.as_ref().is_some_and(|s| s.destroyed()) {
                let error =
                    o.errored.borrow().clone().or_else(|| socket.as_ref().and_then(Socket::failed)).unwrap_or_else(|| stream_destroyed("write"));
                for cb in chunks.into_iter().filter_map(|c| c.2) {
                    let error = error.clone();
                    next_tick(move || cb.err(error));
                }
                if let Some(s) = socket {
                    s.uncork();
                }
                return;
            }
            self.send(format!("{len:x}").into(), Text::Latin1, None);
            self.send(Bytes::from_static(b"\r\n"), Text::Bytes, None);
            let mut callbacks = vec![];
            for (chunk, text, cb) in chunks {
                self.send(chunk, text, None);
                callbacks.extend(cb);
            }
            let all = Callback::new(move |e| callbacks.into_iter().for_each(|cb| cb.call(e.clone())));
            self.send(Bytes::from_static(b"\r\n"), Text::Bytes, Some(all));
        }
        if let Some(s) = socket {
            s.uncork();
        }
        if go_on && o.need_drain.get() && o.length() == 0 {
            o.need_drain.set(false);
            self.w.emit_legacy(Event::Drain);
        }
    }

    /// `_send`: the header goes in front of the first data.
    fn send(&self, data: Bytes, text: Text, done: Done) -> bool {
        let header = if self.o.header_sent.get() { None } else { self.o.header.borrow().clone() };
        let mut data = data;
        if let Some(header) = header {
            self.o.header_sent.set(true);
            if text == Text::Bytes {
                let len = header.encode_utf16().count();
                self.o.output.borrow_mut().insert(0, (latin1(&header).into(), None));
                self.o.output_size.set(self.o.output_size.get() + len);
                self.pending(len as i64);
            } else {
                let mut all = if text == Text::Utf8 { header.as_bytes().to_vec() } else { latin1(&header) };
                all.extend_from_slice(&data);
                data = all.into();
            }
        }
        self.write_raw(data, text, done)
    }
    /// `_writeRaw`: to the socket when this message has its turn, else to the queue.
    pub(crate) fn write_raw(&self, data: Bytes, text: Text, done: Done) -> bool {
        let socket = self.socket();
        if let Some(s) = &socket {
            if s.destroyed() {
                return false;
            }
            if s.message().is_some_and(|m| m.is_same(self)) && s.writable() {
                if !self.o.output.borrow().is_empty() {
                    self.flush_output(s);
                }
                return s.write_raw(data, done);
            }
        }
        // JS counts the units of a string, not its bytes.
        let len = if text == Text::Utf8 { String::from_utf8_lossy(&data).chars().map(char::len_utf16).sum() } else { data.len() };
        self.o.output.borrow_mut().push((data, done));
        self.o.output_size.set(self.o.output_size.get() + len);
        self.pending(len as i64);
        self.o.output_size.get() < self.o.hwm
    }
    fn flush_output(&self, socket: &Socket) -> Option<bool> {
        let all = std::mem::take(&mut *self.o.output.borrow_mut());
        if all.is_empty() {
            return None;
        }
        socket.cork();
        let mut ret = true;
        for (data, done) in all {
            ret = socket.write_raw(data, done);
        }
        socket.uncork();
        self.pending(-(self.o.output_size.get() as i64));
        self.o.output_size.set(0);
        Some(ret)
    }
    /// `_flush()`: its turn on the socket came.
    pub(crate) fn flush(&self) {
        let Some(socket) = self.socket().filter(|s| s.writable()) else { return };
        let ret = self.flush_output(&socket);
        if !self.o.finished.get() && self.o.need_drain.get() && ret != Some(false) {
            self.o.need_drain.set(false);
            self.w.emit_legacy(Event::Drain);
        }
    }
    fn implicit_header(&self) -> Result<()> {
        match self.client() {
            Some(c) => c.implicit_header(),
            None => crate::server::ServerResponse::from_message(self.clone()).implicit_header(),
        }
    }
    fn strict(&self) -> bool {
        let o = &self.o;
        o.strict_length.get()
            && o.content_length.get().is_some()
            && o.has_body.get()
            && !o.removed_length.get()
            && !o.chunked.get()
            && !self.has_header("transfer-encoding")
    }
    fn length_mismatch(&self, body: usize) -> Error {
        let want = self.o.content_length.get().unwrap_or(0.0);
        Error::node(
            "Error",
            "ERR_HTTP_CONTENT_LENGTH_MISMATCH",
            format!("Response body's content-length of {body} byte(s) does not match the content-length of {want} byte(s) set in header"),
        )
    }
    /// `onError(msg, err, callback)`.
    fn fail_later(&self, error: Error, done: Done) {
        if self.o.destroyed.get() {
            return;
        }
        let this = self.clone();
        next_tick(move || {
            if let Some(cb) = done {
                cb.err(error.clone());
            }
            if !this.o.destroyed.get() {
                this.w.emit_legacy_error(&error);
            }
        });
    }
    fn write_now(&self, chunk: Bytes, text: Text, done: Done, from_end: bool) -> Result<bool> {
        let o = &self.o;
        let refused = if o.finished.get() {
            Some(Error::node("Error", "ERR_STREAM_WRITE_AFTER_END", "write after end"))
        } else if o.destroyed.get() {
            Some(stream_destroyed("write"))
        } else {
            None
        };
        if let Some(e) = refused {
            if !o.destroyed.get() {
                self.fail_later(e, done);
            } else if let Some(cb) = done {
                next_tick(move || cb.err(e));
            }
            return Ok(false);
        }
        let len = chunk.len();
        let tap = o.tap.borrow().clone();
        if let Some(tap) = tap {
            tap(&chunk);
        }
        if o.strict_length.get() {
            let total = o.bytes_written.get() + len;
            let want = o.content_length.get().unwrap_or(0.0);
            if self.strict() && (if from_end { total as f64 != want } else { total as f64 > want }) {
                return Err(self.length_mismatch(total));
            }
            o.bytes_written.set(total);
        }
        if !self.headers_sent() {
            if from_end {
                o.content_length.set(Some(len as f64));
            }
            self.implicit_header()?;
        }
        if !o.has_body.get() {
            if o.reject_body.get() {
                return Err(Error::node(
                    "Error",
                    "ERR_HTTP_BODY_NOT_ALLOWED",
                    "Adding content for this request method or response status is not allowed.",
                ));
            }
            if let Some(cb) = done {
                next_tick(move || cb.ok());
            }
            return Ok(true);
        }
        if !from_end && self.socket().is_some_and(|s| s.writable_corked() == 0) {
            self.cork_now();
            let this = self.clone();
            next_tick(move || {
                if this.o.corked.get() != 0 {
                    this.uncork_now();
                }
            });
        }
        Ok(if o.chunked.get() && len != 0 {
            if o.corked.get() != 0 {
                o.chunks.borrow_mut().push((chunk, text, done));
                o.chunks_length.set(o.chunks_length.get() + len);
                o.length() < o.high_water_mark()
            } else {
                self.send(format!("{len:x}").into(), Text::Latin1, None);
                self.send(Bytes::from_static(b"\r\n"), Text::Bytes, None);
                self.send(chunk, text, None);
                self.send(Bytes::from_static(b"\r\n"), Text::Bytes, done)
            }
        } else if o.chunked.get() && o.corked.get() != 0 && !o.chunks.borrow().is_empty() {
            o.chunks.borrow_mut().push((chunk, text, done));
            o.length() < o.high_water_mark()
        } else {
            self.send(chunk, text, done)
        })
    }
    fn flush_end_callbacks(&self, error: Option<&Error>) {
        for cb in std::mem::take(&mut *self.o.end_callbacks.borrow_mut()) {
            cb.call(error.cloned());
        }
    }
    fn queue_end_callback(&self, done: Callback) {
        if self.o.writable_finished.get() {
            return done.err(Error::node("Error", "ERR_STREAM_ALREADY_FINISHED", "Cannot call end after a stream was finished"));
        }
        let failed = self.o.flush_error.borrow().clone();
        match failed {
            Some(e) => next_tick(move || done.err(e)),
            None => self.o.end_callbacks.borrow_mut().push(done),
        }
    }
    /// `onFinish(outmsg, err)`: the last byte was handed over.
    fn on_finish_sent(&self, error: Option<Error>) {
        let o = &self.o;
        let failed = error.or_else(|| o.errored.borrow().clone()).or_else(|| {
            let s = self.socket()?;
            s.failed().or_else(|| s.0.had_error.get().then(|| stream_destroyed("end")))
        });
        if let Some(e) = failed {
            *o.flush_error.borrow_mut() = Some(e.clone());
            self.flush_end_callbacks(Some(&e));
            return;
        }
        o.writable_finished.set(true);
        self.flush_end_callbacks(None);
        let done = o.on_done.take();
        if let Some(f) = done {
            f();
        }
        self.w.emit_legacy(Event::Finish);
    }
    fn end_now(&self, chunk: Option<(Bytes, Text)>, done: Done) -> Result<()> {
        let o = &self.o;
        let mut done = done;
        let this = self.clone();
        let mut on_finish = Some(Callback::new(move |e| this.on_finish_sent(e)));
        let has_chunk = chunk.is_some();
        if let Some((chunk, text)) = chunk {
            if o.finished.get() {
                self.fail_later(Error::node("Error", "ERR_STREAM_WRITE_AFTER_END", "write after end"), done);
                return Ok(());
            }
            if let Some(s) = self.socket() {
                s.cork();
            }
            let mut last = None;
            if !o.destroyed.get() && !o.strict_length.get() {
                if !self.headers_sent() {
                    o.content_length.set(Some(chunk.len() as f64));
                    self.implicit_header()?;
                }
                if o.has_body.get() && !o.chunked.get() {
                    if let Some(cb) = done.take() {
                        self.queue_end_callback(cb);
                    }
                    last = on_finish.take();
                }
            }
            self.write_now(chunk, text, last, true)?;
        } else if o.finished.get() {
            if let Some(cb) = done {
                self.queue_end_callback(cb);
            }
            return Ok(());
        } else if !self.headers_sent() {
            if let Some(s) = self.socket() {
                s.cork();
            }
            o.content_length.set(Some(0.0));
            self.implicit_header()?;
        }
        if let Some(cb) = done {
            self.queue_end_callback(cb);
        }
        if self.strict() && o.content_length.get() != Some(o.bytes_written.get() as f64) {
            return Err(self.length_mismatch(o.bytes_written.get()));
        }
        if !o.chunks.borrow().is_empty() {
            if let Some(s) = self.socket() {
                s.cork();
            }
            o.corked.set(1);
            self.uncork_now();
        }
        if let Some(on_finish) = on_finish {
            if o.has_body.get() && o.chunked.get() {
                let end = format!("0\r\n{}\r\n", o.trailer.borrow());
                self.send(latin1(&end).into(), Text::Latin1, Some(on_finish));
            } else if !o.header_sent.get() || o.length() > 0 || has_chunk {
                self.send(Bytes::new(), Text::Latin1, Some(on_finish));
            } else {
                next_tick(move || on_finish.ok());
            }
        }
        if let Some(s) = self.socket() {
            s.uncork_all();
        }
        o.corked.set(1);
        self.uncork_now();
        o.finished.set(true);
        Ok(())
    }

    // --- the head --------------------------------------------------------------------------------
    /// `_storeHeader(firstLine, headers)`; `None` sends the headers set one by one.
    pub(crate) fn store_header(&self, first_line: String, headers: Option<HeadersInit>) -> Result<()> {
        let o = &self.o;
        let mut seen = Seen { header: first_line, ..Default::default() };
        match headers {
            None => {
                let all: Vec<(String, HeaderValue)> = o.out_headers.borrow().iter().flatten().map(|(_, (n, v))| (n.clone(), v.clone())).collect();
                for (name, value) in all {
                    self.process_header(&mut seen, &name, &value, false)?;
                }
            }
            Some(list) => {
                for (name, value) in list.entries() {
                    self.process_header(&mut seen, &name, &value, true)?;
                }
            }
        }
        let mut header = std::mem::take(&mut seen.header);
        if o.send_date.get() && !seen.date {
            header.push_str(&format!("Date: {}\r\n", utc_date()));
        }
        if o.chunked.get() && o.response && matches!(o.status_code.get(), 204 | 304) {
            o.chunked.set(false);
            o.should_keep_alive.set(false);
        }
        if o.removed_connection.get() {
            o.last.set(!o.should_keep_alive.get());
        } else if !seen.connection {
            let has_agent = o.client.borrow().as_ref().is_some_and(|c| c.has_agent());
            let keep = o.should_keep_alive.get() && (seen.length || o.use_chunked_by_default.get() || has_agent);
            if keep && o.max_requests_reached.get() {
                header.push_str("Connection: close\r\n");
            } else if keep {
                header.push_str("Connection: keep-alive\r\n");
                let timeout = o.keep_alive_timeout.get();
                if timeout != 0 && o.default_keep_alive.get() {
                    let max = o.max_requests_per_socket.get();
                    let max = if max > 0 { format!(", max={max}") } else { String::new() };
                    header.push_str(&format!("Keep-Alive: timeout={}{max}\r\n", timeout.div_euclid(1000)));
                }
            } else {
                o.last.set(true);
                header.push_str("Connection: close\r\n");
            }
        }
        if !seen.length && !seen.te {
            if !o.has_body.get() {
                o.chunked.set(false);
            } else if !o.use_chunked_by_default.get() {
                o.last.set(true);
            } else if let (false, false, Some(len)) = (seen.trailer, o.removed_length.get(), o.content_length.get()) {
                header.push_str(&format!("Content-Length: {len}\r\n"));
            } else if !o.removed_te.get() {
                header.push_str("Transfer-Encoding: chunked\r\n");
                o.chunked.set(true);
            } else {
                o.last.set(true);
            }
        }
        if !o.chunked.get() && seen.trailer {
            return Err(Error::node("Error", "ERR_HTTP_TRAILER_INVALID", "Trailers are invalid with this transfer encoding"));
        }
        header.push_str("\r\n");
        *o.header.borrow_mut() = Some(header.into());
        o.header_sent.set(false);
        if seen.expect {
            self.send(Bytes::new(), Text::Utf8, None);
        }
        Ok(())
    }
    fn process_header(&self, seen: &mut Seen, name: &str, value: &HeaderValue, validate: bool) -> Result<()> {
        if validate {
            validate_header_name(name, "Header name")?;
        }
        // Node takes this one for UTF-8 bytes held in a Latin-1 string.
        let decoded = (name.eq_ignore_ascii_case("content-disposition") && self.o.content_length.get().is_some_and(|n| n != 0.0 && !n.is_nan())).then(|| {
            let decode = |v: &str| String::from_utf8_lossy(&latin1(v)).into_owned();
            match value {
                HeaderValue::One(v) => HeaderValue::One(decode(v)),
                HeaderValue::Many(l) => HeaderValue::Many(l.iter().map(|v| decode(v)).collect()),
            }
        });
        let value = decoded.as_ref().unwrap_or(value);
        if let HeaderValue::Many(list) = value
            && (list.len() < 2 || !name.eq_ignore_ascii_case("cookie"))
        {
            for v in list {
                self.store_line(seen, name, v, validate)?;
            }
            return Ok(());
        }
        match value {
            HeaderValue::One(v) => self.store_line(seen, name, v, validate),
            HeaderValue::Many(list) => self.store_line(seen, name, &list.join("; "), validate),
        }
    }
    fn store_line(&self, seen: &mut Seen, name: &str, value: &str, validate: bool) -> Result<()> {
        if validate && has_invalid_header_char(value) {
            return Err(invalid_char("header content", Some(name)));
        }
        seen.header.push_str(name);
        seen.header.push_str(": ");
        seen.header.push_str(value);
        seen.header.push_str("\r\n");
        let o = &self.o;
        match name.to_ascii_lowercase().as_str() {
            "connection" => {
                seen.connection = true;
                o.removed_connection.set(false);
                if has_word(value, "close") {
                    o.last.set(true);
                } else {
                    o.should_keep_alive.set(true);
                }
            }
            "transfer-encoding" => {
                seen.te = true;
                o.removed_te.set(false);
                if has_word(value, "chunked") {
                    o.chunked.set(true);
                }
            }
            "content-length" => {
                seen.length = true;
                o.content_length.set(Some(rt_js::num::number(value)));
                o.removed_length.set(false);
            }
            "date" => seen.date = true,
            "expect" => seen.expect = true,
            "trailer" => seen.trailer = true,
            "keep-alive" => o.default_keep_alive.set(false),
            _ => {}
        }
        Ok(())
    }
}
fn callback(f: impl FnOnce(Result<()>) + 'static) -> Callback {
    Callback::new(|e| f(e.map_or(Ok(()), Err)))
}
/// `end("")` is `end()`.
fn whole(chunk: impl IntoChunk) -> Option<(Bytes, Text)> {
    let text = if chunk.is_text() { Text::Utf8 } else { Text::Bytes };
    let chunk = chunk.into_chunk();
    (text == Text::Bytes || !chunk.is_empty()).then_some((chunk, text))
}
/// `new Date().toUTCString()`.
pub(crate) fn utc_date() -> String {
    rt_js::date::Date::new(rt_core::time::now_ms() as f64).to_utc_string()
}
