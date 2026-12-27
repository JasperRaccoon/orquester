//! Port of `@modelcontextprotocol/sdk/shared/transport.js`.
use crate::types::{JSONRPCMessage, RequestId};
use async_trait::async_trait;
use rt::fetch::Headers;
use rt::json::Value;
use rt::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

pub type OnClose = Rc<dyn Fn()>;
pub type OnError = Rc<dyn Fn(Error)>;
pub type OnMessage = Rc<dyn Fn(JSONRPCMessage, MessageExtraInfo)>;
pub type OnResumptionToken = Rc<dyn Fn(&str)>;

/// What carries messages to the other side, used as `Rc<dyn Transport>`. An implementation keeps a [`Callbacks`] and gives it
/// in `callbacks`; its `start`, `send` and `close` run at once up to where they wait, as any promise's body.
#[async_trait(?Send)]
pub trait Transport {
    /// Starts taking messages in. Set the callbacks first.
    async fn start(&self) -> Result<()>;
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()>;
    async fn close(&self) -> Result<()>;
    /// Where `onclose`, `onerror` and `onmessage` are kept.
    fn callbacks(&self) -> &Callbacks;
    /// `transport.sessionId`.
    fn session_id(&self) -> Option<String> {
        None
    }
    /// `transport.setProtocolVersion?.(version)`: the version agreed on.
    fn set_protocol_version(&self, _version: &str) {}
}

/// `onclose`, `onerror` and `onmessage` of a transport: settable, and called through the methods of the same name.
#[derive(Default)]
pub struct Callbacks {
    close: RefCell<Option<OnClose>>,
    error: RefCell<Option<OnError>>,
    message: RefCell<Option<OnMessage>>,
}
impl Callbacks {
    /// `transport.onclose = f`.
    pub fn set_onclose(&self, f: impl Fn() + 'static) {
        self.replace_onclose(Some(Rc::new(f)));
    }
    /// `transport.onerror = f`.
    pub fn set_onerror(&self, f: impl Fn(Error) + 'static) {
        self.replace_onerror(Some(Rc::new(f)));
    }
    /// `transport.onmessage = f`.
    pub fn set_onmessage(&self, f: impl Fn(JSONRPCMessage, MessageExtraInfo) + 'static) {
        self.replace_onmessage(Some(Rc::new(f)));
    }
    /// Puts another in its place (`None`: `undefined`) and gives the one there was.
    pub fn replace_onclose(&self, f: Option<OnClose>) -> Option<OnClose> {
        self.close.replace(f)
    }
    /// As `replace_onclose`.
    pub fn replace_onerror(&self, f: Option<OnError>) -> Option<OnError> {
        self.error.replace(f)
    }
    /// As `replace_onclose`.
    pub fn replace_onmessage(&self, f: Option<OnMessage>) -> Option<OnMessage> {
        self.message.replace(f)
    }
    /// Whether an `onmessage` is set.
    pub fn listens(&self) -> bool {
        self.message.borrow().is_some()
    }
    /// `transport.onclose?.()`.
    pub fn onclose(&self) {
        let f = self.close.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }
    /// `transport.onerror?.(error)`.
    pub fn onerror(&self, error: Error) {
        let f = self.error.borrow().clone();
        if let Some(f) = f {
            f(error);
        }
    }
    /// `transport.onmessage?.(message, extra)`.
    pub fn onmessage(&self, message: JSONRPCMessage, extra: MessageExtraInfo) {
        let f = self.message.borrow().clone();
        if let Some(f) = f {
            f(message, extra);
        }
    }
}

/// Options of `transport.send`.
#[derive(Clone, Default)]
pub struct TransportSendOptions {
    /// The request this one belongs to, whose stream it goes on.
    pub related_request_id: Option<RequestId>,
    /// Takes up a stream that broke off, from this event on.
    pub resumption_token: Option<String>,
    /// Told each event id, to resume from.
    pub onresumptiontoken: Option<OnResumptionToken>,
    /// Given to the other side of an in-memory pair as `extra.authInfo`.
    pub auth_info: Option<Value>,
}

/// What a transport knows about a message besides itself.
#[derive(Clone, Default)]
pub struct MessageExtraInfo {
    pub request_info: Option<RequestInfo>,
    /// `req.auth`.
    pub auth_info: Option<Value>,
    /// Ends the stream of this request, so that the client comes back for the rest. Only with an event store.
    pub close_sse_stream: Option<Rc<dyn Fn()>>,
    /// The same for the stream of a GET.
    pub close_standalone_sse_stream: Option<Rc<dyn Fn()>>,
}

/// The HTTP request a message came in.
#[derive(Clone, Debug)]
pub struct RequestInfo {
    /// By lower-case name.
    pub headers: Headers,
    pub url: String,
}
