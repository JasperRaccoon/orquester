//! Browsers without a browser, for the tests of code that drives one. The traits [`Browser`], [`Page`] and [`CDPSession`]
//! can also be implemented outright: only what has no default is needed.
use crate::browser::{Browser, BrowserEvents};
use crate::connection::{CDPSession, CommandOptions};
use crate::events::CDPSessionEvents;
use crate::frame::{Frame, GoToOptions};
use crate::frame_manager::FrameManager;
use crate::http_response::HTTPResponse;
use crate::page::{NewDocumentScriptEvaluation, Page, PageEvents};
use crate::transport::{ConnectionTransport, OnClose, OnMessage, TransportCallbacks};
use crate::util::this;
use crate::Async;
use rt::{Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// A session whose commands `send` answers; `session.events().emit("Page.screencastFrame", &params)` tells an event.
pub struct FakeCDPSession {
    events: CDPSessionEvents,
    send: Box<dyn Fn(&str, &Value) -> Async<Value>>,
    /// Every command sent, with its params.
    pub sent: RefCell<Vec<(String, Value)>>,
    detached: Cell<bool>,
}
impl FakeCDPSession {
    pub fn new(send: impl Fn(&str, &Value) -> Async<Value> + 'static) -> Rc<Self> {
        Rc::new(Self { events: CDPSessionEvents::default(), send: Box::new(send), sent: RefCell::default(), detached: Cell::new(false) })
    }
}
impl CDPSession for FakeCDPSession {
    fn send_with(&self, method: &str, params: Value, _options: CommandOptions) -> Async<Value> {
        self.sent.borrow_mut().push((method.to_owned(), params.clone()));
        (self.send)(method, &params)
    }
    fn events(&self) -> &CDPSessionEvents {
        &self.events
    }
    fn detach(&self) -> Async<()> {
        self.detached.set(true);
        self.events.disconnected.emit(&());
        Promise::resolved(Ok(()))
    }
    fn detached(&self) -> bool {
        self.detached.get()
    }
    fn id(&self) -> String {
        "fake-session".into()
    }
}

/// A page that goes nowhere: every navigation resolves with `None`, and `create_cdp_session` gives `cdp`.
pub struct FakePage {
    this: Weak<Self>,
    events: PageEvents,
    browser: Rc<dyn Browser>,
    cdp: Rc<dyn CDPSession>,
    main_frame: Rc<Frame>,
    title: RefCell<String>,
    closed: Cell<bool>,
    /// The URLs given to `goto`.
    pub visited: RefCell<Vec<String>>,
}
impl FakePage {
    /// At `about:blank`, with no title.
    pub fn new(browser: Rc<dyn Browser>, cdp: Rc<dyn CDPSession>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            events: PageEvents::default(),
            browser,
            cdp,
            main_frame: fake_frame("about:blank"),
            title: RefCell::default(),
            closed: Cell::new(false),
            visited: RefCell::default(),
        })
    }
    /// What `page.url()` says from now on.
    pub fn set_url(&self, url: &str) {
        self.main_frame.set_url(url);
    }
    /// What `page.title()` resolves with from now on.
    pub fn set_title(&self, title: &str) {
        *self.title.borrow_mut() = title.to_owned();
    }
}
/// A frame of no page, at `url`: a `framenavigated` of another frame, say.
pub fn fake_frame(url: &str) -> Rc<Frame> {
    let frame = Frame::new(Weak::<FrameManager>::new(), &Rc::default(), "fake-frame", None, None);
    frame.set_url(url);
    frame
}
impl Page for FakePage {
    fn events(&self) -> &PageEvents {
        &self.events
    }
    fn browser(&self) -> Rc<dyn Browser> {
        self.browser.clone()
    }
    fn main_frame(&self) -> Option<Rc<Frame>> {
        Some(self.main_frame.clone())
    }
    fn is_closed(&self) -> bool {
        self.closed.get()
    }
    fn close(&self) -> Async<()> {
        if !self.closed.get() {
            let page = this(&self.this);
            page.events.close.emit(&());
            page.closed.set(true);
        }
        Promise::resolved(Ok(()))
    }
    fn title(&self) -> Async<String> {
        Promise::resolved(Ok(self.title.borrow().clone()))
    }
    fn create_cdp_session(&self) -> Async<Rc<dyn CDPSession>> {
        Promise::resolved(Ok(self.cdp.clone()))
    }
    fn goto(&self, url: &str, _options: GoToOptions) -> Async<Option<HTTPResponse>> {
        self.visited.borrow_mut().push(url.to_owned());
        Promise::resolved(Ok(None))
    }
    fn go_back(&self, _options: crate::WaitForOptions) -> Async<Option<HTTPResponse>> {
        Promise::resolved(Ok(None))
    }
    fn go_forward(&self, _options: crate::WaitForOptions) -> Async<Option<HTTPResponse>> {
        Promise::resolved(Ok(None))
    }
    fn reload(&self, _options: crate::WaitForOptions) -> Async<Option<HTTPResponse>> {
        Promise::resolved(Ok(None))
    }
    fn evaluate_on_new_document(&self, _source: &str) -> Async<NewDocumentScriptEvaluation> {
        Promise::resolved(Ok(NewDocumentScriptEvaluation { identifier: "1".into() }))
    }
    fn remove_script_to_evaluate_on_new_document(&self, _identifier: &str) -> Async<()> {
        Promise::resolved(Ok(()))
    }
}

type NewPage = Box<dyn Fn(Rc<dyn Browser>) -> Async<Rc<dyn Page>>>;
/// A browser whose pages `new_page` makes.
pub struct FakeBrowser {
    this: Weak<Self>,
    events: BrowserEvents,
    new_page: NewPage,
    connected: Cell<bool>,
    ws_endpoint: String,
}
impl FakeBrowser {
    /// `new_page` is given the browser: `|b| Promise::resolved(Ok(FakePage::new(b, cdp)))`.
    pub fn new(ws_endpoint: &str, new_page: impl Fn(Rc<dyn Browser>) -> Async<Rc<dyn Page>> + 'static) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            events: BrowserEvents::default(),
            new_page: Box::new(new_page),
            connected: Cell::new(true),
            ws_endpoint: ws_endpoint.to_owned(),
        })
    }
}
impl Browser for FakeBrowser {
    fn events(&self) -> &BrowserEvents {
        &self.events
    }
    fn new_page(&self) -> Async<Rc<dyn Page>> {
        let browser: Rc<Self> = this(&self.this);
        (self.new_page)(browser)
    }
    fn close(&self) -> Async<()> {
        self.disconnect()
    }
    fn disconnect(&self) -> Async<()> {
        if self.connected.replace(false) {
            self.events.disconnected.emit(&());
        }
        Promise::resolved(Ok(()))
    }
    fn connected(&self) -> bool {
        self.connected.get()
    }
    fn ws_endpoint(&self) -> String {
        self.ws_endpoint.clone()
    }
}

/// A scripted Chromium, for `connect({ transport })`: `on_send` is given every command puppeteer sends, whole
/// (`{ method, params, id, sessionId }`), and answers with [`answer`](Self::answer) and [`emit`](Self::emit).
pub struct FakeTransport {
    callbacks: TransportCallbacks,
    on_send: Box<dyn Fn(&FakeTransport, Value) -> Result<()>>,
    closed: Cell<bool>,
}
impl FakeTransport {
    pub fn new(on_send: impl Fn(&FakeTransport, Value) -> Result<()> + 'static) -> Rc<Self> {
        Rc::new(Self { callbacks: TransportCallbacks::default(), on_send: Box::new(on_send), closed: Cell::new(false) })
    }
    /// Answers `command` with `result`.
    pub fn answer(&self, command: &Value, result: Value) {
        let mut message = json!({ "id": command["id"], "result": result });
        if let Some(session) = command.get("sessionId") {
            message["sessionId"] = session.clone();
        }
        self.message(&message);
    }
    /// Tells an event, of the browser or of a session.
    pub fn emit(&self, session: Option<&str>, method: &str, params: Value) {
        let mut message = json!({ "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        self.message(&message);
    }
    /// Any message at all.
    pub fn message(&self, message: &Value) {
        self.callbacks.message(&rt::json::stringify(message));
    }
    /// The browser is gone.
    pub fn hang_up(&self) {
        self.callbacks.closed();
    }
    /// `close()` was called.
    pub fn closed(&self) -> bool {
        self.closed.get()
    }
}
impl ConnectionTransport for FakeTransport {
    fn send(&self, message: &str) -> Result<()> {
        (self.on_send)(self, rt::json::parse(message)?)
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
