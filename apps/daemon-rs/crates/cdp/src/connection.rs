//! `cdp/Connection.ts`, `cdp/CdpSession.ts` and `common/CallbackRegistry.ts`: commands out, answers and events in.
use crate::errors::{ConnectionClosedError, ProtocolError, TargetCloseError};
use crate::events::CDPSessionEvents;
use crate::target::Target;
use crate::transport::ConnectionTransport;
use crate::util::this;
use crate::value::{text, text_or_empty};
use crate::{Async, fail};
use indexmap::IndexMap;
use rt::events::Subscription;
use rt::promise::after_microtasks;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};

/// `CommandOptions`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommandOptions {
    /// Milliseconds before the command rejects; `None` is the connection's `protocolTimeout`, 0 is never.
    pub timeout: Option<i64>,
}

/// `CDPSession`: raw protocol access to a target, from `page.create_cdp_session()`.
pub trait CDPSession {
    /// `cdp.send(method, params, options)`. It is sent now, awaited or not; the answer is the protocol's result object.
    fn send_with(&self, method: &str, params: Value, options: CommandOptions) -> Async<Value>;
    /// What it tells; `cdp.on(…)` and `cdp.once(…)` are short for `cdp.events().on(…)`.
    fn events(&self) -> &CDPSessionEvents;
    /// `cdp.detach()`.
    fn detach(&self) -> Async<()>;
    /// `cdp.detached`.
    fn detached(&self) -> bool;
    /// `cdp.id()`.
    fn id(&self) -> String;
    /// `cdp.connection()`; a fake has none.
    fn connection(&self) -> Option<Rc<Connection>> {
        None
    }
    /// `cdp.send(method, params)`: `Value::Null` sends no `params`, as leaving them out does.
    fn send(&self, method: &str, params: Value) -> Async<Value> {
        self.send_with(method, params, CommandOptions::default())
    }
}
impl dyn CDPSession {
    /// `cdp.on(event, (params) => …)`: an event by its protocol name.
    pub fn on(&self, event: &str, f: impl Fn(&Value) + 'static) -> Subscription {
        self.events().on(event, f)
    }
    /// `cdp.once(event, (params) => …)`.
    pub fn once(&self, event: &str, f: impl Fn(&Value) + 'static) -> Subscription {
        self.events().once(event, f)
    }
    /// `cdp.removeAllListeners(event)`.
    pub fn remove_all_listeners(&self, event: &str) {
        self.events().remove_all_listeners(event);
    }
}

struct Callback {
    label: String,
    answer: Deferred<Result<Value>>,
    timer: Option<Timer>,
}
/// The commands that wait for an answer.
#[derive(Default)]
struct CallbackRegistry(Rc<RefCell<IndexMap<i64, Callback>>>);
impl CallbackRegistry {
    fn create(&self, id: i64, label: &str, timeout: i64, request: impl FnOnce() -> Result<()>) -> Async<Value> {
        let answer = Deferred::new();
        let timer = (timeout != 0).then(|| {
            let (label, callbacks) = (label.to_owned(), Rc::downgrade(&self.0));
            set_timeout(timeout, move || {
                let callback = callbacks.upgrade().and_then(|c| c.borrow_mut().shift_remove(&id));
                let message = format!(
                    "{label} timed out. Increase the 'protocolTimeout' setting in launch/connect calls for a higher timeout if needed."
                );
                if let Some(c) = callback {
                    c.answer.reject(ProtocolError { message, ..Default::default() }.into());
                }
            })
        });
        let promise = answer.promise();
        self.0.borrow_mut().insert(id, Callback { label: label.to_owned(), answer, timer });
        if let Err(e) = request() {
            self.settle(id, |_| Err(e));
        }
        promise
    }
    fn settle(&self, id: i64, result: impl FnOnce(&str) -> Result<Value>) {
        let callback = self.0.borrow_mut().shift_remove(&id);
        if let Some(c) = callback {
            c.settle(result(&c.label));
        }
    }
    fn answered(&self, id: i64, message: &mut Value) {
        let Some(error) = message.get("error").filter(|e| rt::json::truthy(e)) else {
            let result = message.get_mut("result").map(Value::take).unwrap_or_default();
            return self.settle(id, |_| Ok(result));
        };
        let original_message = text_or_empty(error, "message").to_owned();
        let data = error.get("data").map(|d| format!(" {}", rt::json::string(d))).unwrap_or_default();
        self.settle(id, |label| {
            Err(ProtocolError { message: format!("Protocol error ({label}): {original_message}{data}"), original_message }.into())
        });
    }
    fn clear(&self) {
        let callbacks = self.0.take();
        for (_, c) in callbacks {
            c.settle(Err(TargetCloseError(format!("Protocol error ({}): Target closed", c.label)).into()));
        }
    }
}
impl Callback {
    fn settle(&self, result: Result<Value>) {
        if let Some(t) = &self.timer {
            t.clear();
        }
        self.answer.resolve(result);
    }
}

enum Incoming {
    Message(Value),
    Closed,
}

/// `Connection`: the browser's own session, and those of its targets by their id.
pub struct Connection {
    this: Weak<Self>,
    url: String,
    transport: Rc<dyn ConnectionTransport>,
    delay: i64,
    timeout: i64,
    sessions: RefCell<IndexMap<String, Rc<CdpCDPSession>>>,
    closed: Cell<bool>,
    manually_attached: RefCell<HashSet<String>>,
    callbacks: CallbackRegistry,
    last_id: Cell<i64>,
    events: CDPSessionEvents,
    incoming: RefCell<VecDeque<Incoming>>,
    pumping: Cell<bool>,
}
impl Connection {
    /// `new Connection(url, transport, slowMo, protocolTimeout)`: it listens to the transport from now on.
    pub(crate) fn new(url: &str, transport: Rc<dyn ConnectionTransport>, delay: i64, timeout: Option<i64>) -> Rc<Self> {
        let connection = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            url: url.to_owned(),
            transport: transport.clone(),
            delay,
            timeout: timeout.unwrap_or(180_000),
            sessions: RefCell::default(),
            closed: Cell::new(false),
            manually_attached: RefCell::default(),
            callbacks: CallbackRegistry::default(),
            last_id: Cell::new(0),
            events: CDPSessionEvents::default(),
            incoming: RefCell::default(),
            pumping: Cell::new(false),
        });
        let c = connection.clone();
        transport.set_onmessage(Some(Rc::new(move |message| c.receive(message))));
        let c = connection.clone();
        transport.set_onclose(Some(Rc::new(move || c.enqueue(Incoming::Closed))));
        connection
    }
    /// `connection.url()`: the endpoint, `""` for a transport given to `connect`.
    pub fn url(&self) -> String {
        self.url.clone()
    }
    /// The browser session's events.
    pub fn events(&self) -> &CDPSessionEvents {
        &self.events
    }
    pub(crate) fn closed(&self) -> bool {
        self.closed.get()
    }
    pub(crate) fn session(&self, id: &str) -> Option<Rc<CdpCDPSession>> {
        self.sessions.borrow().get(id).cloned()
    }
    /// `connection.send(method, params)`: a command to the browser itself.
    pub fn send(&self, method: &str, params: Value) -> Async<Value> {
        self.raw_send(&self.callbacks, method, params, None, CommandOptions::default())
    }
    fn raw_send(&self, callbacks: &CallbackRegistry, method: &str, params: Value, session: Option<&str>, options: CommandOptions) -> Async<Value> {
        if self.closed() {
            return fail(ConnectionClosedError("Connection closed.".into()).into());
        }
        let id = if self.last_id.get() == rt::num::MAX_SAFE_INTEGER { 1 } else { self.last_id.get() + 1 };
        self.last_id.set(id);
        callbacks.create(id, method, options.timeout.unwrap_or(self.timeout), || {
            let mut message = json!({ "method": method });
            if !params.is_null() {
                message["params"] = params;
            }
            message["id"] = id.into();
            if let Some(s) = session {
                message["sessionId"] = s.into();
            }
            self.transport.send(&rt::json::stringify(&message))
        })
    }

    fn receive(self: &Rc<Self>, message: &str) {
        let message = match rt::json::parse(message) {
            Ok(m) => Incoming::Message(m),
            Err(e) => return rt::tick::uncaught(&e),
        };
        if self.delay == 0 {
            return self.enqueue(message);
        }
        let c = self.clone();
        set_timeout(self.delay, move || c.enqueue(message));
    }
    /// Every message on a turn of its own, however many come at once: what the one before settled has run its course.
    fn enqueue(self: &Rc<Self>, message: Incoming) {
        if self.pumping.get() {
            return self.incoming.borrow_mut().push_back(message);
        }
        self.pumping.set(true);
        self.handle(message);
        let c = self.clone();
        rt::spawn(async move {
            loop {
                after_microtasks(24).await;
                let next = c.incoming.borrow_mut().pop_front();
                match next {
                    Some(message) => c.handle(message),
                    None => break c.pumping.set(false),
                }
            }
        })
        .detach();
    }
    fn handle(&self, message: Incoming) {
        match message {
            _ if self.closed() => {}
            Incoming::Message(m) => self.on_message(m),
            Incoming::Closed => self.on_close(),
        }
    }
    fn on_message(&self, mut object: Value) {
        let owner = text(&object, "sessionId").map(str::to_owned);
        let parent = || owner.as_deref().and_then(|id| self.session(id));
        let method = text_or_empty(&object, "method").to_owned();
        let params = object.get_mut("params").map(Value::take).unwrap_or_default();
        if method == "Target.attachedToTarget" {
            let id = text_or_empty(&params, "sessionId").to_owned();
            let target_type = params.get("targetInfo").map(|t| text_or_empty(t, "type")).unwrap_or_default();
            let session = CdpCDPSession::new(&this(&self.this), target_type, &id, owner.clone());
            self.sessions.borrow_mut().insert(id, session.clone());
            let session: Rc<dyn CDPSession> = session;
            self.events.sessionattached.emit(&session);
            if let Some(p) = parent() {
                p.events.sessionattached.emit(&session);
            }
        } else if method == "Target.detachedFromTarget" {
            let id = text_or_empty(&params, "sessionId");
            if let Some(session) = self.session(id) {
                session.on_closed();
                self.sessions.borrow_mut().shift_remove(id);
                let session: Rc<dyn CDPSession> = session;
                self.events.sessiondetached.emit(&session);
                if let Some(p) = parent() {
                    p.events.sessiondetached.emit(&session);
                }
            }
        }
        let id = object.get("id").and_then(Value::as_i64).filter(|id| *id != 0);
        let session = parent();
        let (callbacks, events) = match (&owner, &session) {
            (None, _) => (&self.callbacks, &self.events),
            (Some(_), Some(s)) => (&s.callbacks, &s.events),
            (Some(_), None) => return,
        };
        match id {
            Some(id) => callbacks.answered(id, &mut object),
            None => _ = events.emit(&method, &params),
        }
    }
    fn on_close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.transport.set_onmessage(None);
        self.transport.set_onclose(None);
        self.incoming.borrow_mut().clear();
        self.callbacks.clear();
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        sessions.iter().for_each(|s| s.on_closed());
        self.sessions.borrow_mut().clear();
        self.events.disconnected.emit(&());
        let c = this(&self.this);
        rt::spawn(async move {
            after_microtasks(24).await;
            c.events.clear();
        })
        .detach();
    }
    pub(crate) fn dispose(&self) {
        self.on_close();
        self.transport.close();
    }
    pub(crate) fn is_auto_attached(&self, target_id: &str) -> bool {
        !self.manually_attached.borrow().contains(target_id)
    }
    /// `_createSession(targetInfo, false)`: a session of its own, beside the ones attached on their own.
    pub(crate) fn create_session(&self, target_id: &str) -> Async<Rc<CdpCDPSession>> {
        self.manually_attached.borrow_mut().insert(target_id.to_owned());
        let attached = self.send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }));
        let (this, target_id) = (this(&self.this), target_id.to_owned());
        rt::spawn(async move {
            let answer = attached.await?;
            this.manually_attached.borrow_mut().remove(&target_id);
            this.session(text_or_empty(&answer, "sessionId")).ok_or_else(|| Error::new("CDPSession creation failed."))
        })
    }
}

/// `CdpCDPSession`: a session of a target.
pub(crate) struct CdpCDPSession {
    this: Weak<Self>,
    connection: Rc<Connection>,
    id: String,
    target_type: String,
    parent_id: Option<String>,
    callbacks: CallbackRegistry,
    target: RefCell<Weak<Target>>,
    detached: Cell<bool>,
    events: CDPSessionEvents,
}
impl CdpCDPSession {
    fn new(connection: &Rc<Connection>, target_type: &str, id: &str, parent_id: Option<String>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            connection: connection.clone(),
            id: id.to_owned(),
            target_type: target_type.to_owned(),
            parent_id,
            callbacks: CallbackRegistry::default(),
            target: RefCell::default(),
            detached: Cell::new(false),
            events: CDPSessionEvents::default(),
        })
    }
    pub(crate) fn set_target(&self, target: &Rc<Target>) {
        *self.target.borrow_mut() = Rc::downgrade(target);
    }
    pub(crate) fn target(&self) -> Option<Rc<Target>> {
        self.target.borrow().upgrade()
    }
    /// The session it was attached from; itself when that is the browser's (a DevTools page).
    pub(crate) fn parent_session(&self) -> Option<Rc<Self>> {
        match &self.parent_id {
            None => self.this.upgrade(),
            Some(id) => self.connection.session(id),
        }
    }
    /// `send(method, params)` for a command of puppeteer's own.
    pub(crate) fn call(&self, method: &str, params: Value) -> Async<Value> {
        self.send(method, params)
    }
    fn on_closed(&self) {
        self.callbacks.clear();
        self.detached.set(true);
        self.events.disconnected.emit(&());
        let session = this(&self.this);
        rt::spawn(async move {
            after_microtasks(24).await;
            session.events.clear();
        })
        .detach();
    }
}
impl CDPSession for CdpCDPSession {
    fn send_with(&self, method: &str, params: Value, options: CommandOptions) -> Async<Value> {
        if self.detached() {
            let message = format!("Protocol error ({method}): Session closed. Most likely the {} has been closed.", self.target_type);
            return fail(TargetCloseError(message).into());
        }
        self.connection.raw_send(&self.callbacks, method, params, Some(&self.id), options)
    }
    fn events(&self) -> &CDPSessionEvents {
        &self.events
    }
    fn detach(&self) -> Async<()> {
        if self.detached() {
            return fail(Error::new(format!("Session already detached. Most likely the {} has been closed.", self.target_type)));
        }
        let answer = self.connection.send("Target.detachFromTarget", json!({ "sessionId": self.id }));
        let session = this(&self.this);
        rt::spawn(async move {
            answer.await?;
            session.detached.set(true);
            Ok(())
        })
    }
    fn detached(&self) -> bool {
        self.connection.closed() || self.detached.get()
    }
    fn id(&self) -> String {
        self.id.clone()
    }
    fn connection(&self) -> Option<Rc<Connection>> {
        Some(self.connection.clone())
    }
}
