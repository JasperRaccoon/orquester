//! Port of apps/daemon/src/stream-socket.ts
//!
//! One client's multiplexed event streams (`/ws-streams`; the frames are in `api_pkg::stream_socket`). Each stream is the daemon's own
//! HTTP route, read over loopback with the client's credential: the auth gate, the file sandbox, the resume cursors and the revocation of
//! a session stay where they are, and a stream reads the same whichever way it travels.
//!
//! Output is bounded per socket: past [`SEND_HIGH_WATER`] queued bytes every stream stops being read until the queue drains below
//! [`SEND_LOW_WATER`], and the routes apply their own limits to a reader that stopped.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{StreamSocketServerFrame, encode_stream_data, is_stream_id, is_stream_socket_path};
use rt::http::{self, AgentChoice, ClientRequest, HttpHeaders, IncomingMessage, RequestOptions};
use rt::json::{self, Value};
use rt::time::set_interval;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{SendOptions, WebSocket};

const SEND_HIGH_WATER: usize = 1024 * 1024;
const SEND_LOW_WATER: usize = 256 * 1024;
/// More than a page shows at once; a client past it is broken.
const MAX_STREAMS: usize = 64;
/// How often the socket is pinged, and how long a client may leave a ping unanswered. The browser answers by itself, also in a hidden tab,
/// and the traffic keeps the NATs and proxies on the way from dropping an idle socket.
const PING_INTERVAL_MS: i64 = 25_000;

pub struct StreamSocketTarget {
    /// Where this daemon's HTTP listener answers.
    pub host: String,
    pub port: u16,
    /// Sent with every stream's request: the client's credential and address.
    pub headers: HttpHeaders,
}

struct Stream {
    id: String,
    request: ClientRequest,
    response: RefCell<Option<IncomingMessage>>,
}

struct Streams {
    socket: WebSocket,
    target: StreamSocketTarget,
    /// The streams the client still reads. What a stream's request calls back holds it weakly: once taken out of here it says nothing.
    open: RefCell<IndexMap<String, Rc<Stream>>>,
    paused: Cell<bool>,
    answered: Cell<bool>,
}

impl Streams {
    fn control(&self, frame: &StreamSocketServerFrame) {
        if self.socket.is_open() {
            let _ = self.socket.send(json::stringify(frame));
        }
    }

    fn responses(&self) -> Vec<IncomingMessage> {
        self.open.borrow().values().filter_map(|stream| stream.response.borrow().clone()).collect()
    }

    fn sent(&self) {
        if !self.paused.get() || self.socket.buffered_amount() >= SEND_LOW_WATER {
            return;
        }
        self.paused.set(false);
        self.responses().iter().for_each(|response| _ = response.resume());
    }

    fn data(self: &Rc<Self>, id: &str, chunk: &str) {
        if !self.socket.is_open() {
            return;
        }
        let this = self.clone();
        let _ = self.socket.send_cb(encode_stream_data(id, chunk), SendOptions::default(), move |_| this.sent());
        if self.paused.get() || self.socket.buffered_amount() < SEND_HIGH_WATER {
            return;
        }
        self.paused.set(true);
        self.responses().iter().for_each(|response| _ = response.pause());
    }

    fn close(&self, id: &str) {
        let stream = self.open.borrow_mut().shift_remove(id);
        if let Some(stream) = stream {
            stream.request.destroy();
        }
    }

    fn is_open(&self, stream: &Rc<Stream>) -> bool {
        self.open.borrow().get(&stream.id).is_some_and(|open| Rc::ptr_eq(open, stream))
    }

    /// Once, and only while the client still reads this very stream.
    fn end(&self, stream: &Rc<Stream>, status: Option<u16>) {
        if self.is_open(stream) {
            self.open.borrow_mut().shift_remove(&stream.id);
            self.control(&StreamSocketServerFrame::End { id: stream.id.clone(), status });
        }
    }

    fn open(self: &Rc<Self>, id: &str, path: &str) {
        self.close(id);
        let refuse = || self.control(&StreamSocketServerFrame::End { id: id.to_owned(), status: Some(400) });
        if !is_stream_socket_path(path) || self.open.borrow().len() >= MAX_STREAMS {
            return refuse();
        }
        let request = http::request(RequestOptions {
            host: Some(self.target.host.clone()),
            port: Some(self.target.port),
            path: Some(path.to_owned()),
            headers: self.target.headers.clone().into(),
            agent: AgentChoice::New,
            ..RequestOptions::default()
        });
        // A path or credential no HTTP request can carry (a space, a control character): Node throws out of the message listener here.
        let Ok(request) = request else { return refuse() };
        let stream = Rc::new(Stream { id: id.to_owned(), request: request.clone(), response: RefCell::default() });
        self.open.borrow_mut().insert(id.to_owned(), stream.clone());

        let (this, failed) = (self.clone(), Rc::downgrade(&stream));
        request.on_error(move |_| {
            if let Some(stream) = failed.upgrade() {
                this.end(&stream, None);
            }
        });
        let (this, answered) = (self.clone(), Rc::downgrade(&stream));
        request.on_response(move |response| {
            if let Some(stream) = answered.upgrade() {
                this.read(&stream, response);
            }
        });
        request.end();
    }

    /// The answer to a stream's request: its text goes to the client as it comes.
    fn read(self: &Rc<Self>, stream: &Rc<Stream>, response: &IncomingMessage) {
        if response.status_code() != 200 {
            self.end(stream, Some(response.status_code()));
            stream.request.destroy();
            return;
        }
        *stream.response.borrow_mut() = Some(response.clone());
        let (this, reading) = (self.clone(), Rc::downgrade(stream));
        // Decoded: a character split between two chunks comes whole.
        response.on_text(move |chunk| {
            if let Some(stream) = reading.upgrade().filter(|stream| this.is_open(stream)) {
                this.data(&stream.id, chunk);
            }
        });
        let (this, closed) = (self.clone(), Rc::downgrade(stream));
        response.on_close(move || {
            if let Some(stream) = closed.upgrade() {
                this.end(&stream, None);
            }
        });
        if self.paused.get() {
            response.pause();
        }
    }

    fn message(self: &Rc<Self>, raw: &str) {
        let Ok(frame) = json::parse(raw) else { return };
        let text = |name: &str| frame.get(name).and_then(Value::as_str);
        let id = text("id").filter(|id| is_stream_id(id));
        match (text("t"), id, text("path")) {
            (Some("ping"), ..) => self.control(&StreamSocketServerFrame::Pong),
            (Some("open"), Some(id), Some(path)) => self.open(id, path),
            (Some("close"), Some(id), _) => self.close(id),
            _ => {}
        }
    }
}

pub fn serve_stream_socket(socket: &WebSocket, target: StreamSocketTarget) {
    let streams = Rc::new(Streams {
        socket: socket.clone(),
        target,
        open: RefCell::default(),
        paused: Cell::new(false),
        answered: Cell::new(true),
    });

    let this = streams.clone();
    let pings = set_interval(PING_INTERVAL_MS, move || {
        if !this.answered.replace(false) {
            return this.socket.terminate();
        }
        let _ = this.socket.ping("");
    });

    let this = streams.clone();
    socket.on_pong(move |_| this.answered.set(true));
    let this = streams.clone();
    socket.on_message(move |raw, _| {
        this.answered.set(true);
        this.message(&String::from_utf8_lossy(raw));
    });
    let this = streams.clone();
    socket.on_close(move |_, _| {
        pings.clear();
        let ids: Vec<String> = this.open.borrow().keys().cloned().collect();
        ids.iter().for_each(|id| this.close(id));
    });

    streams.control(&StreamSocketServerFrame::Ready);
}
