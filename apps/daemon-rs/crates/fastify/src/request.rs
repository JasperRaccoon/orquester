//! `FastifyRequest`.
use crate::context::Context;
use crate::content_type::RawBody;
use crate::proxy_addr;
use crate::{Fastify, Level, Logger, Params, Query};
use bytes::Bytes;
use rt::http::{HttpHeaders, IncomingMessage, Socket};
use rt::stream::Readable;
use rt::Result;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// `request.body`: what the content type parser made of it.
#[derive(Clone, Debug, Default)]
pub enum Body {
    /// No body.
    #[default]
    Undefined,
    Json(Value),
    Text(String),
    Buffer(Bytes),
    /// The request itself, for a parser that hands it on (`(_request, payload, done) => done(null, payload)`).
    Stream(Readable),
}
impl Body {
    /// `body === undefined`.
    pub fn is_undefined(&self) -> bool {
        matches!(self, Self::Undefined)
    }
    /// The JSON value, a text included: `None` for `undefined`, bytes and streams.
    pub fn as_value(&self) -> Option<std::borrow::Cow<'_, Value>> {
        match self {
            Self::Json(v) => Some(std::borrow::Cow::Borrowed(v)),
            Self::Text(t) => Some(std::borrow::Cow::Owned(t.as_str().into())),
            _ => None,
        }
    }
    /// `body?.[key]`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        if let Self::Json(v) = self { v.get(key) } else { None }
    }
    /// The body of a `text/plain` request.
    pub fn text(&self) -> Option<&str> {
        if let Self::Text(t) = self { Some(t) } else { None }
    }
    /// The bytes of a `parseAs: "buffer"` parser.
    pub fn buffer(&self) -> Option<&Bytes> {
        if let Self::Buffer(b) = self { Some(b) } else { None }
    }
    /// The stream a parser handed on.
    pub fn stream(&self) -> Option<&Readable> {
        if let Self::Stream(s) = self { Some(s) } else { None }
    }
}
impl From<()> for Body {
    fn from((): ()) -> Self {
        Self::Undefined
    }
}
impl From<Value> for Body {
    fn from(v: Value) -> Self {
        if let Value::String(s) = v { Self::Text(s) } else { Self::Json(v) }
    }
}
impl From<String> for Body {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}
impl From<Bytes> for Body {
    fn from(b: Bytes) -> Self {
        Self::Buffer(b)
    }
}
impl From<Readable> for Body {
    fn from(s: Readable) -> Self {
        Self::Stream(s)
    }
}
/// `done(null, payload)`.
impl From<RawBody> for Body {
    fn from(b: RawBody) -> Self {
        match b {
            RawBody::Text(t) => Self::Text(t),
            RawBody::Buffer(b) => Self::Buffer(b),
            RawBody::Stream(s) => Self::Stream(s),
        }
    }
}

/// `request.routeOptions`: the matched route as it was declared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteInfo {
    /// Its methods.
    pub method: Vec<String>,
    /// Its pattern (`/api/x/:id`), prefix included; `None` in a not-found handler.
    pub url: Option<String>,
    pub body_limit: i64,
    pub log_level: Option<Level>,
}

/// The connection of an `Upgrade` request, until a WebSocket takes it.
pub(crate) struct Upgrade {
    pub socket: Socket,
    pub head: Bytes,
}
pub(crate) struct Inner {
    id: String,
    pub context: RefCell<Rc<Context>>,
    params: Rc<Params>,
    query: RefCell<Rc<Query>>,
    raw: IncomingMessage,
    log: Logger,
    body: RefCell<Rc<Body>>,
    /// `kRequestPayloadStream`: what a `preParsing` hook put in the body's place.
    pub payload: RefCell<Option<Readable>>,
    store: RefCell<HashMap<String, Rc<dyn Any>>>,
    pub upgrade: Option<Upgrade>,
    /// `request.ws`, set by the websocket plugin.
    pub ws: Cell<bool>,
}
/// `FastifyRequest`; clones are the same request.
#[derive(Clone)]
pub struct Request(pub(crate) Rc<Inner>);
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Request({} {})", self.method(), self.url())
    }
}

impl Request {
    pub(crate) fn new(id: String, params: Params, raw: IncomingMessage, query: Query, log: Logger, context: Rc<Context>, upgrade: Option<Upgrade>) -> Self {
        Self(Rc::new(Inner {
            id,
            context: RefCell::new(context),
            params: Rc::new(params),
            query: RefCell::new(Rc::new(query)),
            raw,
            log,
            body: RefCell::default(),
            payload: RefCell::default(),
            store: RefCell::default(),
            upgrade,
            ws: Cell::new(false),
        }))
    }
    pub(crate) fn context(&self) -> Rc<Context> {
        self.0.context.borrow().clone()
    }
    /// `a === b`.
    pub fn is_same(&self, other: &Request) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// `request.id`: the `request-id` header, or `req-1`, `req-2`, … in base 36.
    pub fn id(&self) -> &str {
        &self.0.id
    }
    /// `request.raw`: Node's own request.
    pub fn raw(&self) -> &IncomingMessage {
        &self.0.raw
    }
    /// `request.log`: the app's logger, with the request's id.
    pub fn log(&self) -> &Logger {
        &self.0.log
    }
    /// `request.server`: the scope the route was declared in.
    pub fn server(&self) -> Fastify {
        self.context().server.clone()
    }
    /// `request.method`.
    pub fn method(&self) -> String {
        self.0.raw.method()
    }
    /// `request.url`: path and query, as sent.
    pub fn url(&self) -> String {
        self.0.raw.url()
    }
    /// `request.params`.
    pub fn params(&self) -> &Params {
        &self.0.params
    }
    /// `request.params[name]`, decoded; empty when the route has no such parameter. The wildcard is `*`.
    pub fn param(&self, name: &str) -> &str {
        self.0.params.get(name).map_or("", String::as_str)
    }
    /// `request.query`.
    pub fn query(&self) -> Rc<Query> {
        self.0.query.borrow().clone()
    }
    /// `request.query = query`.
    pub fn set_query(&self, query: Query) {
        *self.0.query.borrow_mut() = Rc::new(query);
    }
    /// `request.query[name]` when it is one string.
    pub fn query_str(&self, name: &str) -> Option<String> {
        self.query().get(name).map(str::to_string)
    }
    /// `request.body`: `Undefined` before the `preValidation` hooks run, and without a body.
    pub fn body(&self) -> Rc<Body> {
        self.0.body.borrow().clone()
    }
    /// `request.body = body`.
    pub fn set_body(&self, body: impl Into<Body>) {
        *self.0.body.borrow_mut() = Rc::new(body.into());
    }
    /// `request.body` as JSON; `undefined`, bytes and streams are `None`.
    pub fn body_value(&self) -> Option<Value> {
        self.body().as_value().map(std::borrow::Cow::into_owned)
    }
    /// `request.body as T`: fails when it is not one.
    pub fn body_as<T: DeserializeOwned>(&self) -> Result<T> {
        rt::json::from_value(self.body_value().unwrap_or_default())
    }
    /// `request.headers`: lower-case names.
    pub fn headers(&self) -> Rc<HttpHeaders> {
        self.0.raw.headers()
    }
    /// `request.headers[name]` when it is a string.
    pub fn header(&self, name: &str) -> Option<String> {
        self.0.raw.header(name)
    }
    /// `request.headers[name] = value`.
    pub fn set_header(&self, name: &str, value: &str) {
        self.0.raw.edit_headers(|h| {
            h.set(name, value);
        });
    }
    /// `delete request.headers[name]`.
    pub fn delete_header(&self, name: &str) {
        self.0.raw.edit_headers(|h| h.remove(name));
    }
    /// `request.ip`: the client's address, through the proxies `trustProxy` believes. `None` on a unix socket.
    pub fn ip(&self) -> Option<String> {
        self.ips().pop()?
    }
    /// `request.ips`: from the peer to the client. Only the peer without `trustProxy`.
    pub fn ips(&self) -> Vec<Option<String>> {
        let peer = self.0.raw.remote_address();
        match self.context().server.trust() {
            Some(trust) => proxy_addr::all(peer, self.header("x-forwarded-for").as_deref(), &trust),
            None => vec![peer],
        }
    }
    /// `request.hostname`: `x-forwarded-host` behind a trusted proxy, else the `host` header (with its port).
    pub fn hostname(&self) -> Option<String> {
        self.forwarded("x-forwarded-host").filter(|_| self.ip().is_some()).or_else(|| self.header("host"))
    }
    /// `request.protocol`: `http` or `https`.
    pub fn protocol(&self) -> String {
        let encrypted = || self.0.raw.socket().is_some_and(|s| s.encrypted());
        self.forwarded("x-forwarded-proto").unwrap_or_else(|| if encrypted() { "https" } else { "http" }.into())
    }
    fn forwarded(&self, name: &str) -> Option<String> {
        self.context().server.trust()?;
        let value = self.header(name).filter(|v| !v.is_empty())?;
        Some(rt::str16::trim(value.rsplit(',').next().unwrap_or_default()).to_string())
    }
    /// `request.routeOptions`.
    pub fn route_options(&self) -> RouteInfo {
        let c = self.context();
        let body_limit = c.parser_limit.get().unwrap_or_else(|| c.server.root_body_limit());
        RouteInfo { method: c.method.clone(), url: c.url.clone(), body_limit, log_level: c.log_level }
    }
    /// `request.is404`: no route matched.
    pub fn is_404(&self) -> bool {
        self.context().url.is_none()
    }
    /// `request.ws`: it asks for a WebSocket. Set by the websocket plugin's `onRequest` hook.
    pub fn ws(&self) -> bool {
        self.0.ws.get()
    }
    /// `request[name] = value`, for a decoration (`request.principal = …`).
    pub fn set<T: 'static>(&self, name: &str, value: T) {
        self.0.store.borrow_mut().insert(name.into(), Rc::new(value));
    }
    /// `request[name]`: `None` when it was never set, or holds something that is no `T`.
    pub fn get<T: Clone + 'static>(&self, name: &str) -> Option<T> {
        self.0.store.borrow().get(name)?.downcast_ref::<T>().cloned()
    }
    /// `request[name] = null`.
    pub fn unset(&self, name: &str) {
        let old = self.0.store.borrow_mut().remove(name);
        drop(old);
    }
    /// What the body is read from: the request, or what a `preParsing` hook put in its place.
    pub(crate) fn payload_stream(&self) -> Readable {
        self.0.payload.borrow().clone().unwrap_or_else(|| self.0.raw.as_readable().clone())
    }
}
