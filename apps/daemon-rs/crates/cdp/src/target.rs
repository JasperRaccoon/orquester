//! `cdp/Target.ts`: what a browser runs — pages, workers, the browser itself.
use crate::browser::{Browser, BrowserContext};
use crate::connection::{CDPSession, CdpCDPSession};
use crate::page::{CdpPage, Page, Viewport};
use crate::target_manager::TargetManager;
use crate::util::{same, this};
use crate::value::{flag, text, text_or_empty};
use crate::Async;
use rt::{Deferred, Promise, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// `TargetType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetType {
    Page,
    BackgroundPage,
    ServiceWorker,
    SharedWorker,
    Browser,
    Webview,
    Tab,
    Other,
}
impl TargetType {
    /// As TS writes it: `page`, `background_page`, `service_worker`…
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::BackgroundPage => "background_page",
            Self::ServiceWorker => "service_worker",
            Self::SharedWorker => "shared_worker",
            Self::Browser => "browser",
            Self::Webview => "webview",
            Self::Tab => "tab",
            Self::Other => "other",
        }
    }
}

/// `Protocol.Target.TargetInfo`.
#[derive(Clone, Debug, Default)]
pub(crate) struct TargetInfo {
    pub target_id: String,
    pub kind: String,
    pub url: String,
    pub attached: bool,
    pub opener_id: Option<String>,
    pub browser_context_id: Option<String>,
    pub subtype: Option<String>,
}
impl TargetInfo {
    /// From an event's `targetInfo`.
    pub(crate) fn of(event: &Value) -> Self {
        let info = event.get("targetInfo").unwrap_or(&Value::Null);
        let some = |key| text(info, key).map(str::to_owned);
        Self {
            target_id: text_or_empty(info, "targetId").to_owned(),
            kind: text_or_empty(info, "type").to_owned(),
            url: text_or_empty(info, "url").to_owned(),
            attached: flag(info, "attached"),
            opener_id: some("openerId"),
            browser_context_id: some("browserContextId"),
            subtype: some("subtype"),
        }
    }
}

/// Whether a target came up (`InitializationStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Initialization {
    Success,
    Aborted,
}

/// `Target`.
pub struct Target {
    this: Weak<Self>,
    info: RefCell<TargetInfo>,
    session: Option<Rc<CdpCDPSession>>,
    context: Rc<BrowserContext>,
    manager: Weak<TargetManager>,
    /// `Some` for a target `page()` works on; the default viewport of its page.
    page_viewport: Option<Option<Viewport>>,
    children: RefCell<Vec<Rc<Target>>>,
    pub(crate) initialized: Deferred<Initialization>,
    /// True once it closed, false when the browser went away without a word about it.
    pub(crate) closed: Deferred<bool>,
    page: RefCell<Option<Async<Rc<CdpPage>>>>,
}
impl Target {
    pub(crate) fn new(
        info: TargetInfo,
        session: Option<Rc<CdpCDPSession>>,
        context: Rc<BrowserContext>,
        manager: Weak<TargetManager>,
        page_viewport: Option<Option<Viewport>>,
    ) -> Rc<Self> {
        let target = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            info: info.into(),
            session,
            context,
            manager,
            page_viewport,
            children: RefCell::default(),
            initialized: Deferred::new(),
            closed: Deferred::new(),
            page: RefCell::default(),
        });
        if let Some(s) = &target.session {
            s.set_target(&target);
        }
        target
    }
    /// `target.url()`.
    pub fn url(&self) -> String {
        self.info.borrow().url.clone()
    }
    /// `target.type()`.
    pub fn target_type(&self) -> TargetType {
        kind_of(&self.info.borrow())
    }
    /// `target.browser()`.
    pub fn browser(&self) -> Rc<dyn Browser> {
        self.context.browser()
    }
    /// `target.browserContext()`.
    pub fn browser_context(&self) -> Rc<BrowserContext> {
        self.context.clone()
    }
    /// `target.opener()`.
    pub fn opener(&self) -> Option<Rc<Target>> {
        let id = self.info.borrow().opener_id.clone()?;
        self.browser().targets().into_iter().find(|t| t.id() == id)
    }
    /// `target.page()`: `None` unless it is a page.
    pub fn page(&self) -> Async<Option<Rc<dyn Page>>> {
        let Some(page) = self.cdp_page() else { return Promise::resolved(Ok(None)) };
        rt::spawn(async move {
            let page: Rc<dyn Page> = page.await?;
            Ok(Some(page))
        })
    }
    /// `target.createCDPSession()`: a session of its own.
    pub fn create_cdp_session(&self) -> Async<Rc<dyn CDPSession>> {
        let session = self.context.cdp_browser().connection().create_session(&self.id());
        let target = this(&self.this);
        rt::spawn(async move {
            let session = session.await?;
            session.set_target(&target);
            // Its target goes when the page does; the session is the caller's to keep.
            let session: Rc<dyn CDPSession> = session;
            Ok(session)
        })
    }

    fn cdp_page(&self) -> Option<Async<Rc<CdpPage>>> {
        let viewport = self.page_viewport.clone()?;
        if let Some(p) = &*self.page.borrow() {
            return Some(p.clone());
        }
        // The page starts at once; whoever asks for it meanwhile gets the same one.
        let slot = Deferred::new();
        *self.page.borrow_mut() = Some(slot.promise());
        let target = this(&self.this);
        rt::spawn(async move {
            let client = match target.session.clone() {
                Some(s) => Ok(s),
                None => target.context.cdp_browser().connection().create_session(&target.id()).await,
            };
            slot.resolve(match client {
                Ok(client) => CdpPage::create(client, target, viewport).await,
                Err(e) => Err(e),
            });
        })
        .detach();
        self.page.borrow().clone()
    }
    /// The page, when somebody asked for it (`pagePromise`).
    pub(crate) fn page_promise(&self) -> Option<Async<Rc<CdpPage>>> {
        self.page.borrow().clone()
    }
    /// The page moved here from the target it replaced.
    pub(crate) fn adopt_page(&self, page: Rc<CdpPage>) {
        self.page.borrow_mut().get_or_insert_with(|| Promise::resolved(Ok(page)));
    }
    /// It is gone, and nobody gets to its page through it any more: page and target let go of each other.
    pub(crate) fn release(&self) {
        self.closed.resolve(false);
        let _page = self.page.take();
        let _children = self.children.take();
    }
    pub(crate) fn id(&self) -> String {
        self.info.borrow().target_id.clone()
    }
    pub(crate) fn info(&self) -> TargetInfo {
        self.info.borrow().clone()
    }
    pub(crate) fn subtype(&self) -> Option<String> {
        self.info.borrow().subtype.clone()
    }
    pub(crate) fn session(&self) -> Option<Rc<CdpCDPSession>> {
        self.session.clone()
    }
    pub(crate) fn manager(&self) -> Option<Rc<TargetManager>> {
        self.manager.upgrade()
    }
    pub(crate) fn children(&self) -> Vec<Rc<Target>> {
        self.children.borrow().clone()
    }
    pub(crate) fn add_child(&self, target: &Rc<Target>) {
        let mut children = self.children.borrow_mut();
        if !children.iter().any(|c| same(c, target)) {
            children.push(target.clone());
        }
    }
    pub(crate) fn remove_child(&self, target: &Rc<Target>) {
        let _old = {
            let mut children = self.children.borrow_mut();
            children.iter().position(|c| same(c, target)).map(|at| children.remove(at))
        };
    }
    pub(crate) fn is_exposed(&self) -> bool {
        self.target_type() != TargetType::Tab && self.subtype().is_none()
    }
    pub(crate) fn is_initialized(&self) -> bool {
        self.initialized.promise().peek() == Some(Initialization::Success)
    }
    pub(crate) fn info_changed(&self, info: TargetInfo) {
        *self.info.borrow_mut() = info;
        self.check_if_initialized();
    }
    /// A page without a URL yet is not up.
    fn check_if_initialized(&self) {
        if self.page_viewport.is_none() || !self.info.borrow().url.is_empty() {
            self.initialized.resolve(Initialization::Success);
        }
    }
    pub(crate) fn initialize(&self) {
        if self.page_viewport.is_some() {
            let target = this(&self.this);
            let initialized = self.initialized.promise();
            rt::spawn(async move {
                if initialized.await == Initialization::Success {
                    _ = target.tell_opener().await;
                }
            })
            .detach();
        }
        self.check_if_initialized();
    }
    /// `popup` on the page that opened this one, when it listens.
    async fn tell_opener(&self) -> Result<()> {
        let opener = self.opener().and_then(|o| o.page_promise());
        let Some(opener) = opener.filter(|_| self.target_type() == TargetType::Page) else { return Ok(()) };
        let opener = opener.await?;
        if opener.events().popup.listener_count() > 0 {
            let page = self.page().await?;
            opener.events().popup.emit(&page);
        }
        Ok(())
    }
}
/// `target.type()` of what the protocol says.
pub(crate) fn kind_of(info: &TargetInfo) -> TargetType {
    match info.kind.as_str() {
        "page" => TargetType::Page,
        "background_page" => TargetType::BackgroundPage,
        "service_worker" => TargetType::ServiceWorker,
        "shared_worker" => TargetType::SharedWorker,
        "browser" => TargetType::Browser,
        "webview" => TargetType::Webview,
        "tab" => TargetType::Tab,
        _ => TargetType::Other,
    }
}
