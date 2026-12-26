//! `api/Page.ts` and `cdp/Page.ts`.
use crate::browser::{Browser, CdpBrowser};
use crate::connection::{CDPSession, CdpCDPSession};
use crate::console_message::{ConsoleMessage, handles};
use crate::dialog::Dialog;
use crate::emulation::EmulationManager;
use crate::errors::is_target_closed;
use crate::events::Subscriptions;
use crate::frame::{Frame, GoToOptions, WaitForOptions};
use crate::frame_manager::FrameManager;
use crate::http_request::HTTPRequest;
use crate::http_response::HTTPResponse;
use crate::isolated_world::{IsolatedWorld, Thrown, thrown};
use crate::screenshot::{self, ScreenshotOptions};
use crate::target::Target;
use crate::target_manager::TargetManager;
use crate::util::{TimeoutSettings, this};
use crate::value::{JSHandle, JsValue, release_object, text_or_empty};
use crate::worker::WebWorker;
use crate::{Async, fail};
use indexmap::IndexMap;
use rt::events::{Emitter, Subscription};
use rt::{Error, LocalBoxFuture, Result};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};

/// `Viewport`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Viewport {
    pub width: i64,
    pub height: i64,
    /// 1 by default.
    pub device_scale_factor: Option<f64>,
    pub is_mobile: bool,
    pub is_landscape: bool,
    pub has_touch: bool,
}

/// `pageerror`: what a script of the page threw and nobody caught.
#[derive(Clone, Debug, PartialEq)]
pub enum PageError {
    /// An `Error` (or another object). `stack` is `<name>: <message>` and a line for each frame.
    Error { name: String, message: String, stack: String },
    /// `throw "text"`.
    Value(JsValue),
}
/// `String(error)`.
impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error { name, message, .. } => fmt::Display::fmt(&Error::named(name.clone(), message.clone()), f),
            Self::Value(v) => fmt::Display::fmt(v, f),
        }
    }
}

/// The `request` event. A listener says how an intercepted request goes on; they run one after the other.
#[derive(Default)]
pub struct RequestEvent(Emitter<HTTPRequest>);
impl RequestEvent {
    /// `page.on("request", (request) => …)`.
    pub fn on(&self, f: impl Fn(&HTTPRequest) + 'static) -> Subscription {
        self.on_async(move |request| {
            f(&request);
            Box::pin(std::future::ready(()))
        })
    }
    /// `page.on("request", async (request) => …)`: the next listener waits for this one.
    pub fn on_async(&self, f: impl Fn(HTTPRequest) -> LocalBoxFuture<'static, ()> + 'static) -> Subscription {
        let f = Rc::new(f);
        self.0.on(move |request| {
            let (f, r) = (f.clone(), request.clone());
            request.enqueue_intercept_action(Box::new(move || f(r)));
        })
    }
    /// `page.listenerCount("request")`.
    pub fn listener_count(&self) -> usize {
        self.0.listener_count()
    }
    /// `page.removeAllListeners("request")`.
    pub fn remove_all(&self) {
        self.0.remove_all();
    }
}

/// What a page tells (`PageEvent`), one emitter per event, named as in TS.
#[derive(Default)]
pub struct PageEvents {
    /// `close`: `is_closed()` is true only after the listeners ran.
    pub close: Emitter<()>,
    /// `console`: also of its workers.
    pub console: Emitter<ConsoleMessage>,
    /// `dialog`: the page waits until a listener accepts or dismisses it.
    pub dialog: Emitter<Dialog>,
    pub domcontentloaded: Emitter<()>,
    /// `error`: the page crashed.
    pub error: Emitter<Error>,
    pub frameattached: Emitter<Rc<Frame>>,
    pub framedetached: Emitter<Rc<Frame>>,
    /// `framenavigated`: also to another place in the same document.
    pub framenavigated: Emitter<Rc<Frame>>,
    pub load: Emitter<()>,
    /// `pageerror`: also of its workers.
    pub pageerror: Emitter<PageError>,
    /// `popup`: a page this one opened.
    pub popup: Emitter<Option<Rc<dyn Page>>>,
    pub request: RequestEvent,
    pub requestservedfromcache: Emitter<HTTPRequest>,
    pub requestfailed: Emitter<HTTPRequest>,
    /// `requestfinished`: its body was loaded, whatever the status.
    pub requestfinished: Emitter<HTTPRequest>,
    pub response: Emitter<HTTPResponse>,
    pub workercreated: Emitter<Rc<WebWorker>>,
    pub workerdestroyed: Emitter<Rc<WebWorker>>,
}
impl PageEvents {
    fn clear(&self) {
        [&self.close, &self.domcontentloaded, &self.load].iter().for_each(|e| e.remove_all());
        [&self.frameattached, &self.framedetached, &self.framenavigated].iter().for_each(|e| e.remove_all());
        [&self.requestservedfromcache, &self.requestfailed, &self.requestfinished].iter().for_each(|e| e.remove_all());
        [&self.workercreated, &self.workerdestroyed].iter().for_each(|e| e.remove_all());
        self.console.remove_all();
        self.dialog.remove_all();
        self.error.remove_all();
        self.pageerror.remove_all();
        self.popup.remove_all();
        self.request.remove_all();
        self.response.remove_all();
    }
}

/// `{ identifier }`, what `evaluateOnNewDocument` gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDocumentScriptEvaluation {
    pub identifier: String,
}

fn unsupported<T: Clone + 'static>(method: &str) -> Async<T> {
    fail(Error::type_error(format!("page.{method} is not a function")))
}
/// `Page`. Every method that returns a promise starts now, awaited or not. A test's own page implements what the code
/// under test calls; anything else rejects.
pub trait Page {
    /// `page.on(…)`: `page.events().framenavigated.on(|frame| …)`.
    fn events(&self) -> &PageEvents;
    /// `page.browser()`; tell browsers apart with [`same`](crate::same).
    fn browser(&self) -> Rc<dyn Browser>;
    /// `page.url()`: the main frame's.
    fn url(&self) -> String {
        self.main_frame().map(|f| f.url()).unwrap_or_default()
    }
    /// `page.mainFrame()`: `None` only when the page was gone before its first frame was known.
    fn main_frame(&self) -> Option<Rc<Frame>> {
        None
    }
    /// `page.isClosed()`.
    fn is_closed(&self) -> bool {
        false
    }
    /// `page.close()`: resolves once it is gone. `beforeunload` handlers do not run.
    fn close(&self) -> Async<()> {
        unsupported("close")
    }
    /// `page.title()`.
    fn title(&self) -> Async<String> {
        unsupported("title")
    }
    /// `page.createCDPSession()`.
    fn create_cdp_session(&self) -> Async<Rc<dyn CDPSession>> {
        unsupported("createCDPSession")
    }
    /// `page.goto(url, options)`: see [`Frame::goto`].
    fn goto(&self, _url: &str, _options: GoToOptions) -> Async<Option<HTTPResponse>> {
        unsupported("goto")
    }
    /// `page.goBack(options)`: `History entry to navigate to not found.` when there is none.
    fn go_back(&self, _options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        unsupported("goBack")
    }
    /// `page.goForward(options)`.
    fn go_forward(&self, _options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        unsupported("goForward")
    }
    /// `page.reload(options)`.
    fn reload(&self, _options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        unsupported("reload")
    }
    /// `page.waitForNavigation(options)`: it listens from now on.
    fn wait_for_navigation(&self, _options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        unsupported("waitForNavigation")
    }
    /// `page.evaluate(expression)`: its value, awaited when it is a promise. What it throws, this rejects with.
    fn evaluate(&self, _expression: &str) -> Async<JsValue> {
        unsupported("evaluate")
    }
    /// `page.evaluateOnNewDocument(source)`: runs in every document from now on, before its own scripts.
    fn evaluate_on_new_document(&self, _source: &str) -> Async<NewDocumentScriptEvaluation> {
        unsupported("evaluateOnNewDocument")
    }
    /// `page.removeScriptToEvaluateOnNewDocument(identifier)`.
    fn remove_script_to_evaluate_on_new_document(&self, _identifier: &str) -> Async<()> {
        unsupported("removeScriptToEvaluateOnNewDocument")
    }
    /// `page.content()`: the document as HTML.
    fn content(&self) -> Async<String> {
        unsupported("content")
    }
    /// `page.setContent(html, options)`.
    fn set_content(&self, _html: &str, _options: WaitForOptions) -> Async<()> {
        unsupported("setContent")
    }
    /// `page.bringToFront()`.
    fn bring_to_front(&self) -> Async<()> {
        unsupported("bringToFront")
    }
    /// `page.frames()`: all of them, in no order to rely on.
    fn frames(&self) -> Vec<Rc<Frame>> {
        self.main_frame().into_iter().collect()
    }
    /// `page.target()`: `None` for a page that is not a real one.
    fn target(&self) -> Option<Rc<Target>> {
        None
    }
    /// `page.setViewport(viewport)`: loads the page again when `is_mobile` or `has_touch` changes.
    fn set_viewport(&self, _viewport: Option<Viewport>) -> Async<()> {
        unsupported("setViewport")
    }
    /// `page.viewport()`.
    fn viewport(&self) -> Option<Viewport> {
        None
    }
    /// `page.setRequestInterception(value)`: from now on every request waits for a `request` listener to continue,
    /// answer or abort it.
    fn set_request_interception(&self, _value: bool) -> Async<()> {
        unsupported("setRequestInterception")
    }
    /// `page.screenshot({ …options, encoding: "base64" })`.
    fn screenshot_base64(&self, _options: ScreenshotOptions) -> Async<String> {
        unsupported("screenshot")
    }
    /// `page.screenshot(options)`: the image, written to `options.path` too.
    fn screenshot(&self, options: ScreenshotOptions) -> Async<Vec<u8>> {
        let path = options.path.clone();
        let data = self.screenshot_base64(options);
        rt::spawn(async move {
            let image = rt::base64::decode(data.await?);
            if let Some(path) = path.filter(|p| !p.is_empty()) {
                rt::fs::write_file(&path, &image).await?;
            }
            Ok(image)
        })
    }
    /// `page.setDefaultTimeout(ms)`; 0 is no timeout.
    fn set_default_timeout(&self, _ms: i64) {}
    /// `page.setDefaultNavigationTimeout(ms)`; 0 is no timeout.
    fn set_default_navigation_timeout(&self, _ms: i64) {}
    /// `page.workers()`.
    fn workers(&self) -> Vec<Rc<WebWorker>> {
        Vec::new()
    }
}

pub(crate) struct CdpPage {
    this: Weak<Self>,
    browser: Rc<CdpBrowser>,
    targets: Rc<TargetManager>,
    client: RefCell<Rc<CdpCDPSession>>,
    target: RefCell<Rc<Target>>,
    tab_client: Rc<CdpCDPSession>,
    tab_target: Rc<Target>,
    timeout_settings: Rc<TimeoutSettings>,
    frames: OnceCell<Rc<FrameManager>>,
    emulation: Rc<EmulationManager>,
    viewport: RefCell<Option<Viewport>>,
    workers: RefCell<IndexMap<String, Rc<WebWorker>>>,
    closed: Cell<bool>,
    frames_gone: Cell<bool>,
    events: PageEvents,
    subscriptions: Subscriptions,
}
impl CdpPage {
    /// `CdpPage._create`.
    pub(crate) async fn create(client: Rc<CdpCDPSession>, target: Rc<Target>, default_viewport: Option<Viewport>) -> Result<Rc<Self>> {
        let page = Self::new(client, target)?;
        page.initialize().await?;
        if let Some(v) = default_viewport {
            match page.set_viewport(Some(v)).await {
                Err(e) if !is_target_closed(&e) => return Err(e),
                _ => {}
            }
        }
        Ok(page)
    }
    fn new(client: Rc<CdpCDPSession>, target: Rc<Target>) -> Result<Rc<Self>> {
        let tab_client = client.parent_session().ok_or_else(|| Error::new("Tab target session is not defined."))?;
        let tab_target = tab_client.target().ok_or_else(|| Error::new("Target must exist"))?;
        let targets = target.manager().ok_or_else(|| Error::new("targetManager is not initialized"))?;
        let browser = target.browser_context().cdp_browser().clone();
        let page = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            targets,
            client: RefCell::new(client.clone()),
            target: RefCell::new(target.clone()),
            tab_client,
            tab_target,
            timeout_settings: Rc::default(),
            frames: OnceCell::new(),
            emulation: EmulationManager::new(&client),
            viewport: RefCell::default(),
            workers: RefCell::default(),
            closed: Cell::new(false),
            frames_gone: Cell::new(false),
            events: PageEvents::default(),
            subscriptions: Subscriptions::default(),
            browser,
        });
        let frames = FrameManager::new(&client, page.this.clone(), page.timeout_settings.clone(), page.browser.network_enabled());
        _ = page.frames.set(frames.clone());
        let network = &frames.network;
        page.forward(&network.request, |p, r| _ = p.events.request.0.emit(r));
        page.forward(&network.request_served_from_cache, |p, r| _ = p.events.requestservedfromcache.emit(r));
        page.forward(&network.response, |p, r| _ = p.events.response.emit(r));
        page.forward(&network.request_failed, |p, r| _ = p.events.requestfailed.emit(r));
        page.forward(&network.request_finished, |p, r| _ = p.events.requestfinished.emit(r));
        page.forward(&page.tab_client.events().swapped, |p, session| {
            let (p, session) = (this(&p.this), session.clone());
            rt::spawn(async move { p.on_activation(&session).await }).detach();
        });
        page.forward(&page.tab_client.events().ready, |p, session| {
            if session.target().and_then(|t| t.subtype()).as_deref() == Some("prerender") {
                let (network, s) = (p.frame_manager().network.clone(), session.clone());
                rt::spawn(async move { network.add_client(&s).await }).detach();
                p.emulation.register_speculative_session(session);
            }
        });
        page.forward(&page.targets.gone, |p, target| {
            let id = target.session().map(|s| s.id()).unwrap_or_default();
            let worker = p.workers.borrow_mut().shift_remove(&id);
            if let Some(w) = worker {
                p.events.workerdestroyed.emit(&w);
            }
        });
        // This keeps the page alive until its tab closes, or the browser is gone.
        let (p, closed) = (page.clone(), page.tab_target.closed.promise());
        rt::spawn(async move {
            if closed.await {
                p.events.close.emit(&());
                p.closed.set(true);
            }
            p.release_if_over();
        })
        .detach();
        page.listen(&client);
        page.attach_existing_targets(&target);
        Ok(page)
    }
    fn forward<E: 'static>(&self, from: &Emitter<E>, f: impl Fn(&Self, &E) + 'static) {
        let p = self.this.clone();
        self.subscriptions.add(from.on(move |e| {
            if let Some(p) = p.upgrade() {
                f(&p, e);
            }
        }));
    }
    /// Once it closed and its last frame is gone nothing is told any more: lets go of the listeners.
    fn release_if_over(&self) {
        if self.frames_gone.get() && (self.closed.get() || !self.browser.connected()) {
            let page = this(&self.this);
            rt::spawn(async move {
                rt::promise::after_microtasks(8).await;
                page.events.clear();
                page.subscriptions.dispose();
            })
            .detach();
        }
    }
    fn listen(&self, client: &Rc<CdpCDPSession>) {
        type Handler = fn(&CdpPage, &Value);
        let handlers: [(&str, Handler); 6] = [
            ("Page.domContentEventFired", |p, _| _ = p.events.domcontentloaded.emit(&())),
            ("Page.loadEventFired", |p, _| _ = p.events.load.emit(&())),
            ("Page.javascriptDialogOpening", |p, e| _ = p.events.dialog.emit(&Dialog::new(&p.primary_client(), e))),
            ("Runtime.exceptionThrown", Self::on_exception),
            ("Inspector.targetCrashed", |p, _| _ = p.events.error.emit(&Error::new("Page crashed!"))),
            ("Log.entryAdded", Self::on_log_entry),
        ];
        for (event, handler) in handlers {
            let p = self.this.clone();
            client.events().on(event, move |params| {
                if let Some(p) = p.upgrade() {
                    handler(&p, params);
                }
            });
        }
        self.watch_ready(client);
    }
    /// The targets under a session: frames in other processes, and workers.
    fn watch_ready(&self, client: &Rc<CdpCDPSession>) {
        let p = self.this.clone();
        client.events().ready.on(move |session| {
            if let Some(p) = p.upgrade() {
                p.on_attached_to_target(session);
            }
        });
    }
    fn attach_existing_targets(&self, target: &Rc<Target>) {
        let mut queue = target.children();
        let mut at = 0;
        while let Some(next) = queue.get(at).cloned() {
            at += 1;
            if let Some(session) = next.session() {
                self.on_attached_to_target(&session);
            }
            queue.extend(next.children());
        }
    }
    fn on_attached_to_target(&self, session: &Rc<CdpCDPSession>) {
        let Some(target) = session.target() else { return };
        self.frame_manager().on_attached_to_target(&target);
        if target.info().kind == "worker" {
            let worker = WebWorker::new(session, target.url(), &this(&self.this));
            self.workers.borrow_mut().insert(session.id(), worker.clone());
            self.events.workercreated.emit(&worker);
        }
        self.watch_ready(session);
    }
    /// A page that was rendered ahead takes the place of this one.
    async fn on_activation(&self, session: &Rc<CdpCDPSession>) -> Result<()> {
        let target = session.target().ok_or_else(|| Error::new("Missing target on swap"))?;
        let _old = (self.client.replace(session.clone()), self.target.replace(target.clone()));
        target.adopt_page(this(&self.this));
        self.emulation.update_client(session);
        self.frame_manager().swap_frame_tree(session).await?;
        self.listen(session);
        Ok(())
    }
    async fn initialize(&self) -> Result<()> {
        let client = self.primary_client();
        let (frames, c) = (self.frame_manager().clone(), client.clone());
        let frames = rt::spawn(async move { frames.initialize(&c, None).await });
        let performance = client.call("Performance.enable", Value::Null);
        let log = client.call("Log.enable", Value::Null);
        let webmcp = client.call("WebMCP.enable", Value::Null);
        // Not every Chromium has it.
        let webmcp = async { webmcp.await.or(Ok::<_, Error>(Value::Null)) };
        match tokio::try_join!(frames, performance, log, webmcp) {
            Err(e) if !is_target_closed(&e) => Err(e),
            _ => Ok(()),
        }
    }
    pub(crate) fn frame_manager(&self) -> &Rc<FrameManager> {
        self.frames.get().unwrap_or_else(|| unreachable!("set as the page is made"))
    }
    pub(crate) fn cdp_browser(&self) -> &Rc<CdpBrowser> {
        &self.browser
    }
    pub(crate) fn primary_client(&self) -> Rc<CdpCDPSession> {
        self.client.borrow().clone()
    }
    pub(crate) fn primary_target(&self) -> Rc<Target> {
        self.target.borrow().clone()
    }
    pub(crate) fn emulation(&self) -> &Rc<EmulationManager> {
        &self.emulation
    }
    pub(crate) fn on_frame_detached(&self, frame: &Rc<Frame>) {
        self.events.framedetached.emit(frame);
        if frame.parent_id.is_none() {
            self.frames_gone.set(true);
            self.release_if_over();
        }
    }
    pub(crate) fn on_console_api(&self, world: &Rc<IsolatedWorld>, event: &Value) {
        self.tell_console(event, handles(world, event));
    }
    /// Without a listener nobody will look at the arguments: the page may forget them.
    pub(crate) fn tell_console(&self, event: &Value, args: Vec<JSHandle>) {
        if self.events.console.listener_count() == 0 {
            args.iter().for_each(|a| a.dispose().detach());
            return;
        }
        self.events.console.emit(&ConsoleMessage::of_event(event, args));
    }
    fn on_log_entry(&self, event: &Value) {
        let entry = event.get("entry").unwrap_or(&Value::Null);
        let client = self.primary_client();
        for arg in entry.get("args").and_then(Value::as_array).into_iter().flatten() {
            release_object(&client, arg);
        }
        if text_or_empty(entry, "source") != "worker" {
            self.events.console.emit(&ConsoleMessage::of_log_entry(entry));
        }
    }
    pub(crate) fn on_exception(&self, event: &Value) {
        let details = event.get("exceptionDetails").unwrap_or(&Value::Null);
        let error = match thrown(details) {
            Thrown::Value(v) => PageError::Value(v),
            Thrown::Error { name, message } => {
                let mut stack = Error::named(name.clone(), message.clone()).to_string();
                let frames = details.pointer("/stackTrace/callFrames").and_then(Value::as_array);
                for frame in frames.into_iter().flatten().take(10) {
                    let function = text_or_empty(frame, "functionName");
                    let function = if function.is_empty() { "<anonymous>" } else { function };
                    let at = |key| frame.get(key).and_then(Value::as_i64).unwrap_or_default() + 1;
                    stack += &format!("\n    at {function} ({}:{}:{})", text_or_empty(frame, "url"), at("lineNumber"), at("columnNumber"));
                }
                PageError::Error { name, message, stack }
            }
        };
        self.events.pageerror.emit(&error);
    }
    fn with_main_frame<T: Clone + 'static>(&self, f: impl FnOnce(Rc<Frame>) -> Async<T>) -> Async<T> {
        self.frame_manager().main_frame().map_or_else(fail, f)
    }
    fn go(&self, delta: i64, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        let page = this(&self.this);
        rt::spawn(async move {
            let client = page.primary_client();
            let history = client.call("Page.getNavigationHistory", Value::Null).await?;
            let at = history.get("currentIndex").and_then(Value::as_i64).unwrap_or_default() + delta;
            let entry = usize::try_from(at).ok().and_then(|at| history.get("entries")?.get(at));
            let entry = entry.ok_or_else(|| Error::new("History entry to navigate to not found."))?;
            let navigated = page.wait_for_navigation(options);
            let sent = page.primary_client().call("Page.navigateToHistoryEntry", json!({ "entryId": entry.get("id") }));
            tokio::try_join!(navigated, sent).map(|(response, _)| response)
        })
    }
}
impl Page for CdpPage {
    fn events(&self) -> &PageEvents {
        &self.events
    }
    fn browser(&self) -> Rc<dyn Browser> {
        self.browser.clone()
    }
    fn main_frame(&self) -> Option<Rc<Frame>> {
        self.frame_manager().main_frame().ok()
    }
    fn is_closed(&self) -> bool {
        self.closed.get()
    }
    fn close(&self) -> Async<()> {
        let page = this(&self.this);
        rt::spawn(async move {
            let closed = {
                let _guard = page.browser_context().wait_for_screenshots().await;
                let id = page.primary_target().id();
                page.browser.connection().send("Target.closeTarget", json!({ "targetId": id })).await?;
                page.tab_target.closed.promise()
            };
            drop(page);
            // A browser that went away instead never says that it closed; neither does puppeteer.
            if !closed.await {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
    fn title(&self) -> Async<String> {
        self.with_main_frame(|f| f.title())
    }
    fn create_cdp_session(&self) -> Async<Rc<dyn CDPSession>> {
        self.primary_target().create_cdp_session()
    }
    fn goto(&self, url: &str, options: GoToOptions) -> Async<Option<HTTPResponse>> {
        self.with_main_frame(|f| f.goto(url, options))
    }
    fn go_back(&self, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        self.go(-1, options)
    }
    fn go_forward(&self, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        self.go(1, options)
    }
    fn reload(&self, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        self.with_main_frame(|f| {
            let navigated = f.wait(options, true);
            let sent = self.primary_client().call("Page.reload", json!({ "ignoreCache": false }));
            rt::spawn(async move { tokio::try_join!(navigated, sent).map(|(response, _)| response) })
        })
    }
    fn wait_for_navigation(&self, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        self.with_main_frame(|f| f.wait_for_navigation(options))
    }
    fn evaluate(&self, expression: &str) -> Async<JsValue> {
        self.with_main_frame(|f| f.evaluate(expression))
    }
    fn evaluate_on_new_document(&self, source: &str) -> Async<NewDocumentScriptEvaluation> {
        let (frames, source) = (self.frame_manager().clone(), source.to_owned());
        rt::spawn(async move { Ok(NewDocumentScriptEvaluation { identifier: frames.evaluate_on_new_document(source).await? }) })
    }
    fn remove_script_to_evaluate_on_new_document(&self, identifier: &str) -> Async<()> {
        let (frames, identifier) = (self.frame_manager().clone(), identifier.to_owned());
        rt::spawn(async move { frames.remove_script_to_evaluate_on_new_document(&identifier).await })
    }
    fn content(&self) -> Async<String> {
        self.with_main_frame(|f| f.content())
    }
    fn set_content(&self, html: &str, options: WaitForOptions) -> Async<()> {
        self.with_main_frame(|f| f.set_content(html, options))
    }
    fn bring_to_front(&self) -> Async<()> {
        let sent = self.primary_client().call("Page.bringToFront", Value::Null);
        rt::spawn(async move { sent.await.map(drop) })
    }
    fn frames(&self) -> Vec<Rc<Frame>> {
        self.frame_manager().tree.frames()
    }
    fn target(&self) -> Option<Rc<Target>> {
        Some(self.primary_target())
    }
    fn set_viewport(&self, viewport: Option<Viewport>) -> Async<()> {
        let page = this(&self.this);
        rt::spawn(async move {
            let needs_reload = page.emulation.emulate_viewport(viewport.as_ref()).await?;
            *page.viewport.borrow_mut() = viewport;
            if needs_reload {
                page.reload(WaitForOptions::default()).await?;
            }
            Ok(())
        })
    }
    fn viewport(&self) -> Option<Viewport> {
        self.viewport.borrow().clone()
    }
    fn set_request_interception(&self, value: bool) -> Async<()> {
        let network = self.frame_manager().network.clone();
        rt::spawn(async move { network.set_request_interception(value).await })
    }
    fn screenshot_base64(&self, options: ScreenshotOptions) -> Async<String> {
        rt::spawn(screenshot::take(this(&self.this), options))
    }
    fn set_default_timeout(&self, ms: i64) {
        self.timeout_settings.default.set(Some(ms));
    }
    fn set_default_navigation_timeout(&self, ms: i64) {
        self.timeout_settings.navigation.set(Some(ms));
    }
    fn workers(&self) -> Vec<Rc<WebWorker>> {
        self.workers.borrow().values().cloned().collect()
    }
}
impl CdpPage {
    pub(crate) fn browser_context(&self) -> Rc<crate::browser::BrowserContext> {
        self.primary_target().browser_context()
    }
}
