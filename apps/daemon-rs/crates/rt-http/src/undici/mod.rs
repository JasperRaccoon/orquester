//! `undici`: dispatchers with their own connections, and `request` over them.
//!
//! A port of 7.30, the one inside Node 24, with the surface of the npm package the daemon imports: `Agent`,
//! `buildConnector`, `request`, `MockAgent`. HTTP/2, proxies, redirects and retries are not in it: nothing asks for them.
mod base;
mod client;
mod connect;
pub mod errors;
mod mock;
mod pool;
mod request;
mod response;

pub use connect::{ConnectCallback, ConnectTarget, Connector, ConnectorOptions, build_connector};
pub use mock::{Matcher, MockAgent, MockIntercept, MockInterceptor, MockPool, MockReply, MockScope};
pub use request::{Abort, DispatchBody, DispatchOptions, Handler, Resume};
pub use response::{BodyReadable, RequestOptions, ResponseData, request};

use crate::socket::Socket;
use base::Base;
use client::Client;
use pool::Pool;
use rt_core::{Error, Promise, Result, spawn};
use rt_js::url::Url;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// How an [`Agent`] connects.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)] // One per agent.
pub enum Connect {
    /// `connect: { ca, lookup, timeout, … }`.
    Options(ConnectorOptions),
    /// `connect: (options, callback) => …`.
    With(Connector),
}
impl Default for Connect {
    fn default() -> Self {
        Self::Options(ConnectorOptions::default())
    }
}
impl From<ConnectorOptions> for Connect {
    fn from(o: ConnectorOptions) -> Self {
        Self::Options(o)
    }
}
impl From<Connector> for Connect {
    fn from(f: Connector) -> Self {
        Self::With(f)
    }
}
impl Connect {
    /// `connect: (options, callback) => …`.
    pub fn with(f: impl Fn(ConnectTarget, ConnectCallback) + 'static) -> Self {
        Self::With(Rc::new(f))
    }
}

/// `new Agent(options)`: every field at its default is undici's own default. Times are milliseconds.
#[derive(Clone, Default)]
pub struct OriginOptions {
    pub connect: Connect,
    /// Connections per origin; as many as needed by default.
    pub connections: Option<usize>,
    /// Requests sent ahead on one connection: 1 by default. 0 closes it after each.
    pub pipelining: Option<usize>,
    /// 4000 by default, for a server that does not say.
    pub keep_alive_timeout: Option<i64>,
    /// The most a server may ask for: 600000 by default.
    pub keep_alive_max_timeout: Option<i64>,
    /// Taken off what the server says: 2000 by default.
    pub keep_alive_timeout_threshold: Option<i64>,
    /// 300000 by default, 0 for ever.
    pub headers_timeout: Option<i64>,
    /// 300000 by default, 0 for ever.
    pub body_timeout: Option<i64>,
    /// Bytes; 16384 by default.
    pub max_header_size: Option<usize>,
    /// Bytes of a body; no limit by default.
    pub max_response_size: Option<u64>,
    /// Requests on one connection before it is closed.
    pub max_requests_per_client: Option<u64>,
    pub local_address: Option<String>,
}
/// The options of [`Agent`].
pub type AgentOptions = OriginOptions;

/// Anything that sends requests: what `fetch` and `request` take as `dispatcher`.
pub trait Dispatch {
    /// `dispatch(options, handler)`: false when it would rather wait for a while. What goes wrong is told to the handler.
    fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool;
    /// `close()`: ends once every request did.
    fn close(&self) -> Promise<Result<()>>;
    /// `destroy(error)`: its requests fail with it (`The client is destroyed` by default).
    fn destroy(&self, error: Option<Error>) -> Promise<Result<()>>;
}
/// A shared [`Dispatch`]; `agent.into()` makes one.
pub type Dispatcher = Rc<dyn Dispatch>;
impl From<Agent> for Dispatcher {
    fn from(a: Agent) -> Self {
        Rc::new(a)
    }
}
impl From<&Agent> for Dispatcher {
    fn from(a: &Agent) -> Self {
        Rc::new(a.clone())
    }
}
impl From<MockAgent> for Dispatcher {
    fn from(a: MockAgent) -> Self {
        Rc::new(a)
    }
}

/// What serves one origin.
#[derive(Clone)]
enum Origin {
    Client(Rc<Client>),
    Pool(Rc<Pool>),
    Mock(MockPool),
}
impl Origin {
    fn base(&self) -> &Base {
        match self {
            Self::Client(c) => &c.base,
            Self::Pool(p) => &p.base,
            Self::Mock(m) => &m.pool().base,
        }
    }
    fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> Result<bool> {
        match self {
            Self::Client(c) => c.dispatch(options, handler),
            Self::Pool(p) => p.dispatch(options, handler),
            Self::Mock(m) => m.dispatch(options, &handler),
        }
    }
    fn close(&self) -> Promise<Result<()>> {
        match self {
            Self::Client(c) => c.close(),
            Self::Pool(p) => p.close(),
            Self::Mock(m) => m.close(),
        }
    }
    fn destroy(&self, error: Error) -> Promise<Result<()>> {
        match self {
            Self::Client(c) => c.destroy(Some(error)),
            Self::Pool(p) => p.destroy(Some(error)),
            Self::Mock(m) => m.pool().destroy(Some(error)),
        }
    }
}
struct Entry {
    origin: Origin,
    /// Its open connections.
    count: std::cell::Cell<i64>,
}

#[derive(Default)]
struct AgentInner {
    options: OriginOptions,
    clients: RefCell<indexmap::IndexMap<String, Rc<Entry>>>,
    base: Base,
}
/// `undici.Agent`: a pool of connections per origin. Clones are the same agent.
#[derive(Clone, Default)]
pub struct Agent(Rc<AgentInner>);

/// `(options, handler) => boolean` in the place of `Agent.prototype.dispatch`.
type DispatchOverride = Rc<dyn Fn(&Agent, DispatchOptions, Rc<dyn Handler>) -> bool>;
thread_local! {
    static OVERRIDES: RefCell<Vec<(u64, DispatchOverride)>> = const { RefCell::new(vec![]) };
    static GLOBAL: RefCell<Option<Dispatcher>> = const { RefCell::new(None) };
}
/// Puts back what [`override_agent_dispatch`] replaced, once dropped.
#[must_use = "the override ends when this is dropped"]
pub struct DispatchOverrideGuard(u64);
impl Drop for DispatchOverrideGuard {
    fn drop(&mut self) {
        let _ = OVERRIDES.try_with(|o| o.borrow_mut().retain(|(id, _)| *id != self.0));
    }
}
/// `t.mock.method(Agent.prototype, "dispatch", f)`: every [`Agent`] on this thread sends through `f`, the last one given,
/// until the guard is dropped. The agent under a [`MockAgent`] is not affected, nor are requests of a plain `fetch`.
pub fn override_agent_dispatch(f: impl Fn(&Agent, DispatchOptions, Rc<dyn Handler>) -> bool + 'static) -> DispatchOverrideGuard {
    thread_local!(static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    let id = NEXT.replace(NEXT.get() + 1);
    OVERRIDES.with_borrow_mut(|o| o.push((id, Rc::new(f))));
    DispatchOverrideGuard(id)
}

impl Agent {
    /// `new Agent(options)`.
    pub fn new(options: AgentOptions) -> Self {
        Self(Rc::new(AgentInner { options, ..Default::default() }))
    }
    /// `agent.closed`.
    pub fn closed(&self) -> bool {
        self.0.base.closed.get()
    }
    /// `agent.destroyed`.
    pub fn destroyed(&self) -> bool {
        self.0.base.destroyed.get()
    }
    /// `agent.dispatch(options, handler)`.
    pub fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        match OVERRIDES.with_borrow(|o| o.last().map(|(_, f)| f.clone())) {
            Some(f) => f(self, options, handler),
            None => self.dispatch_original(options, handler),
        }
    }
    /// `dispatch` whatever [`override_agent_dispatch`] put in its place.
    pub fn dispatch_original(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        let sent = self.0.base.check().and_then(|()| {
            if options.origin.is_empty() {
                return Err(errors::invalid_argument("opts.origin must be a non-empty string or URL."));
            }
            self.origin(&options.origin)?.dispatch(options, handler.clone())
        });
        sent.unwrap_or_else(|e| {
            handler.on_error(e);
            false
        })
    }
    fn origin(&self, key: &str) -> Result<Origin> {
        if let Some(e) = self.0.clients.borrow().get(key) {
            return Ok(e.origin.clone());
        }
        let o = &self.0.options;
        pool::check(o)?;
        let made = if o.connections == Some(1) { Origin::Client(Client::new(key, o)?) } else { Origin::Pool(Pool::new(key, o)?) };
        let entry = Rc::new(Entry { origin: made.clone(), count: Default::default() });
        // A dispatcher without a connection left goes, so that there is not one for every origin ever asked.
        let unused = |connected: bool| {
            let (agent, key) = (Rc::downgrade(&self.0), key.to_string());
            move |()| {
                let Some(a) = agent.upgrade() else { return };
                let Some(e) = a.clients.borrow().get(&key).cloned() else { return };
                if connected {
                    e.count.set(e.count.get() - 1);
                }
                if e.count.get() <= 0 {
                    a.clients.borrow_mut().shift_remove(&key);
                    if !e.origin.base().destroyed.get() {
                        // Kept until its connections are gone, for they are still counted.
                        spawn(async move {
                            let _ = e.origin.close().await;
                        })
                        .detach();
                    }
                }
            }
        };
        let (gone, failed) = (unused(true), unused(false));
        // Counted for whichever has the origin by then, which may be another one: as undici does it.
        let (agent, of) = (Rc::downgrade(&self.0), key.to_string());
        made.base().connect.on(move |()| {
            if let Some(a) = agent.upgrade()
                && let Some(e) = a.clients.borrow().get(&of)
            {
                e.count.set(e.count.get() + 1);
            }
        });
        made.base().disconnect.on(move |()| gone(()));
        made.base().connection_error.on(move |()| failed(()));
        self.0.clients.borrow_mut().insert(key.to_string(), entry);
        Ok(made)
    }
    /// `agent.close()`: takes nothing new and ends once every request did.
    pub fn close(&self) -> Promise<Result<()>> {
        let this = self.clone();
        self.0.base.close(|| self.each(Origin::close), move || this.destroy())
    }
    /// `agent.destroy()`: its requests fail with `The client is destroyed`.
    pub fn destroy(&self) -> Promise<Result<()>> {
        self.destroy_with(None)
    }
    /// `agent.destroy(error)`.
    pub fn destroy_with(&self, error: Option<Error>) -> Promise<Result<()>> {
        self.0.base.destroy(error, |error| self.each(|o| o.destroy(error.clone())))
    }
    fn each(&self, f: impl Fn(&Origin) -> Promise<Result<()>>) -> Promise<()> {
        let clients: Vec<_> = self.0.clients.borrow().values().map(|e| e.origin.clone()).collect();
        let all: Vec<_> = clients.iter().map(f).collect();
        self.0.clients.borrow_mut().clear();
        spawn(async move {
            for p in all {
                let _ = p.await;
            }
        })
    }
}
impl Dispatch for Agent {
    fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        self.dispatch(options, handler)
    }
    fn close(&self) -> Promise<Result<()>> {
        self.close()
    }
    fn destroy(&self, error: Option<Error>) -> Promise<Result<()>> {
        self.destroy_with(error)
    }
}

/// The agent of a plain `fetch` or `request`: Node's own, out of reach of [`override_agent_dispatch`].
struct GlobalAgent(Agent);
impl Dispatch for GlobalAgent {
    fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        self.0.dispatch_original(options, handler)
    }
    fn close(&self) -> Promise<Result<()>> {
        self.0.close()
    }
    fn destroy(&self, error: Option<Error>) -> Promise<Result<()>> {
        self.0.destroy_with(error)
    }
}
/// `getGlobalDispatcher()`: what `fetch` and `request` use without a `dispatcher`.
pub fn get_global_dispatcher() -> Dispatcher {
    GLOBAL.with_borrow_mut(|g| g.get_or_insert_with(|| Rc::new(GlobalAgent(Agent::default()))).clone())
}
/// `setGlobalDispatcher(dispatcher)`.
pub fn set_global_dispatcher(dispatcher: impl Into<Dispatcher>) {
    let new = Some(dispatcher.into());
    let old = GLOBAL.with_borrow_mut(|g| std::mem::replace(g, new));
    drop(old);
}
