//! `cdp/Browser.ts` and `cdp/BrowserContext.ts`.
use crate::connection::Connection;
use crate::errors::ensure;
use crate::events::Subscriptions;
use crate::page::{Page, Viewport};
use crate::target::{Initialization, Target, TargetInfo, TargetType, kind_of};
use crate::target_manager::{TargetFilterCallback, TargetManager};
use crate::util::{Guard, Mutex, this, wait_timeout};
use crate::value::{defined, text_or_empty};
use crate::{Async, fail};
use indexmap::IndexMap;
use rt::events::Emitter;
use rt::process::ChildProcess;
use rt::time::set_timeout;
use rt::{Deferred, Error, Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// What a browser tells (`BrowserEvent`).
#[derive(Default)]
pub struct BrowserEvents {
    /// `disconnected`: it closed, crashed, or `disconnect()` was called.
    pub disconnected: Emitter<()>,
    /// `targetcreated`.
    pub targetcreated: Emitter<Rc<Target>>,
    /// `targetchanged`: its URL changed.
    pub targetchanged: Emitter<Rc<Target>>,
    /// `targetdestroyed`.
    pub targetdestroyed: Emitter<Rc<Target>>,
}

/// `Browser`. A test's own (or [`FakeBrowser`](crate::testing::FakeBrowser)) needs only what the code under test uses.
pub trait Browser {
    /// `browser.on(…)`, one emitter per event: `browser.events().disconnected.once(|_| …)`.
    fn events(&self) -> &BrowserEvents;
    /// `browser.newPage()`: a new `about:blank` tab.
    fn new_page(&self) -> Async<Rc<dyn Page>>;
    /// `browser.close()`: asks it to close, and waits for the process of a launched one to end.
    fn close(&self) -> Async<()>;
    /// `browser.disconnect()`: leaves it running. The connection is closed, and `disconnected` told, when this returns.
    fn disconnect(&self) -> Async<()>;
    /// `browser.connected`.
    fn connected(&self) -> bool;
    /// `browser.wsEndpoint()`: `ws://127.0.0.1:<port>/devtools/browser/<id>`; `""` over a pipe or a given transport.
    fn ws_endpoint(&self) -> String;
    /// `browser.process()`: `None` for one it connected to.
    fn process(&self) -> Option<ChildProcess> {
        None
    }
    /// `browser.targets()`.
    fn targets(&self) -> Vec<Rc<Target>> {
        Vec::new()
    }
    /// `browser.browserContexts()`: the default one first.
    fn browser_contexts(&self) -> Vec<Rc<BrowserContext>> {
        Vec::new()
    }
    /// `browser.pages()`.
    fn pages(&self) -> Async<Vec<Rc<dyn Page>>> {
        let contexts = self.browser_contexts();
        rt::spawn(async move {
            let mut pages = Vec::new();
            for context in rt::promise::all(contexts.iter().map(|c| c.pages())).await? {
                pages.extend(context);
            }
            Ok(pages)
        })
    }
    /// `browser.version()`: `Chrome/148.0.7778.97`.
    fn version(&self) -> Async<String> {
        fail(Error::new("Not supported"))
    }
    /// `browser.userAgent()`.
    fn user_agent(&self) -> Async<String> {
        fail(Error::new("Not supported"))
    }
}
impl dyn Browser {
    /// `browser.waitForTarget(predicate, { timeout })`: one there is or that comes, within `timeout` ms (0: any time;
    /// puppeteer's default is 30 000).
    pub fn wait_for_target(&self, predicate: impl Fn(&Target) -> bool + 'static, timeout: i64) -> Async<Rc<Target>> {
        wait_for_target(self.events(), self.targets(), predicate, timeout)
    }
}
fn wait_for_target(events: &BrowserEvents, now: Vec<Rc<Target>>, predicate: impl Fn(&Target) -> bool + 'static, ms: i64) -> Async<Rc<Target>> {
    let found = Deferred::new();
    let predicate = Rc::new(predicate);
    let subscriptions = Rc::new(Subscriptions::default());
    for event in [&events.targetcreated, &events.targetchanged] {
        let (found, predicate) = (found.clone(), predicate.clone());
        subscriptions.add(event.on(move |t| {
            if !found.is_settled() && predicate(t) {
                found.resolve(Ok(t.clone()));
            }
        }));
    }
    if let Some(t) = now.into_iter().find(|t| predicate(t)) {
        found.resolve(Ok(t));
    }
    let timer = (ms != 0 && !found.is_settled()).then(|| {
        let found = found.clone();
        set_timeout(ms, move || _ = found.reject(wait_timeout(ms)))
    });
    rt::spawn(async move {
        let result = found.promise().await;
        subscriptions.dispose();
        if let Some(t) = timer {
            t.clear();
        }
        result
    })
}

/// `DownloadPolicy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadPolicy {
    Deny,
    Allow,
    AllowAndName,
    Default,
}
/// `DownloadBehavior`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadBehavior {
    pub policy: DownloadPolicy,
    /// Where downloads go; needed for `Allow` and `AllowAndName`.
    pub download_path: Option<String>,
}

type CloseCallback = Box<dyn Fn() -> Async<()>>;
/// What a `CdpBrowser` is made with.
pub(crate) struct BrowserSettings {
    pub default_viewport: Option<Viewport>,
    pub accept_insecure_certs: bool,
    pub download_behavior: Option<DownloadBehavior>,
    pub network_enabled: bool,
    pub issues_enabled: bool,
    pub target_filter: Option<TargetFilterCallback>,
    pub process: Option<ChildProcess>,
}

pub(crate) struct CdpBrowser {
    this: Weak<Self>,
    connection: Rc<Connection>,
    settings: BrowserSettings,
    close_callback: CloseCallback,
    manager: OnceCell<Rc<TargetManager>>,
    default_context: RefCell<Option<Rc<BrowserContext>>>,
    contexts: RefCell<IndexMap<String, Rc<BrowserContext>>>,
    events: BrowserEvents,
    subscriptions: Subscriptions,
    /// `@guarded` on `page.screenshot`: one at a time in the whole browser.
    pub(crate) screenshots: Rc<Mutex>,
}
impl CdpBrowser {
    /// `CdpBrowser._create`.
    pub(crate) async fn create(connection: &Rc<Connection>, context_ids: Vec<String>, settings: BrowserSettings, close: CloseCallback) -> Result<Rc<Self>> {
        let browser = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            connection: connection.clone(),
            settings,
            close_callback: close,
            manager: OnceCell::new(),
            default_context: RefCell::default(),
            contexts: RefCell::default(),
            events: BrowserEvents::default(),
            subscriptions: Subscriptions::default(),
            screenshots: Rc::default(),
        });
        let b = browser.this.clone();
        let factory = move |info, session| b.upgrade()?.create_target(info, session);
        let manager = TargetManager::new(connection, browser.settings.target_filter.clone(), Box::new(factory));
        _ = browser.manager.set(manager.clone());
        for id in context_ids {
            let context = BrowserContext::new(&browser, Some(id.clone()));
            browser.contexts.borrow_mut().insert(id, context);
        }
        if browser.settings.accept_insecure_certs {
            connection.send("Security.setIgnoreCertificateErrors", json!({ "ignore": true })).await?;
        }
        let b = browser.clone();
        connection.events().disconnected.on(move |_| b.on_disconnected());
        if let Some(d) = &browser.settings.download_behavior {
            let policy = match d.policy {
                DownloadPolicy::Deny => "deny",
                DownloadPolicy::Allow => "allow",
                DownloadPolicy::AllowAndName => "allowAndName",
                DownloadPolicy::Default => "default",
            };
            let params = defined(json!({ "behavior": policy, "downloadPath": d.download_path }));
            connection.send("Browser.setDownloadBehavior", params).await?;
        }
        browser.listen(&manager);
        manager.initialize().await?;
        Ok(browser)
    }
    fn listen(&self, manager: &TargetManager) {
        let b = self.this.clone();
        self.subscriptions.add(manager.available.on(move |target| {
            let (Some(b), target) = (b.upgrade(), target.clone()) else { return };
            if target.is_exposed() {
                rt::spawn(async move {
                    if target.initialized.promise().await == Initialization::Success {
                        b.events.targetcreated.emit(&target);
                    }
                })
                .detach();
            }
        }));
        let b = self.this.clone();
        self.subscriptions.add(manager.gone.on(move |target| {
            target.initialized.resolve(Initialization::Aborted);
            target.closed.resolve(true);
            if let Some(b) = b.upgrade().filter(|_| target.is_exposed() && target.is_initialized()) {
                b.events.targetdestroyed.emit(target);
            }
        }));
        let b = self.this.clone();
        self.subscriptions.add(manager.changed.on(move |target| {
            if let Some(b) = b.upgrade() {
                b.events.targetchanged.emit(target);
            }
        }));
    }
    fn on_disconnected(&self) {
        self.events.disconnected.emit(&());
        // What was cut off by it runs its course first; then the browser and its pages let go of each other.
        let browser = this(&self.this);
        rt::spawn(async move {
            rt::promise::after_microtasks(48).await;
            browser.manager().release();
            browser.subscriptions.dispose();
            let _contexts = (browser.contexts.take(), browser.default_context.take());
            let e = &browser.events;
            e.disconnected.remove_all();
            [&e.targetcreated, &e.targetchanged, &e.targetdestroyed].iter().for_each(|e| e.remove_all());
        })
        .detach();
    }
    pub(crate) fn manager(&self) -> &Rc<TargetManager> {
        self.manager.get().unwrap_or_else(|| unreachable!("set as the browser is made"))
    }
    pub(crate) fn connection(&self) -> &Rc<Connection> {
        &self.connection
    }
    pub(crate) fn network_enabled(&self) -> bool {
        self.settings.network_enabled
    }
    pub(crate) fn issues_enabled(&self) -> bool {
        self.settings.issues_enabled
    }
    fn default_context(&self) -> Rc<BrowserContext> {
        self.default_context.borrow_mut().get_or_insert_with(|| BrowserContext::new(&this(&self.this), None)).clone()
    }
    fn create_target(&self, info: TargetInfo, session: Option<Rc<crate::connection::CdpCDPSession>>) -> Option<Rc<Target>> {
        let context = info.browser_context_id.as_ref().and_then(|id| self.contexts.borrow().get(id).cloned());
        let context = context.unwrap_or_else(|| self.default_context());
        let is_dev_tools = info.url.starts_with("devtools://devtools/bundled/devtools_app.html");
        let is_page = is_dev_tools || matches!(kind_of(&info), TargetType::Page | TargetType::BackgroundPage | TargetType::Webview);
        let viewport = is_page.then(|| self.settings.default_viewport.clone());
        Some(Target::new(info, session, context, Rc::downgrade(self.manager()), viewport))
    }
    async fn create_page_in_context(self: Rc<Self>, context_id: Option<String>) -> Result<Rc<dyn Page>> {
        let params = defined(json!({ "url": "about:blank", "browserContextId": context_id }));
        let answer = self.connection.send("Target.createTarget", params).await?;
        let id = text_or_empty(&answer, "targetId").to_owned();
        let wanted = id.clone();
        let target = wait_for_target(&self.events, self.targets(), move |t| t.id() == wanted, 30_000).await?;
        let initialized = target.initialized.promise().await == Initialization::Success;
        ensure(initialized, || format!("Failed to create target for page (id = {id})"))?;
        let page = target.page().await?;
        page.ok_or_else(|| Error::new(format!("Failed to create a page for context (id = {})", context_id.as_deref().unwrap_or("undefined"))))
    }
    fn get_version(&self, field: &'static str) -> Async<String> {
        let version = self.connection.send("Browser.getVersion", Value::Null);
        rt::spawn(async move { Ok(text_or_empty(&version.await?, field).to_owned()) })
    }
}
impl Browser for CdpBrowser {
    fn events(&self) -> &BrowserEvents {
        &self.events
    }
    fn new_page(&self) -> Async<Rc<dyn Page>> {
        self.default_context().new_page()
    }
    fn close(&self) -> Async<()> {
        let closed = (self.close_callback)();
        let browser = this(&self.this);
        rt::spawn(async move {
            closed.await?;
            browser.disconnect().await
        })
    }
    fn disconnect(&self) -> Async<()> {
        self.manager().dispose();
        self.connection.dispose();
        self.subscriptions.dispose();
        Promise::resolved(Ok(()))
    }
    fn connected(&self) -> bool {
        !self.connection.closed()
    }
    fn ws_endpoint(&self) -> String {
        self.connection.url()
    }
    fn process(&self) -> Option<ChildProcess> {
        self.settings.process.clone()
    }
    fn targets(&self) -> Vec<Rc<Target>> {
        self.manager().targets().into_iter().filter(|t| t.is_exposed() && t.is_initialized()).collect()
    }
    fn browser_contexts(&self) -> Vec<Rc<BrowserContext>> {
        std::iter::once(self.default_context()).chain(self.contexts.borrow().values().cloned()).collect()
    }
    fn version(&self) -> Async<String> {
        self.get_version("product")
    }
    fn user_agent(&self) -> Async<String> {
        self.get_version("userAgent")
    }
}

/// `BrowserContext`: pages that share cookies and storage.
pub struct BrowserContext {
    this: Weak<Self>,
    browser: Rc<CdpBrowser>,
    id: Option<String>,
    screenshot_mutex: RefCell<Option<Rc<Mutex>>>,
    screenshots: Cell<usize>,
}
impl BrowserContext {
    fn new(browser: &Rc<CdpBrowser>, id: Option<String>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            browser: browser.clone(),
            id,
            screenshot_mutex: RefCell::default(),
            screenshots: Cell::new(0),
        })
    }
    /// `context.id`: `None` for the default one.
    pub fn id(&self) -> Option<String> {
        self.id.clone()
    }
    /// `context.browser()`.
    pub fn browser(&self) -> Rc<dyn Browser> {
        self.browser.clone()
    }
    pub(crate) fn cdp_browser(&self) -> &Rc<CdpBrowser> {
        &self.browser
    }
    /// `context.targets()`.
    pub fn targets(&self) -> Vec<Rc<Target>> {
        self.browser.targets().into_iter().filter(|t| std::ptr::eq(&*t.browser_context(), self)).collect()
    }
    /// `context.pages()`.
    pub fn pages(&self) -> Async<Vec<Rc<dyn Page>>> {
        let pages: Vec<_> = self.targets().iter().filter(|t| t.target_type() == TargetType::Page).map(|t| t.page()).collect();
        rt::spawn(async move { Ok(rt::promise::all(pages).await?.into_iter().flatten().collect()) })
    }
    /// `context.newPage()`: after a screenshot that is being taken.
    pub fn new_page(&self) -> Async<Rc<dyn Page>> {
        let context = this(&self.this);
        rt::spawn(async move {
            let _guard = context.wait_for_screenshots().await;
            context.browser.clone().create_page_in_context(context.id.clone()).await
        })
    }
    pub(crate) async fn start_screenshot(self: Rc<Self>) -> Guard {
        let mutex = self.screenshot_mutex.borrow_mut().get_or_insert_default().clone();
        self.screenshots.set(self.screenshots.get() + 1);
        let context = self.clone();
        let done = move || {
            context.screenshots.set(context.screenshots.get() - 1);
            if context.screenshots.get() == 0 {
                *context.screenshot_mutex.borrow_mut() = None;
            }
        };
        mutex.acquire(Some(Box::new(done))).await
    }
    pub(crate) async fn wait_for_screenshots(&self) -> Option<Guard> {
        let mutex = self.screenshot_mutex.borrow().clone()?;
        Some(mutex.acquire(None).await)
    }
}
