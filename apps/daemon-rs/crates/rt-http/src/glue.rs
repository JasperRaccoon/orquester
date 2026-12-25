//! The parser as server and client drive it (`_http_common.js`): it builds the `IncomingMessage` and feeds its body.
use crate::incoming::IncomingMessage;
use crate::parser::{Event, Kind, Parser, Skip};
use crate::server::ConnectionEntry;
use crate::socket::{Socket, read_start, read_stop};
use bytes::Bytes;
use rt_core::Error;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) type OnIncoming = Box<dyn Fn(&IncomingMessage, bool) -> Skip>;

pub(crate) struct HttpParser {
    parser: RefCell<Parser>,
    pub socket: RefCell<Option<Socket>>,
    pub incoming: RefCell<Option<IncomingMessage>>,
    pub on_incoming: RefCell<Option<OnIncoming>>,
    pub join_duplicate_headers: bool,
    /// Its place in the server's list of connections.
    pub entry: RefCell<Option<Rc<ConnectionEntry>>>,
    /// The server's side of it.
    state: RefCell<std::rc::Weak<crate::server::State>>,
    freed: Cell<bool>,
    /// `parser.pause()`: a paused parser has no opinion on where the input ends.
    pub paused: Cell<bool>,
}

impl HttpParser {
    pub fn new(kind: Kind, socket: &Socket, max_header_size: usize, max_header_pairs: usize, join_duplicate_headers: bool) -> Rc<Self> {
        let mut parser = Parser::new(kind, max_header_size);
        parser.set_max_header_pairs(max_header_pairs);
        Rc::new(Self {
            parser: RefCell::new(parser),
            socket: RefCell::new(Some(socket.clone())),
            incoming: RefCell::default(),
            on_incoming: RefCell::default(),
            join_duplicate_headers,
            entry: RefCell::default(),
            state: RefCell::default(),
            freed: Cell::new(false),
            paused: Cell::new(false),
        })
    }
    pub fn set_state(&self, state: &Rc<crate::server::State>) {
        *self.state.borrow_mut() = Rc::downgrade(state);
    }
    pub fn state(&self) -> Option<Rc<crate::server::State>> {
        self.state.borrow().upgrade()
    }
    pub fn incoming(&self) -> Option<IncomingMessage> {
        self.incoming.borrow().clone()
    }
    /// `freeParser(parser, …)`.
    pub fn free(&self) {
        self.freed.set(true);
        if let Some(e) = self.entry.take() {
            e.remove();
        }
        let old = (self.socket.take(), self.incoming.take(), self.on_incoming.take());
        drop(old);
    }
    /// `parser.execute(chunk)`: how much of it was read.
    pub fn execute(&self, data: &Bytes) -> Result<usize, Error> {
        let mut pos = 0;
        loop {
            if self.freed.get() {
                return Ok(pos);
            }
            let event = self.parser.borrow_mut().next(data, &mut pos);
            match event {
                Event::Done => return Ok(pos),
                Event::Upgrade(at) => return Ok(at),
                Event::Error(e) => return Err(e.error()),
                other => self.handle(other),
            }
        }
    }
    /// `parser.finish()`.
    pub fn finish(&self) -> Result<(), Error> {
        if self.paused.get() {
            return Ok(());
        }
        let event = self.parser.borrow_mut().finish();
        match event {
            None => Ok(()),
            // Only what `execute` answers gets the reason in its message.
            Some(Event::Error(e)) => Err(e.error().with_message("Parse Error")),
            Some(other) => {
                self.handle(other);
                Ok(())
            }
        }
    }
    fn entry(&self) -> Option<Rc<ConnectionEntry>> {
        self.entry.borrow().clone()
    }
    fn handle(&self, event: Event) {
        match event {
            Event::Begin => {
                if let Some(e) = self.entry() {
                    e.message_began();
                }
            }
            Event::Head(head) => {
                if let Some(e) = self.entry() {
                    e.headers_done();
                }
                let keep_alive = head.should_keep_alive;
                let message = IncomingMessage::new(self.socket.borrow().clone());
                message.i.join_duplicate_headers.set(self.join_duplicate_headers);
                message.fill(*head);
                *self.incoming.borrow_mut() = Some(message.clone());
                // Taken out while it runs: a listener may free this parser.
                let on_incoming = self.on_incoming.borrow_mut().take();
                if let Some(f) = on_incoming {
                    let skip = f(&message, keep_alive);
                    if !self.freed.get() {
                        *self.on_incoming.borrow_mut() = Some(f);
                        self.parser.borrow_mut().skip(skip);
                    }
                }
            }
            Event::Body(chunk) => {
                let Some(message) = self.incoming().filter(|m| !m.i.skip_pending.get()) else { return };
                if !message.dumped() && !message.push(chunk) {
                    read_stop(self.socket.borrow().clone().as_ref());
                }
            }
            Event::Complete(trailers) => {
                if let Some(e) = self.entry() {
                    e.message_done();
                }
                if let Some(message) = self.incoming().filter(|m| !m.i.skip_pending.get()) {
                    message.i.complete.set(true);
                    if !trailers.is_empty() {
                        message.set_trailers(trailers);
                    }
                    message.push_eof();
                }
                read_start(self.socket.borrow().clone().as_ref());
            }
            _ => {}
        }
    }
}
