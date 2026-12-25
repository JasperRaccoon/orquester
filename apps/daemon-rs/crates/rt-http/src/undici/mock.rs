//! `MockAgent`: answers without a network (`lib/mock`).
use super::errors::{self, invalid_argument};
use super::pool::Pool;
use super::request::{DispatchBody, DispatchOptions, Handler};
use super::{Agent, Dispatch, Entry, Origin};
use crate::common::{HeaderValue, HttpHeaders, status_text};
use bytes::Bytes;
use rt_core::time::set_timeout;
use rt_core::{Error, Promise, Result, spawn};
use rt_js::url::{Url, UrlSearchParams};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What a path, a method, a body, a header or a host is compared to.
#[derive(Clone)]
pub enum Matcher {
    Text(String),
    /// `(value) => boolean`, and what a RegExp is written as.
    With(Rc<dyn Fn(&str) -> bool>),
}
impl Matcher {
    /// `(value) => boolean`.
    pub fn with(f: impl Fn(&str) -> bool + 'static) -> Self {
        Self::With(Rc::new(f))
    }
    fn matches(&self, value: &str) -> bool {
        match self {
            Self::Text(t) => t == value,
            Self::With(f) => f(value),
        }
    }
}
impl From<&str> for Matcher {
    fn from(t: &str) -> Self {
        Self::Text(t.into())
    }
}
impl From<String> for Matcher {
    fn from(t: String) -> Self {
        Self::Text(t)
    }
}

/// The options of `intercept`: which requests it answers.
#[derive(Clone)]
pub struct MockIntercept {
    /// The path with its query.
    pub path: Matcher,
    /// GET by default.
    pub method: Matcher,
    pub body: Option<Matcher>,
    pub headers: Vec<(String, Matcher)>,
}
impl Default for MockIntercept {
    fn default() -> Self {
        Self { path: "/".into(), method: "GET".into(), body: None, headers: vec![] }
    }
}
impl<T: Into<Matcher>> From<T> for MockIntercept {
    fn from(path: T) -> Self {
        Self { path: path.into(), ..Default::default() }
    }
}

/// What a mock answers.
#[derive(Clone, Default)]
pub struct MockReply {
    pub status: u16,
    pub data: Bytes,
    pub headers: HttpHeaders,
    pub trailers: HttpHeaders,
}
/// `replyOptionsCallback`: the answer for this request.
type Answer = Rc<dyn Fn(&DispatchOptions) -> MockReply>;
#[derive(Clone)]
enum Data {
    Reply(MockReply),
    With(Answer),
    Error(Error),
}
struct Mocked {
    on: MockIntercept,
    data: Data,
    invoked: Cell<u32>,
    times: Cell<u32>,
    persist: Cell<bool>,
    delay: Cell<i64>,
    consumed: Cell<bool>,
    pending: Cell<bool>,
}

struct MockInner {
    agent: Agent,
    active: Cell<bool>,
    /// `None` allows every host, a list only the ones it matches.
    net_connect: RefCell<Option<Vec<Matcher>>>,
}
/// `undici.MockAgent`. Clones are the same agent.
#[derive(Clone)]
pub struct MockAgent(Rc<MockInner>);
impl MockAgent {
    /// `new MockAgent({ agent })`: over an agent of its own by default. That agent answers from the mocks too.
    pub fn new(agent: Option<Agent>) -> Self {
        Self(Rc::new(MockInner { agent: agent.unwrap_or_default(), active: Cell::new(true), net_connect: RefCell::default() }))
    }
    /// `get(origin)`: the mocks of `https://host`, the same ones each time.
    pub fn get(&self, origin: &str) -> Result<MockPool> {
        if let Some(e) = self.0.agent.0.clients.borrow().get(origin)
            && let Origin::Mock(m) = &e.origin
        {
            return Ok(m.clone());
        }
        let pool = MockPool(Rc::new(PoolInner {
            pool: Pool::new(origin, &self.0.agent.0.options)?,
            origin: origin.into(),
            agent: Rc::downgrade(&self.0),
            mocked: RefCell::default(),
        }));
        let entry = Entry { origin: Origin::Mock(pool.clone()), count: Cell::new(0) };
        self.0.agent.0.clients.borrow_mut().insert(origin.into(), Rc::new(entry));
        Ok(pool)
    }
    /// `disableNetConnect()`: what no mock answers fails.
    pub fn disable_net_connect(&self) {
        *self.0.net_connect.borrow_mut() = Some(vec![]);
    }
    /// `enableNetConnect(host)`: what no mock answers is really sent, to this host or (without one) to any.
    pub fn enable_net_connect(&self, host: Option<Matcher>) {
        let mut all = self.0.net_connect.borrow_mut();
        match host {
            None => *all = None,
            Some(m) => all.get_or_insert_default().push(m),
        }
    }
    /// `deactivate()`: everything is really sent.
    pub fn deactivate(&self) {
        self.0.active.set(false);
    }
    /// `activate()`.
    pub fn activate(&self) {
        self.0.active.set(true);
    }
    /// `pendingInterceptors().length`: mocks that were not asked as often as they should.
    pub fn pending_interceptors(&self) -> usize {
        self.pending().len()
    }
    fn pending(&self) -> Vec<(String, Rc<Mocked>)> {
        let all: Vec<_> = self.0.agent.0.clients.borrow().values().filter_map(|e| if let Origin::Mock(m) = &e.origin { Some(m.clone()) } else { None }).collect();
        all.iter().flat_map(|m| m.0.mocked.borrow().iter().filter(|d| d.pending.get()).map(|d| (m.0.origin.clone(), d.clone())).collect::<Vec<_>>()).collect()
    }
    /// `assertNoPendingInterceptors()`: an error with a table of them.
    pub fn assert_no_pending_interceptors(&self) -> Result<()> {
        let pending = self.pending();
        if pending.is_empty() {
            return Ok(());
        }
        let quoted = |m: &Matcher| match m {
            Matcher::Text(t) => format!("'{t}'"),
            Matcher::With(_) => "[Function]".into(),
        };
        let mut rows = vec![["(index)", "Method", "Origin", "Path", "Status code", "Persistent", "Invocations", "Remaining"].map(String::from)];
        for (i, (origin, d)) in pending.iter().enumerate() {
            let status = if let Data::Reply(r) = &d.data { r.status.to_string() } else { "undefined".into() };
            let (persist, invoked) = (d.persist.get(), d.invoked.get());
            let left = if persist { "Infinity".into() } else { (d.times.get() - invoked).to_string() };
            let mark = if persist { "'\u{2705}'" } else { "'\u{274c}'" };
            rows.push([i.to_string(), quoted(&d.on.method), format!("'{origin}'"), quoted(&d.on.path), status, mark.into(), invoked.to_string(), left]);
        }
        // The two marks are two columns wide.
        let width = |t: &str| t.chars().map(|c| if matches!(c, '\u{2705}' | '\u{274c}') { 2 } else { 1 }).sum::<usize>();
        let widths: Vec<usize> = (0..8).map(|c| rows.iter().map(|r| width(&r[c])).max().unwrap_or(0) + 2).collect();
        let line = |l: &str, m: &str, r: &str| format!("{l}{}{r}\n", widths.iter().map(|w| "\u{2500}".repeat(*w)).collect::<Vec<_>>().join(m));
        let mut table = line("\u{250c}", "\u{252c}", "\u{2510}");
        for (i, row) in rows.iter().enumerate() {
            let cells: Vec<String> = row.iter().zip(&widths).map(|(t, w)| format!(" {t}{}", " ".repeat(w - 1 - width(t)))).collect();
            table.push_str(&format!("\u{2502}{}\u{2502}\n", cells.join("\u{2502}")));
            if i == 0 {
                table.push_str(&line("\u{251c}", "\u{253c}", "\u{2524}"));
            }
        }
        table.push_str(&line("\u{2514}", "\u{2534}", "\u{2518}"));
        let (noun, is) = if pending.len() == 1 { ("interceptor", "is") } else { ("interceptors", "are") };
        Err(Error::node("UndiciError", "UND_ERR", format!("{} {noun} {is} pending:\n\n{}", pending.len(), table.trim_end())))
    }
    /// `dispatch(options, handler)`.
    pub fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        match self.get(&options.origin) {
            Ok(_) => self.0.agent.dispatch_original(options, handler),
            Err(e) => {
                handler.on_error(e);
                false
            }
        }
    }
    /// `close()`.
    pub fn close(&self) -> Promise<Result<()>> {
        self.0.agent.close()
    }
}
impl Dispatch for MockAgent {
    fn dispatch(&self, options: DispatchOptions, handler: Rc<dyn Handler>) -> bool {
        self.dispatch(options, handler)
    }
    fn close(&self) -> Promise<Result<()>> {
        self.close()
    }
    fn destroy(&self, error: Option<Error>) -> Promise<Result<()>> {
        self.0.agent.destroy_with(error)
    }
}

struct PoolInner {
    pool: Rc<Pool>,
    origin: String,
    agent: Weak<MockInner>,
    mocked: RefCell<Vec<Rc<Mocked>>>,
}
/// `undici.MockPool`: the mocks of one origin.
#[derive(Clone)]
pub struct MockPool(Rc<PoolInner>);
impl MockPool {
    pub(super) fn pool(&self) -> &Rc<Pool> {
        &self.0.pool
    }
    /// `intercept({ path, method, body, headers })`: a path alone means GET.
    pub fn intercept(&self, on: impl Into<MockIntercept>) -> MockInterceptor {
        let mut on = on.into();
        if let Matcher::Text(path) = &on.path
            && let Ok(u) = Url::parse_with_base(path, "data://")
        {
            on.path = Matcher::Text(format!("{}{}", u.pathname(), u.search()));
        }
        if let Matcher::Text(m) = &on.method {
            on.method = Matcher::Text(m.to_uppercase());
        }
        MockInterceptor { pool: self.0.clone(), on, headers: HttpHeaders::new(), trailers: HttpHeaders::new(), content_length: false }
    }
    pub(super) fn close(&self) -> Promise<Result<()>> {
        let this = self.clone();
        let closed = self.0.pool.close();
        spawn(async move {
            closed.await?;
            if let Some(a) = this.0.agent.upgrade() {
                a.agent.0.clients.borrow_mut().shift_remove(&this.0.origin);
            }
            Ok(())
        })
    }
    pub(super) fn dispatch(&self, options: DispatchOptions, handler: &Rc<dyn Handler>) -> Result<bool> {
        let agent = self.0.agent.upgrade();
        let Some(agent) = agent.filter(|a| a.active.get()) else {
            return self.0.pool.dispatch(options, handler.clone());
        };
        let mocked = match self.find(&options) {
            Ok(m) => m,
            Err(text) => {
                let origin = &self.0.origin;
                let host = Url::parse(origin).map(|u| u.host().to_string()).unwrap_or_default();
                let refused = {
                    let net = agent.net_connect.borrow();
                    match &*net {
                        Some(all) if all.is_empty() => Some("net.connect disabled"),
                        Some(all) if !all.iter().any(|m| m.matches(&host)) => Some("net.connect is not enabled for this origin"),
                        _ => None,
                    }
                };
                return match refused {
                    Some(why) => Err(errors::mock_not_matched(format!("{text}: subsequent request to origin {origin} was not allowed ({why})"))),
                    None => self.0.pool.dispatch(options, handler.clone()),
                };
            }
        };
        mocked.invoked.set(mocked.invoked.get() + 1);
        let (invoked, times) = (mocked.invoked.get(), mocked.times.get());
        mocked.consumed.set(!mocked.persist.get() && invoked >= times);
        mocked.pending.set(invoked < times);
        let reply = match &mocked.data {
            Data::Reply(r) => r.clone(),
            Data::With(f) => f(&options),
            Data::Error(e) => {
                self.forget(&mocked);
                handler.on_error(e.clone());
                return Ok(true);
            }
        };
        let (this, handler) = (self.clone(), handler.clone());
        let delay = mocked.delay.get();
        let answer = move || {
            let h = handler.clone();
            handler.on_connect(Rc::new(move |e| h.on_error(e.unwrap_or_else(errors::request_aborted))));
            let text = status_text(i64::from(reply.status)).unwrap_or("unknown");
            if let Err(e) = handler.on_headers(reply.status, &raw(&reply.headers), Rc::new(|| {}), text) {
                handler.on_error(e);
                return;
            }
            handler.on_data(reply.data);
            handler.on_complete(&raw(&reply.trailers));
            this.forget(&mocked);
        };
        if delay > 0 {
            set_timeout(delay, answer);
        } else {
            answer();
        }
        Ok(true)
    }
    /// `getMockDispatch`: the first mock left for this request, or what did not match.
    fn find(&self, o: &DispatchOptions) -> std::result::Result<Rc<Mocked>, String> {
        let path = sorted_query(&o.path);
        let on = format!("on path '{path}'");
        let mut left: Vec<_> = self.0.mocked.borrow().iter().filter(|d| !d.consumed.get()).cloned().collect();
        left.retain(|d| match &d.on.path {
            Matcher::Text(p) => sorted_query(p) == path,
            f @ Matcher::With(_) => f.matches(&path),
        });
        if left.is_empty() {
            return Err(format!("Mock dispatch not matched for path '{path}'"));
        }
        left.retain(|d| d.on.method.matches(&o.method));
        if left.is_empty() {
            return Err(format!("Mock dispatch not matched for method '{}' {on}", o.method));
        }
        let body = match &o.body {
            Some(DispatchBody::Bytes(b)) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        };
        left.retain(|d| d.on.body.as_ref().is_none_or(|m| body.as_deref().is_some_and(|b| m.matches(b))));
        if left.is_empty() {
            return Err(format!("Mock dispatch not matched for body '{}' {on}", body.as_deref().unwrap_or("undefined")));
        }
        let headers: Vec<(String, HeaderValue)> = o.headers.clone().entries();
        let one = |name: &str| headers.iter().rev().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.to_string());
        left.retain(|d| d.on.headers.iter().all(|(name, m)| one(name).is_some_and(|v| m.matches(&v))));
        left.into_iter().next().ok_or_else(|| {
            let headers: HttpHeaders = headers.into_iter().collect();
            format!("Mock dispatch not matched for headers '{}' {on}", rt_js::json::stringify(&headers))
        })
    }
    fn forget(&self, mocked: &Rc<Mocked>) {
        if mocked.consumed.get() {
            self.0.mocked.borrow_mut().retain(|d| !Rc::ptr_eq(d, mocked));
        }
    }
}
/// `safeUrl`: the order of a query does not matter.
fn sorted_query(path: &str) -> String {
    match path.split_once('?') {
        Some((before, query)) if !query.contains('?') => {
            let mut q = UrlSearchParams::parse(query);
            q.sort();
            format!("{before}?{q}")
        }
        _ => path.to_string(),
    }
}
fn raw(headers: &HttpHeaders) -> Vec<String> {
    let latin1 = |t: &str| t.bytes().map(char::from).collect::<String>();
    headers.iter().flat_map(|(name, v)| v.values().flat_map(move |v| [latin1(name), latin1(v)]).collect::<Vec<_>>()).collect()
}

/// What `intercept` answers: say here what the answer is.
pub struct MockInterceptor {
    pool: Rc<PoolInner>,
    on: MockIntercept,
    headers: HttpHeaders,
    trailers: HttpHeaders,
    content_length: bool,
}
impl MockInterceptor {
    /// `defaultReplyHeaders(headers)`.
    pub fn default_reply_headers(mut self, headers: impl Into<HttpHeaders>) -> Self {
        self.headers = headers.into();
        self
    }
    /// `defaultReplyTrailers(trailers)`.
    pub fn default_reply_trailers(mut self, trailers: impl Into<HttpHeaders>) -> Self {
        self.trailers = trailers.into();
        self
    }
    /// `replyContentLength()`: adds a `content-length`.
    pub fn reply_content_length(mut self) -> Self {
        self.content_length = true;
        self
    }
    /// `reply(status, data)`.
    pub fn reply(&self, status: u16, data: impl Into<Bytes>) -> MockScope {
        self.reply_with_headers(status, data, ())
    }
    /// `reply(status, data, { headers })`.
    pub fn reply_with_headers(&self, status: u16, data: impl Into<Bytes>, headers: impl Into<HttpHeaders>) -> MockScope {
        self.reply_full(MockReply { status, data: data.into(), headers: headers.into(), trailers: HttpHeaders::new() })
    }
    /// `reply(status, data, { headers, trailers })`.
    pub fn reply_full(&self, reply: MockReply) -> MockScope {
        self.add(Data::Reply(self.defaults()(reply)))
    }
    /// `reply((options) => ({ statusCode, data, … }))`: asked for each request.
    pub fn reply_with(&self, f: impl Fn(&DispatchOptions) -> MockReply + 'static) -> MockScope {
        let defaults = self.defaults();
        self.add(Data::With(Rc::new(move |o| defaults(f(o)))))
    }
    /// `replyWithError(error)`: the request fails with it.
    pub fn reply_with_error(&self, error: Error) -> MockScope {
        self.add(Data::Error(error))
    }
    fn defaults(&self) -> impl Fn(MockReply) -> MockReply + 'static {
        let (headers, trailers, content_length) = (self.headers.clone(), self.trailers.clone(), self.content_length);
        move |r| {
            let mut all = headers.clone();
            if content_length {
                all.set("content-length", r.data.len());
            }
            all.0.extend(r.headers.0);
            let mut after = trailers.clone();
            after.0.extend(r.trailers.0);
            MockReply { headers: all, trailers: after, ..r }
        }
    }
    fn add(&self, data: Data) -> MockScope {
        let mocked = Rc::new(Mocked {
            on: self.on.clone(),
            data,
            invoked: Cell::new(0),
            times: Cell::new(1),
            persist: Cell::new(false),
            delay: Cell::new(0),
            consumed: Cell::new(false),
            pending: Cell::new(true),
        });
        self.pool.mocked.borrow_mut().push(mocked.clone());
        MockScope(mocked)
    }
}
/// How often and when a mock answers: once and at once by default.
#[derive(Clone)]
pub struct MockScope(Rc<Mocked>);
impl MockScope {
    /// `delay(ms)`.
    pub fn delay(self, ms: i64) -> Self {
        self.0.delay.set(ms);
        self
    }
    /// `persist()`: for ever.
    pub fn persist(self) -> Self {
        self.0.persist.set(true);
        self
    }
    /// `times(n)`.
    pub fn times(self, n: u32) -> Result<Self> {
        if n == 0 {
            return Err(invalid_argument("repeatTimes must be a valid integer > 0"));
        }
        self.0.times.set(n);
        Ok(self)
    }
}
