//! `cdp/Frame.ts`.
use crate::connection::{CDPSession, CdpCDPSession};
use crate::frame_manager::FrameManager;
use crate::http_response::HTTPResponse;
use crate::isolated_world::{Environment, IsolatedWorld};
use crate::lifecycle_watcher::{LifecycleWatcher, PuppeteerLifeCycleEvent};
use crate::util::{TimeoutSettings, this};
use crate::value::{JsValue, defined, text, text_or_empty};
use crate::{Async, fail};
use rt::abort::AbortSignal;
use rt::events::Emitter;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

/// `GoToOptions`.
#[derive(Clone, Default)]
pub struct GoToOptions {
    /// Milliseconds; 0 is never, `None` 30 000 (or `set_default_navigation_timeout`).
    pub timeout: Option<i64>,
    /// All of these have to have happened; empty is `load`.
    pub wait_until: Vec<PuppeteerLifeCycleEvent>,
    pub referer: Option<String>,
    /// As the web writes it: `no-referrer`, `strict-origin-when-cross-origin`…
    pub referrer_policy: Option<String>,
}
/// `WaitForOptions`: of `reload`, `goBack`, `goForward`, `waitForNavigation` and `setContent`.
#[derive(Clone, Default)]
pub struct WaitForOptions {
    /// Milliseconds; 0 is never, `None` 30 000 (or `set_default_navigation_timeout`).
    pub timeout: Option<i64>,
    /// All of these have to have happened; empty is `load`.
    pub wait_until: Vec<PuppeteerLifeCycleEvent>,
    /// Ends the wait with its reason.
    pub signal: Option<AbortSignal>,
}

/// What a frame's own waits listen to.
#[derive(Default)]
pub(crate) struct FrameEvents {
    pub navigated: Emitter<String>,
    pub swapped: Emitter<()>,
    pub swapped_by_activation: Emitter<()>,
    pub navigated_within_document: Emitter<()>,
    pub detached: Emitter<()>,
}

/// `Frame`: compare with `Rc::ptr_eq` (or [`same`](crate::same)). A page's main frame is the same one across navigations.
pub struct Frame {
    this: Weak<Self>,
    manager: Weak<FrameManager>,
    id: RefCell<String>,
    pub(crate) parent_id: Option<String>,
    name: RefCell<String>,
    url: RefCell<String>,
    detached: Cell<bool>,
    client: RefCell<Option<Rc<CdpCDPSession>>>,
    pub(crate) loader_id: RefCell<String>,
    pub(crate) lifecycle_events: RefCell<HashSet<String>>,
    pub(crate) has_started_loading: Cell<bool>,
    pub(crate) main_world: Rc<IsolatedWorld>,
    pub(crate) utility_world: Rc<IsolatedWorld>,
    pub(crate) events: FrameEvents,
}
impl Frame {
    pub(crate) fn new(manager: Weak<FrameManager>, settings: &Rc<TimeoutSettings>, id: &str, parent_id: Option<&str>, client: Option<Rc<CdpCDPSession>>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager,
            id: RefCell::new(id.to_owned()),
            parent_id: parent_id.map(str::to_owned),
            name: RefCell::default(),
            url: RefCell::default(),
            detached: Cell::new(false),
            client: RefCell::new(client),
            loader_id: RefCell::default(),
            lifecycle_events: RefCell::default(),
            has_started_loading: Cell::new(false),
            main_world: IsolatedWorld::new(Environment::Frame(this.clone()), settings.clone()),
            utility_world: IsolatedWorld::new(Environment::Frame(this.clone()), settings.clone()),
            events: FrameEvents::default(),
        })
    }
    /// `frame._id`: the protocol's frame id.
    pub fn id(&self) -> String {
        self.id.borrow().clone()
    }
    /// `frame.url()`.
    pub fn url(&self) -> String {
        self.url.borrow().clone()
    }
    /// `frame.name()`.
    pub fn name(&self) -> String {
        self.name.borrow().clone()
    }
    /// `frame.detached`.
    pub fn detached(&self) -> bool {
        self.detached.get()
    }
    /// `frame.parentFrame()`: `None` for the main frame.
    pub fn parent_frame(&self) -> Option<Rc<Frame>> {
        self.manager()?.tree.parent_frame(&self.id())
    }
    /// `frame.childFrames()`.
    pub fn child_frames(&self) -> Vec<Rc<Frame>> {
        self.manager().map(|m| m.tree.child_frames(&self.id())).unwrap_or_default()
    }
    /// `frame.client`.
    pub fn client(&self) -> Option<Rc<dyn CDPSession>> {
        self.cdp_client().map(|c| c as Rc<dyn CDPSession>)
    }
    /// `frame.evaluate(expression)`: its value, awaited when it is a promise.
    pub fn evaluate(&self, expression: &str) -> Async<JsValue> {
        self.attached().map_or_else(fail, |_| self.main_world.evaluate(expression))
    }
    /// `frame.title()`.
    pub fn title(&self) -> Async<String> {
        if let Err(e) = self.attached() {
            return fail(e);
        }
        let title = self.utility_world.call("() => {\n            return document.title;\n        }", json!([]));
        rt::spawn(async move { Ok(title.await?.to_string()) })
    }
    /// `frame.content()`: the document as HTML.
    pub fn content(&self) -> Async<String> {
        if let Err(e) = self.attached() {
            return fail(e);
        }
        let content = self.main_world.call(CONTENT, json!([]));
        rt::spawn(async move { Ok(content.await?.to_string()) })
    }
    /// `frame.setContent(html, options)`.
    pub fn set_content(&self, html: &str, options: WaitForOptions) -> Async<()> {
        if let Err(e) = self.attached() {
            return fail(e);
        }
        let written = self.main_world.call(SET_CONTENT, json!([{ "value": html }]));
        let frame = this(&self.this);
        rt::spawn(async move {
            written.await?;
            let watcher = LifecycleWatcher::new(&frame, &options.wait_until, frame.navigation_timeout(options.timeout), None)?;
            match first(watcher.termination(), watcher.lifecycle()).await {
                Either::Left(e) => Err(e),
                Either::Right(()) => Ok(()),
            }
        })
    }
    /// `frame.goto(url, options)`: the response to the navigation, `None` for another place in the same document or
    /// `about:blank`. An HTTP error status is no failure.
    pub fn goto(&self, url: &str, options: GoToOptions) -> Async<Option<HTTPResponse>> {
        let started = self.attached().and_then(|_| {
            let client = self.cdp_client().ok_or_else(|| self.unusable())?;
            let watcher = LifecycleWatcher::new(&this(&self.this), &options.wait_until, self.navigation_timeout(options.timeout), None)?;
            Ok((client, watcher))
        });
        let (client, watcher) = match started {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let policy = options.referrer_policy.filter(|p| !p.is_empty()).map(|p| referrer_policy_to_protocol(&p));
        let params = defined(json!({ "url": url, "referrer": options.referer, "frameId": self.id(), "referrerPolicy": policy }));
        let sent = client.call("Page.navigate", params);
        let url = url.to_owned();
        rt::spawn(async move {
            let answer = match first(sent, watcher.termination()).await {
                Either::Left(answer) => answer?,
                Either::Right(error) => return Err(error),
            };
            match text(&answer, "errorText") {
                None | Some("net::ERR_HTTP_RESPONSE_CODE_FAILURE") => {}
                Some(e) => return Err(Error::new(format!("{e} at {url}"))),
            }
            let done = match text(&answer, "loaderId") {
                Some(_) => watcher.new_document(),
                None => watcher.same_document(),
            };
            match first(watcher.termination(), done).await {
                Either::Left(e) => Err(e),
                Either::Right(()) => Ok(watcher.navigation_response().await),
            }
        })
    }
    /// `frame.waitForNavigation(options)`: it listens from now on.
    pub fn wait_for_navigation(&self, options: WaitForOptions) -> Async<Option<HTTPResponse>> {
        self.wait(options, false)
    }
    pub(crate) fn wait(&self, options: WaitForOptions, ignore_same_document: bool) -> Async<Option<HTTPResponse>> {
        let watcher = self.attached().and_then(|_| {
            LifecycleWatcher::new(&this(&self.this), &options.wait_until, self.navigation_timeout(options.timeout), options.signal.as_ref())
        });
        let watcher = match watcher {
            Ok(w) => w,
            Err(e) => return fail(e),
        };
        rt::spawn(async move {
            let same = async {
                match ignore_same_document {
                    true => std::future::pending().await,
                    false => watcher.same_document().await,
                }
            };
            let done = async { first(same, watcher.new_document()).await };
            if let Either::Left(e) = first(watcher.termination(), done).await {
                return Err(e);
            }
            match first(watcher.termination(), watcher.navigation_response()).await {
                Either::Left(e) => Err(e),
                Either::Right(response) => Ok(response),
            }
        })
    }

    fn navigation_timeout(&self, given: Option<i64>) -> i64 {
        given.unwrap_or_else(|| self.manager().map_or(30_000, |m| m.timeout_settings.navigation_timeout()))
    }
    fn unusable(&self) -> Error {
        Error::new(format!("Attempted to use detached Frame '{}'.", self.id()))
    }
    fn attached(&self) -> Result<()> {
        if self.detached() { Err(self.unusable()) } else { Ok(()) }
    }
    pub(crate) fn manager(&self) -> Option<Rc<FrameManager>> {
        self.manager.upgrade()
    }
    pub(crate) fn cdp_client(&self) -> Option<Rc<CdpCDPSession>> {
        self.client.borrow().clone()
    }
    pub(crate) fn update_id(&self, id: &str) {
        *self.id.borrow_mut() = id.to_owned();
    }
    pub(crate) fn update_client(&self, client: &Rc<CdpCDPSession>) {
        let _old = self.client.replace(Some(client.clone()));
    }
    pub(crate) fn navigated(&self, payload: &Value) {
        *self.name.borrow_mut() = text_or_empty(payload, "name").to_owned();
        *self.url.borrow_mut() = format!("{}{}", text_or_empty(payload, "url"), text_or_empty(payload, "urlFragment"));
    }
    pub(crate) fn set_url(&self, url: &str) {
        *self.url.borrow_mut() = url.to_owned();
    }
    pub(crate) fn on_lifecycle_event(&self, loader_id: &str, name: &str) {
        if name == "init" {
            *self.loader_id.borrow_mut() = loader_id.to_owned();
            self.lifecycle_events.borrow_mut().clear();
        }
        self.lifecycle_events.borrow_mut().insert(name.to_owned());
    }
    pub(crate) fn on_loading_stopped(&self) {
        let mut events = self.lifecycle_events.borrow_mut();
        events.insert("DOMContentLoaded".into());
        events.insert("load".into());
    }
    pub(crate) fn dispose(&self) {
        if self.detached.replace(true) {
            return;
        }
        self.main_world.dispose();
        self.utility_world.dispose();
        self.events.navigated.remove_all();
        let e = &self.events;
        [&e.swapped, &e.swapped_by_activation, &e.navigated_within_document, &e.detached].iter().for_each(|e| e.remove_all());
    }
}

/// `Promise.race([a, b])`: `a` when both are there.
pub(crate) async fn first<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> Either<A, B> {
    tokio::select! {
        biased;
        a = a => Either::Left(a),
        b = b => Either::Right(b),
    }
}
pub(crate) enum Either<A, B> {
    Left(A),
    Right(B),
}

/// `no-referrer` is `noReferrer`.
fn referrer_policy_to_protocol(policy: &str) -> String {
    rt::re!("-.", "g").replace_with(policy, |m| rt::str16::slice_from(m.text(), 1).to_uppercase())
}

const CONTENT: &str = r#"() => {
            let content = '';
            for (const node of document.childNodes) {
                switch (node) {
                    case document.documentElement:
                        content += document.documentElement.outerHTML;
                        break;
                    default:
                        content += new XMLSerializer().serializeToString(node);
                        break;
                }
            }
            return content;
        }"#;
const SET_CONTENT: &str = r#"html => {
            document.open();
            document.write(html);
            document.close();
        }"#;
