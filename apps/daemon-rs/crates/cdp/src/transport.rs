//! `common/ConnectionTransport.ts` and node's two transports: how protocol messages travel.
use crate::util::PACKAGE_VERSION;
use rt::stream::{Readable, Writable};
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, WebSocket};

/// `transport.onmessage`.
pub type OnMessage = Rc<dyn Fn(&str)>;
/// `transport.onclose`.
pub type OnClose = Rc<dyn Fn()>;

/// `ConnectionTransport`: carries protocol messages to a browser and back. `connect` sets the two callbacks before it
/// sends anything; [`TransportCallbacks`] keeps them. A transport may call `onmessage` several times in a row: each
/// message is still handled on a turn of its own, in order, and an `onclose` after the messages before it.
pub trait ConnectionTransport {
    /// `send(message)`. An error rejects the command.
    fn send(&self, message: &str) -> Result<()>;
    /// `close()`.
    fn close(&self);
    /// `transport.onmessage = f` (`None` once nobody listens).
    fn set_onmessage(&self, f: Option<OnMessage>);
    /// `transport.onclose = f` (`None` once nobody listens).
    fn set_onclose(&self, f: Option<OnClose>);
}

/// The `onmessage` and `onclose` properties of a transport.
#[derive(Default)]
pub struct TransportCallbacks {
    onmessage: RefCell<Option<OnMessage>>,
    onclose: RefCell<Option<OnClose>>,
}
impl TransportCallbacks {
    /// `this.onmessage?.(message)`.
    pub fn message(&self, message: &str) {
        let f = self.onmessage.borrow().clone();
        if let Some(f) = f {
            f(message);
        }
    }
    /// `this.onclose?.()`.
    pub fn closed(&self) {
        let f = self.onclose.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }
    /// What a transport's `set_onmessage` does.
    pub fn set_onmessage(&self, f: Option<OnMessage>) {
        let _old = self.onmessage.replace(f);
    }
    /// What a transport's `set_onclose` does.
    pub fn set_onclose(&self, f: Option<OnClose>) {
        let _old = self.onclose.replace(f);
    }
}

/// `NodeWebSocketTransport`: to a `ws://…/devtools/browser/…` endpoint. Messages may be 256 MiB.
pub struct NodeWebSocketTransport {
    ws: WebSocket,
    callbacks: Rc<TransportCallbacks>,
}
impl NodeWebSocketTransport {
    /// `NodeWebSocketTransport.create(url, headers)`: rejects with the socket's error when it cannot connect.
    pub async fn create(url: &str, headers: &[(String, String)]) -> Result<Rc<Self>> {
        let mut all = vec![("User-Agent".to_owned(), format!("Puppeteer {PACKAGE_VERSION}"))];
        for (name, value) in headers {
            all.retain(|(n, _)| n != name);
            all.push((name.clone(), value.clone()));
        }
        let options = ClientOptions {
            per_message_deflate: false.into(),
            allow_synchronous_events: Some(false),
            max_payload: Some(256 * 1024 * 1024),
            headers: all.into(),
            ..Default::default()
        };
        let ws = WebSocket::new(url, options)?;
        let callbacks = Rc::<TransportCallbacks>::default();
        let c = callbacks.clone();
        ws.on_message(move |data, _| c.message(&String::from_utf8_lossy(data)));
        let c = callbacks.clone();
        ws.on_close(move |_, _| c.closed());
        // Errors after the connection was made are ignored: `close` follows them.
        ws.on_error(|_| {});
        ws.opened().await?;
        Ok(Rc::new(Self { ws, callbacks }))
    }
}
impl ConnectionTransport for NodeWebSocketTransport {
    fn send(&self, message: &str) -> Result<()> {
        self.ws.send(message)
    }
    fn close(&self) {
        self.ws.close();
    }
    fn set_onmessage(&self, f: Option<OnMessage>) {
        self.callbacks.set_onmessage(f);
    }
    fn set_onclose(&self, f: Option<OnClose>) {
        self.callbacks.set_onclose(f);
    }
}

/// `PipeTransport`: over `--remote-debugging-pipe`, each message ended by a NUL byte.
pub struct PipeTransport {
    pipe_write: Writable,
    closed: Rc<Cell<bool>>,
    callbacks: Rc<TransportCallbacks>,
}
impl PipeTransport {
    /// Chromium reads its descriptor 3 (`pipe_write` here) and writes its descriptor 4 (`pipe_read`).
    pub fn new(pipe_write: &Writable, pipe_read: &Readable) -> Rc<Self> {
        let this = Self { pipe_write: pipe_write.clone(), closed: Rc::default(), callbacks: Rc::default() };
        let (callbacks, closed) = (this.callbacks.clone(), this.closed.clone());
        let pending = RefCell::<Vec<u8>>::default();
        pipe_read.on_data(move |chunk| {
            if closed.get() {
                return;
            }
            let mut messages = Vec::new();
            {
                let mut rest = pending.borrow_mut();
                rest.extend_from_slice(chunk);
                if chunk.contains(&0) {
                    let data = std::mem::take(&mut *rest);
                    let mut parts: Vec<&[u8]> = data.split(|b| *b == 0).collect();
                    *rest = parts.pop().unwrap_or_default().to_vec();
                    messages.extend(parts.into_iter().map(|m| String::from_utf8_lossy(m).into_owned()));
                }
            }
            messages.iter().for_each(|m| callbacks.message(m));
        });
        let (callbacks, closed) = (this.callbacks.clone(), this.closed.clone());
        pipe_read.on_close(move || {
            if !closed.get() {
                callbacks.closed();
            }
        });
        pipe_read.on_error(|_| {});
        pipe_write.on_error(|_| {});
        Rc::new(this)
    }
}
impl ConnectionTransport for PipeTransport {
    fn send(&self, message: &str) -> Result<()> {
        if self.closed.get() {
            return Err(Error::new("`PipeTransport` is closed."));
        }
        self.pipe_write.write(format!("{message}\0"));
        Ok(())
    }
    fn close(&self) {
        self.closed.set(true);
    }
    fn set_onmessage(&self, f: Option<OnMessage>) {
        self.callbacks.set_onmessage(f);
    }
    fn set_onclose(&self, f: Option<OnClose>) {
        self.callbacks.set_onclose(f);
    }
}
