//! Port of apps/daemon/src/browsers.ts: the daemon's browser tabs. One Chromium process per project (on the host, or in the
//! project's box through a [`RemoteChromeLauncher`]) and one CDP page per tab, streamed to the subscribed sinks.
use crate::browser_pick::{FOCUS_WATCH_SCRIPT, PICKER_SCRIPT, SCREENSHOT_MAX_BYTES, arm_picker_expression, clamp_browser_pick_payload};
use crate::devtools::parse_debug_port;
use cdp::PuppeteerLifeCycleEvent::DomContentLoaded;
use cdp::{Browser, CDPSession, GoToOptions, Headless, LaunchOptions, Page, WaitForOptions};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BrowserKeyKind, BrowserNavAction, BrowserPickPayload, BrowserPickRect, BrowserPointerButton, BrowserPointerKind, BrowserRunsIn,
    BrowserStateMessage, BrowserStatus, BrowserSummary, BrowserTouchKind, BrowserTouchPoint, BrowserViewportMode,
};
use orq_config_3::config_pkg::{self, BrowserRecord, parse_browsers_file};
use rt::abort::{AbortController, AbortSignal};
use rt::console::console;
use rt::events::{Emitter, Subscription};
use rt::fs::MkdirOptions;
use rt::intl::locale_compare;
use rt::json::{self, Map, Value};
use rt::promise::tick;
use rt::stream::Bytes;
use rt::{ErrorClass, Promise, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

/// A browser request the daemon refuses, with its HTTP status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserError {
    pub message: String,
    pub status_code: i64,
}
impl BrowserError {
    /// TS default of `status_code`: 400.
    pub fn new(message: impl Into<String>, status_code: i64) -> Self {
        Self { message: message.into(), status_code }
    }
}
impl ErrorClass for BrowserError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("statusCode".to_owned(), Value::from(self.status_code))])
    }
    fn class_name(&self) -> Cow<'static, str> {
        "BrowserError".into()
    }
}

/// A Chromium launch failure that a `--no-sandbox` retry can plausibly recover: an explicit sandbox error, or an immediate crash
/// after connecting. The retry is one attempt and flags the browser, so a false match costs one extra launch.
pub fn is_retryable_sandbox_failure(error: &rt::Error) -> bool {
    rt::re!(r"sandbox|target closed|protocol error|connection closed", "i").test(error.message())
}

/// Who watches a tab: a /ws-browser subscription. A sink is told apart by identity (its `Rc`).
pub trait BrowserSink {
    fn on_frame(&self, jpeg: &Bytes);
    fn on_state(&self, state: &BrowserStateMessage);
    fn on_picked(&self, payload: &BrowserPickPayload);
    /// Remote focus moved onto or off a text-editable element (mobile keyboard hint). Optional in TS.
    fn on_focus(&self, _editable: bool) {}
    fn on_end(&self);
}

struct Viewport {
    width: i64,
    height: i64,
    device_scale_factor: i64,
    mobile: bool,
}

/// The emulated viewport of a mode. `device_scale_factor` is 2 on both: clients are overwhelmingly HiDPI. Input coordinates stay
/// in CSS pixels throughout.
const fn viewport_of(mode: BrowserViewportMode) -> Viewport {
    match mode {
        BrowserViewportMode::Desktop => Viewport { width: 1280, height: 800, device_scale_factor: 2, mobile: false },
        BrowserViewportMode::Mobile => Viewport { width: 390, height: 844, device_scale_factor: 2, mobile: true },
    }
}

const MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";

struct TabState {
    record: BrowserRecord,
    status: BrowserStatus,
    sandboxed: bool,
    error_message: Option<String>,
    page: Option<Rc<dyn Page>>,
    cdp: Option<Rc<dyn CDPSession>>,
    ensuring: Option<Promise<rt::Result<()>>>,
    sinks: Vec<Rc<dyn BrowserSink>>,
    streaming: bool,
    picking: bool,
    /// Identifier of the armed picker's new-document script; present only while picking.
    pick_script_id: Option<String>,
    loading: bool,
    /// `record.url` was not loaded because it cannot be reached; `error_message` says why.
    refused: bool,
    /// While starting: the launch's latest step (a VM installing Chromium).
    progress: Option<String>,
}

impl TabState {
    fn viewport_mode(&self) -> BrowserViewportMode {
        BrowserViewportMode::from_name(self.record.viewport_mode.as_str()).unwrap_or_default()
    }
}

/// A tab; compared by identity.
struct Tab(RefCell<TabState>);
impl Tab {
    fn stopped(record: BrowserRecord) -> Rc<Self> {
        Rc::new(Self(RefCell::new(TabState {
            record,
            status: BrowserStatus::Stopped,
            sandboxed: true,
            error_message: None,
            page: None,
            cdp: None,
            ensuring: None,
            sinks: vec![],
            streaming: false,
            picking: false,
            pick_script_id: None,
            loading: false,
            refused: false,
            progress: None,
        })))
    }

    fn id(&self) -> String {
        self.0.borrow().record.id.clone()
    }

    fn project(&self) -> String {
        self.0.borrow().record.project_path.clone()
    }

    /// The session, to read `property` of: the error when a browser that went away took it.
    fn cdp(&self, property: &str) -> rt::Result<Rc<dyn CDPSession>> {
        self.0.borrow().cdp.clone().ok_or_else(|| null_read(property))
    }

    /// The page's first navigation has started and not committed: its URL is still a new page's.
    fn committing(&self) -> bool {
        let state = self.0.borrow();
        state.loading && state.page.as_ref().is_some_and(|page| page.url() == "about:blank")
    }

    /// Every sink; one that leaves meanwhile is not told.
    fn each_sink(&self, tell: impl Fn(&dyn BrowserSink)) {
        let sinks = self.0.borrow().sinks.clone();
        for sink in sinks {
            let there = self.0.borrow().sinks.iter().any(|s| Rc::ptr_eq(s, &sink));
            if there {
                tell(&*sink);
            }
        }
    }

    fn state(&self) -> BrowserStateMessage {
        let state = self.0.borrow();
        BrowserStateMessage {
            id: state.record.id.clone(),
            url: state.record.url.clone(),
            title: state.record.title.clone(),
            loading: state.loading,
            can_go_back: false,
            can_go_forward: false,
            viewport_mode: state.viewport_mode(),
            status: state.status,
            sandboxed: state.sandboxed,
        }
    }

    fn push_state(&self) {
        let state = self.state();
        self.each_sink(|sink| sink.on_state(&state));
    }

    fn drop_page(&self) -> Option<Rc<dyn Page>> {
        let mut state = self.0.borrow_mut();
        state.cdp = None;
        state.streaming = false;
        state.page.take()
    }

    fn set_error(&self, error: &rt::Error) {
        let mut state = self.0.borrow_mut();
        state.status = BrowserStatus::Error;
        state.progress = None;
        state.error_message = Some(str16::slice(error.message(), 0, 500).into_owned());
    }

    fn refuse(&self, error: &rt::Error) {
        self.set_error(error);
        self.0.borrow_mut().refused = true;
    }

    async fn apply_viewport(&self) -> rt::Result<()> {
        let vp = viewport_of(self.0.borrow().viewport_mode());
        let metrics =
            json!({ "width": vp.width, "height": vp.height, "deviceScaleFactor": vp.device_scale_factor, "mobile": vp.mobile });
        self.cdp("send")?.send("Emulation.setDeviceMetricsOverride", metrics).await?;
        self.cdp("send")?.send("Emulation.setTouchEmulationEnabled", json!({ "enabled": vp.mobile })).await?;
        let agent = if vp.mobile { MOBILE_UA } else { "" };
        self.cdp("send")?.send("Emulation.setUserAgentOverride", json!({ "userAgent": agent })).await?;
        Ok(())
    }

    async fn stop_screencast(&self) {
        let cdp = {
            let mut state = self.0.borrow_mut();
            let Some(cdp) = state.cdp.clone().filter(|_| state.streaming) else { return };
            state.streaming = false;
            cdp
        };
        // Before the wait: a screencast started meanwhile has its own listener.
        cdp.remove_all_listeners("Page.screencastFrame");
        let _ = cdp.send("Page.stopScreencast", Value::Null).await;
    }

    /// Best-effort removal of the armed picker's new-document script.
    async fn remove_pick_script(&self) {
        let (identifier, page) = {
            let mut state = self.0.borrow_mut();
            let Some(identifier) = state.pick_script_id.take_if(|id| !id.is_empty()) else { return };
            (identifier, state.page.clone())
        };
        if let Some(page) = page {
            let _ = page.remove_script_to_evaluate_on_new_document(&identifier).await;
        }
    }

    fn disarm(self: &Rc<Self>) {
        self.0.borrow_mut().picking = false;
        let tab = self.clone();
        rt::spawn(async move { tab.remove_pick_script().await }).detach();
    }

    /// The page called the picker's binding, with `raw` when that was a string.
    async fn on_pick_report(self: &Rc<Self>, raw: Option<String>) {
        // A hostile page can call the binding at any time, with anything: only an armed pick is real.
        if !self.0.borrow().picking {
            return;
        }
        // Refused before parsing: a legitimate payload is a few KB.
        let Some(raw) = raw.filter(|raw| str16::len(raw) <= 256 * 1024) else { return self.disarm() };
        let Ok(parsed) = json::parse(&raw) else { return };
        let Some(mut payload) = clamp_browser_pick_payload(&parsed) else { return };
        payload.page.viewport_mode = self.0.borrow().viewport_mode();
        self.disarm();
        // Best effort: the payload goes without it.
        if let Some(screenshot) = self.shoot(&payload.target.rect_viewport).await {
            payload.screenshot_base64 = Some(screenshot);
        }
        self.each_sink(|sink| sink.on_picked(&payload));
    }

    /// A PNG of the picked element and 8px around it, in base64.
    async fn shoot(&self, r: &BrowserPickRect) -> Option<String> {
        if !(r.width > 0.0 && r.height > 0.0) {
            return None;
        }
        let (cdp, vp) = {
            let state = self.0.borrow();
            (state.cdp.clone()?, viewport_of(state.viewport_mode()))
        };
        // Clamped to the emulated viewport: a made-up 1e9-px rect would run the renderer out of memory.
        let (vp_width, vp_height) = (vp.width as f64, vp.height as f64);
        let x = (r.x - 8.0).max(0.0).min(vp_width);
        let y = (r.y - 8.0).max(0.0).min(vp_height);
        let width = (r.width + 16.0).min(vp_width - x);
        let height = (r.height + 16.0).min(vp_height - y);
        if !(width > 0.0 && height > 0.0) {
            return None;
        }
        let clip = json!({ "x": x, "y": y, "width": width, "height": height, "scale": 1 });
        let shot = cdp.send("Page.captureScreenshot", json!({ "format": "png", "clip": clip })).await.ok()?;
        let data = json::get_str(&shot, &["data"])?;
        (base64_byte_length(data) <= SCREENSHOT_MAX_BYTES).then(|| data.to_owned())
    }
}

/// A project's running Chromium: launched on the host here, or in the project's box by a [`RemoteChromeLauncher`].
#[derive(Clone)]
pub struct BrowserChrome {
    pub browser: Rc<dyn Browser>,
    pub sandboxed: bool,
    /// HOST loopback remote-debugging port (DevTools frontend and CDP WS proxy); for a box Chromium, the port of the forward to it.
    pub debug_port: i64,
    /// Whether the DevTools frontend and CDP socket on `debug_port` may be proxied onto the daemon's origin. Only a host
    /// Chromium's: the frontend runs same-origin with the app, so it must never come from a box.
    pub trusted_devtools: bool,
    /// End the Chromium and everything that reaches it. Idempotent; never rejects. Starts when called.
    pub close: Rc<dyn Fn() -> Promise<()>>,
    /// Why the browser disconnected when that was not a crash (a dropped VM link); `None` from it, or without it, reads as a crash.
    pub lost_reason: Option<Rc<dyn Fn() -> Option<String>>>,
}

/// Why a VM tab has no DevTools ([`BrowserChrome::trusted_devtools`]).
pub const VM_DEVTOOLS_REFUSED: &str = "DevTools is not available for a browser that runs in the VM: its frontend would come from the VM.";

/// The argument of [`RemoteChromeLauncher::launch`].
#[derive(Clone)]
pub struct RemoteChromeLaunchOptions {
    /// Told the launch's latest step.
    pub on_progress: Rc<dyn Fn(&str)>,
    /// Aborts when the project's last tab closes mid-launch: reject promptly, leave nothing running.
    pub signal: AbortSignal,
}

/// Starts a project's Chromium somewhere other than the host (its box).
#[async_trait::async_trait(?Send)]
pub trait RemoteChromeLauncher {
    async fn launch(&self, options: RemoteChromeLaunchOptions) -> rt::Result<BrowserChrome>;
}

/// The launcher of a project whose Chromium does not run on the host, by project path; `None` = host.
pub type RemoteChromeResolver = Rc<dyn Fn(&str) -> Option<Rc<dyn RemoteChromeLauncher>>>;

/// Told a project and the URL one of its tabs is about to load: resolves to the address to load for it (mostly the same) once that can be
/// reached. An error is shown on the tab, which loads nothing.
pub type BrowserBeforeLoad = Rc<dyn Fn(&str, &str) -> Promise<rt::Result<String>>>;

/// The payload of the `closed` lifecycle event.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BrowserClosed {
    pub id: String,
}

/// `BrowserManager.lifecycle`: one emitter per event name.
#[derive(Default)]
pub struct BrowserLifecycle {
    pub created: Emitter<BrowserSummary>,
    pub updated: Emitter<BrowserSummary>,
    pub closed: Emitter<BrowserClosed>,
}

/// The constructor argument of [`BrowserManager`].
#[derive(Clone)]
pub struct BrowserManagerOptions {
    pub index_file: String,
    pub profiles_dir: String,
    /// The host's Chromium binary.
    pub resolve_chromium: Rc<dyn Fn() -> Option<String>>,
    /// boxes: projects whose Chromium runs in their box (else the host's).
    pub remote_chrome: Option<RemoteChromeResolver>,
}

/// What [`BrowserManager::devtools_endpoint`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevtoolsEndpoint {
    pub port: i64,
    pub target_id: String,
}

/// The browser tabs and the Chromiums behind them.
pub struct BrowserManager {
    pub lifecycle: BrowserLifecycle,
    opts: BrowserManagerOptions,
    tabs: RefCell<IndexMap<String, Rc<Tab>>>,
    chromes: RefCell<IndexMap<String, Promise<rt::Result<BrowserChrome>>>>,
    /// In-flight per-project Chromium teardowns; a launch waits on them so it can't race the dying process for the profile dir.
    closing_chromes: RefCell<IndexMap<String, Promise<()>>>,
    /// Per-project abort of an in-flight launch (honoured by remote launchers).
    launch_aborts: RefCell<IndexMap<String, Rc<AbortController>>>,
    /// The index writes, one after the other.
    persist_chain: RefCell<Promise<()>>,
    /// The index's `browsers` entries this build cannot use, written back verbatim after the tabs.
    rejected: RefCell<Vec<Value>>,
    /// The index's unknown top-level keys, written back verbatim.
    extra: RefCell<Map<String, Value>>,
    /// False when the index may hold tabs and could not be read or moved aside: this run's tabs are not saved over it.
    index_writable: Cell<bool>,
    remote_chrome: RefCell<Option<RemoteChromeResolver>>,
    before_load: RefCell<Option<BrowserBeforeLoad>>,
}

impl BrowserManager {
    pub fn new(opts: BrowserManagerOptions) -> Rc<Self> {
        let remote_chrome = RefCell::new(opts.remote_chrome.clone());
        Rc::new(Self {
            lifecycle: BrowserLifecycle::default(),
            opts,
            tabs: RefCell::default(),
            chromes: RefCell::default(),
            closing_chromes: RefCell::default(),
            launch_aborts: RefCell::default(),
            persist_chain: RefCell::new(Promise::resolved(())),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            index_writable: Cell::new(true),
            remote_chrome,
            before_load: RefCell::default(),
        })
    }

    /// boxes: set by the box wiring, which is built after the manager.
    pub fn set_remote_chrome(&self, resolver: Option<RemoteChromeResolver>) {
        self.remote_chrome.replace(resolver);
    }

    /// boxes: set by the box wiring; what a page needs to be reachable (a dev server's forward) before it loads.
    pub fn set_before_load(&self, before_load: Option<BrowserBeforeLoad>) {
        self.before_load.replace(before_load);
    }

    async fn before_load(&self, project_path: &str, url: &str) -> rt::Result<String> {
        let ready = self.before_load.borrow().as_ref().map(|before_load| before_load(project_path, url));
        match ready {
            Some(ready) => ready.await,
            None => Ok(url.to_owned()),
        }
    }

    /// The address a running tab loads for `url` once [`Self::before_load`] says it can be reached; `None` when it cannot: the tab then
    /// keeps `url`, in error, with its page behind it.
    async fn reach(self: &Rc<Self>, tab: &Tab, url: &str) -> rt::Result<Option<String>> {
        match self.before_load(&tab.project(), url).await {
            Ok(address) => {
                self.recover(tab);
                Ok(Some(address))
            }
            Err(error) => {
                if tab.0.borrow().page.is_none() {
                    return Ok(None); // crashed meanwhile, and says so
                }
                tab.refuse(&error);
                {
                    let record = &mut tab.0.borrow_mut().record;
                    url.clone_into(&mut record.url);
                    record.title.clear();
                }
                self.persist().await?;
                self.emit_updated(tab);
                Ok(None)
            }
        }
    }

    /// A refused tab shows its page again.
    fn recover(&self, tab: &Tab) {
        {
            let mut state = tab.0.borrow_mut();
            if !state.refused || state.page.is_none() {
                return;
            }
            state.refused = false;
            state.status = BrowserStatus::Running;
            state.error_message = None;
        }
        self.emit_updated(tab);
    }

    /// Read the tab index. Never fails: a missing file is the first run, a record this build cannot read stays in the file, a file that
    /// does not parse is moved aside, and one that cannot be read or moved is left alone (this run's tabs are then not saved).
    pub async fn load(&self) {
        let text = match rt::fs::read_file_to_string(&self.opts.index_file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.index_writable.set(false);
                let code = error.code().unwrap_or("undefined");
                return console().warn(&format!("browsers.json could not be read ({code}); browser tabs are not saved until the next start."));
            }
        };
        let Ok(file) = json::parse(&text).and_then(|value| parse_browsers_file(&value)) else { return self.quarantine().await };
        let unread = file.rejected.len();
        self.rejected.replace(file.rejected);
        self.extra.replace(file.extra);
        if unread > 0 {
            console().warn(&format!("browsers.json: {unread} tab(s) this build cannot read are not listed; they stay in the file untouched."));
        }
        for record in file.browsers {
            self.tabs.borrow_mut().insert(record.id.clone(), Tab::stopped(record));
        }
    }

    async fn quarantine(&self) {
        let index = &self.opts.index_file;
        let aside = format!("{index}.corrupt-{}", rt::date::now_iso().replace([':', '.'], "-"));
        if rt::fs::rename(index, &aside).await.is_ok() {
            console().warn(&format!("browsers.json did not parse; it was moved to {aside}, and the browser tabs start empty."));
        } else {
            self.index_writable.set(false);
            console().warn("browsers.json did not parse and could not be moved aside; browser tabs are not saved until the next start.");
        }
    }

    /// The tabs (of one project; `None` or "" for all), by order, then age.
    pub fn list(&self, project_path: Option<&str>) -> Vec<BrowserSummary> {
        let mut tabs = self.all_tabs();
        tabs.retain(|t| project_path.is_none_or(|path| path.is_empty() || t.0.borrow().record.project_path == path));
        rt::sort::sort_by(&mut tabs, |a, b| {
            let (a, b) = (a.0.borrow(), b.0.borrow());
            let by_order = a.record.order.partial_cmp(&b.record.order).unwrap_or(Ordering::Equal);
            by_order.then_with(|| locale_compare(&a.record.created_at, &b.record.created_at))
        });
        tabs.iter().map(|t| self.summary(t)).collect()
    }

    /// One tab.
    pub fn get(&self, id: &str) -> Option<BrowserSummary> {
        let tab = self.tab(id)?;
        Some(self.summary(&tab))
    }

    /// Add a stopped tab; `url` is "about:blank" when `None`. 409 without a Chromium to run it.
    pub async fn create(self: &Rc<Self>, project_path: &str, url: Option<&str>) -> rt::Result<BrowserSummary> {
        // A project whose Chromium runs in its box needs none on the host.
        if self.remote_for(project_path).is_none() && (self.opts.resolve_chromium)().is_none_or(|path| path.is_empty()) {
            return Err(BrowserError::new("No chromium/chrome binary found on the daemon host", 409).into());
        }
        let orders = self.list(Some(project_path)).into_iter().map(|b| b.order);
        let record = BrowserRecord {
            id: rt::crypto::random_uuid(),
            project_path: project_path.to_owned(),
            url: url.unwrap_or("about:blank").to_owned(),
            title: String::new(),
            viewport_mode: config_pkg::BrowserViewportMode::Desktop,
            order: (orders.max().unwrap_or(0) + 1) as f64,
            created_at: rt::date::now_iso(),
            ..Default::default()
        };
        let id = record.id.clone();
        let tab = Tab::stopped(record);
        self.tabs.borrow_mut().insert(id, tab.clone());
        self.persist().await?;
        self.lifecycle.created.emit(&self.summary(&tab));
        Ok(self.summary(&tab))
    }

    /// Close a tab; with a project's last one its Chromium ends too. An unknown id is ignored.
    pub async fn close(self: &Rc<Self>, id: &str) -> rt::Result<()> {
        let Some(tab) = self.tab(id) else { return Ok(()) };
        self.tabs.borrow_mut().shift_remove(id);
        tab.each_sink(|sink| sink.on_end());
        tab.0.borrow_mut().sinks.clear();
        let page = tab.0.borrow().page.clone();
        match page {
            Some(page) => drop(page.close().await),
            None => tick().await,
        }
        // Last tab of the project: its Chromium ends too.
        let project = tab.project();
        if !self.all_tabs().iter().any(|t| t.project() == project) {
            let pending = self.chromes.borrow_mut().shift_remove(&project);
            // A launch still under way (a VM installing Chromium) is cancelled rather than waited out; it tears down whatever it
            // started before it rejects.
            let abort = self.launch_aborts.borrow().get(&project).cloned();
            if let Some(abort) = abort {
                abort.abort();
            }
            if let Some(pending) = pending {
                // `close` resolves on the process exit, when the profile's SingletonLock is released. The teardown is published so a
                // relaunch of the project queues behind it.
                let closing = rt::spawn(async move {
                    tick().await;
                    if let Ok(chrome) = pending.await {
                        (chrome.close)().await;
                    }
                });
                self.closing_chromes.borrow_mut().insert(project.clone(), closing.clone());
                closing.clone().await;
                let mut all = self.closing_chromes.borrow_mut();
                if all.get(&project).is_some_and(|c| c.ptr_eq(&closing)) {
                    all.shift_remove(&project);
                }
            }
        }
        self.persist().await?;
        self.lifecycle.closed.emit(&BrowserClosed { id: id.to_owned() });
        Ok(())
    }

    /// Close every tab of a deleted tree: a project at one of `paths`, or any project below one. Pass every spelling the caller has
    /// (the raw join the client sent and the realpath): tabs store the client's spelling.
    pub async fn close_for_project(self: &Rc<Self>, paths: &[&str]) -> rt::Result<()> {
        let inside = |project: &str| {
            paths.iter().any(|path| {
                project == *path || project.strip_prefix(path).is_some_and(|rest| path.ends_with('/') || rest.starts_with('/'))
            })
        };
        for tab in self.all_tabs() {
            if inside(&tab.project()) {
                self.close(&tab.id()).await?;
            }
        }
        Ok(())
    }

    /// Watch a tab, starting its page when needed. A failed start is told to the sink as an `error` state, not returned; `Err` is an
    /// unknown tab. The returned subscription's `off()` stops watching.
    pub async fn subscribe(self: &Rc<Self>, id: &str, sink: Rc<dyn BrowserSink>) -> rt::Result<Subscription> {
        let tab = self.must_get(id)?;
        {
            let mut state = tab.0.borrow_mut();
            if !state.sinks.iter().any(|s| Rc::ptr_eq(s, &sink)) {
                state.sinks.push(sink.clone());
            }
        }
        let started = async {
            self.ensure_page(&tab).await?;
            self.start_screencast(&tab).await?;
            sink.on_state(&tab.state());
            // Prime the canvas: the screencast only tells of changes. Best effort: a page still committing its first navigation answers
            // "Not attached to an active page", and the screencast frames follow. Asked within some 0.2 ms of the navigation, though,
            // Chrome may never answer, and the page draws no more. TS is too slow to meet that, this is not: it does not ask then.
            if !tab.committing() {
                let shot = tab.cdp("send")?.send("Page.captureScreenshot", json!({ "format": "jpeg", "quality": 60 })).await;
                if let Ok(shot) = shot {
                    sink.on_frame(&jpeg_of(&shot));
                }
            }
            rt::Result::Ok(())
        };
        // A tab closed meanwhile has told its sinks the end.
        if let Err(error) = started.await
            && self.has(&tab)
        {
            tab.set_error(&error);
            self.emit_updated(&tab);
            sink.on_state(&tab.state());
        }
        Ok(Subscription::new(move || {
            let mut state = tab.0.borrow_mut();
            state.sinks.retain(|s| !Rc::ptr_eq(s, &sink));
            let last = state.sinks.is_empty();
            drop(state);
            if last {
                let tab = tab.clone();
                rt::spawn(async move { tab.stop_screencast().await }).detach();
            }
        }))
    }

    /// Go to `url`, back, forward, or reload. A navigation error is Chromium's own error page, not an `Err`.
    pub async fn navigate(self: &Rc<Self>, id: &str, action: BrowserNavAction, url: Option<&str>) -> rt::Result<()> {
        let tab = self.must_get(id)?;
        let opened = tab.0.borrow().page.as_ref().is_none_or(|page| page.is_closed());
        self.ensure_page(&tab).await?;
        // A page made here has none yet, though the tab can have viewers (a Relaunch).
        let watched = !tab.0.borrow().sinks.is_empty();
        if watched {
            self.start_screencast(&tab).await?;
        }
        let page = tab.0.borrow().page.clone();
        let options = || WaitForOptions { wait_until: vec![DomContentLoaded], timeout: Some(30_000), ..Default::default() };
        // A navigation error renders Chromium's own error page, streamed like anything.
        if let Some(page) = page {
            match (action, url) {
                (BrowserNavAction::Goto, Some(url)) if !url.is_empty() => {
                    // "localhost:5173" is a host and a port, not a scheme.
                    let has_scheme = rt::re!(r"^[a-z][a-z0-9+.-]*:(?!\d{1,5}(?:[/?#]|$))", "i").test(url);
                    let target = if has_scheme { url.to_owned() } else { format!("http://{url}") };
                    if let Ok(Some(address)) = self.reach(&tab, &target).await {
                        drop(page.goto(&address, goto_options()).await);
                    }
                }
                (BrowserNavAction::Goto, _) => {}
                // The page behind the refused address.
                (BrowserNavAction::Back, _) if tab.0.borrow().refused => self.recover(&tab),
                (BrowserNavAction::Back, _) => drop(page.go_back(options()).await),
                (BrowserNavAction::Forward, _) => {
                    self.recover(&tab);
                    drop(page.go_forward(options()).await);
                }
                // A page made just now is already loading the tab's address.
                (BrowserNavAction::Reload, _) if opened => {}
                (BrowserNavAction::Reload, _) => {
                    let (refused, shown) = {
                        let state = tab.0.borrow();
                        (state.refused, state.record.url.clone())
                    };
                    match self.reach(&tab, &shown).await {
                        Ok(Some(address)) if refused || address != shown => drop(page.goto(&address, goto_options()).await),
                        Ok(Some(_)) => drop(page.reload(options()).await),
                        _ => {}
                    }
                }
            }
        }
        self.sync_record(&tab).await
    }

    /// Load `url` again in the tab that still has it as its address and could not load it; anything else is left alone. For an address that can
    /// be reached only since then.
    pub async fn retry_failed_load(self: &Rc<Self>, id: &str, url: &str) -> rt::Result<()> {
        let failed = self.shown_at(id, url).await.is_some_and(|(refused, shown)| refused || shown.starts_with("chrome-error:"));
        if failed { self.navigate(id, BrowserNavAction::Goto, Some(url)).await } else { Ok(()) }
    }

    /// Load what [`Self::before_load`] finds for `url` in the tab that shows, or failed to load, what answered at `url` itself (a link loads
    /// its address as it is). A tab refused that address stays so.
    pub async fn replace_load(self: &Rc<Self>, id: &str, url: &str) -> rt::Result<()> {
        let there = self.shown_at(id, url).await.is_some_and(|(refused, shown)| !refused && (shown == url || shown.starts_with("chrome-error:")));
        if there { self.navigate(id, BrowserNavAction::Goto, Some(url)).await } else { Ok(()) }
    }

    /// Of the tab with a page whose address is `url`: whether that was refused, and its page's own URL.
    async fn shown_at(&self, id: &str, url: &str) -> Option<(bool, String)> {
        // A page being made may have asked for the address before it could be reached.
        let ensuring = self.tab(id).and_then(|tab| tab.0.borrow().ensuring.clone());
        if let Some(ensuring) = ensuring {
            let _ = ensuring.await;
        }
        let tab = self.tab(id)?;
        let state = tab.0.borrow();
        let page = state.page.as_ref().filter(|_| state.record.url == url)?;
        Some((state.refused, page.url()))
    }

    /// Switch a tab between the desktop and mobile viewports.
    pub async fn set_viewport(self: &Rc<Self>, id: &str, mode: BrowserViewportMode) -> rt::Result<()> {
        let tab = self.must_get(id)?;
        tab.0.borrow_mut().record.viewport_mode = config_pkg::BrowserViewportMode::from_name(mode.as_str()).unwrap_or_default();
        let live = tab.0.borrow().cdp.is_some();
        if live {
            tab.apply_viewport().await?;
            // Restarted so that maxWidth and maxHeight follow the new viewport: a mobile to desktop toggle would keep the 390px cap.
            let streaming = tab.0.borrow().streaming;
            if streaming {
                tab.stop_screencast().await;
                self.start_screencast(&tab).await?;
            }
        }
        self.persist().await?;
        self.emit_updated(&tab);
        tab.push_state();
        Ok(())
    }

    /// Arm or disarm the element picker; it stays armed across in-page navigations until a pick.
    pub async fn set_pick(self: &Rc<Self>, id: &str, on: bool) -> rt::Result<()> {
        let tab = self.must_get(id)?;
        self.ensure_page(&tab).await?;
        tab.0.borrow_mut().picking = on;
        if on {
            // Also a new-document script, so the picker stays armed across in-page navigations.
            let installed = tab.0.borrow().pick_script_id.as_ref().is_some_and(|id| !id.is_empty());
            if !installed {
                let page = tab.0.borrow().page.clone().ok_or_else(|| null_read("evaluateOnNewDocument"))?;
                let script = page.evaluate_on_new_document(&format!("{PICKER_SCRIPT}\n;{};", arm_picker_expression(true))).await?;
                tab.0.borrow_mut().pick_script_id = Some(script.identifier);
            }
            tab.cdp("send")?.send("Runtime.evaluate", json!({ "expression": PICKER_SCRIPT })).await?;
        } else {
            tab.remove_pick_script().await;
        }
        tab.cdp("send")?.send("Runtime.evaluate", json!({ "expression": arm_picker_expression(on) })).await?;
        Ok(())
    }

    /// Send a mouse move or button to a tab; ignored when it has no page (as every `dispatch_*` and `insert_text`).
    pub fn dispatch_pointer(
        &self,
        id: &str,
        kind: BrowserPointerKind,
        x: f64,
        y: f64,
        button: BrowserPointerButton,
        modifiers: i64,
        click_count: i64,
    ) {
        let kind = match kind {
            BrowserPointerKind::Move => "mouseMoved",
            BrowserPointerKind::Down => "mousePressed",
            BrowserPointerKind::Up => "mouseReleased",
        };
        let params = json!({
            "type": kind, "x": x, "y": y, "button": button.as_str(), "modifiers": modifiers, "clickCount": click_count,
        });
        self.dispatch(id, "Input.dispatchMouseEvent", params);
    }

    /// Send a wheel turn.
    pub fn dispatch_wheel(&self, id: &str, x: f64, y: f64, dx: f64, dy: f64) {
        let params = json!({ "type": "mouseWheel", "x": x, "y": y, "button": "none", "deltaX": dx, "deltaY": dy });
        self.dispatch(id, "Input.dispatchMouseEvent", params);
    }

    /// Send a key. `key_code` is what makes Chromium act on non-printable keys.
    pub fn dispatch_key(
        &self,
        id: &str,
        kind: BrowserKeyKind,
        key: &str,
        code: &str,
        text: Option<&str>,
        modifiers: i64,
        key_code: Option<i64>,
    ) {
        let kind = match kind {
            BrowserKeyKind::Down => "keyDown",
            BrowserKeyKind::Up => "keyUp",
            BrowserKeyKind::Char => "char",
        };
        let mut params = json!({ "type": kind, "key": key, "code": code });
        if let Some(text) = text {
            params["text"] = text.into();
        }
        params["modifiers"] = modifiers.into();
        // Without windowsVirtualKeyCode, the keyDown of an editing key (Backspace, arrows, Enter…) is silently inert inside inputs.
        if let Some(key_code) = key_code.filter(|code| *code != 0) {
            params["windowsVirtualKeyCode"] = key_code.into();
            params["nativeVirtualKeyCode"] = key_code.into();
        }
        self.dispatch(id, "Input.dispatchKeyEvent", params);
    }

    /// Insert pasted text, capped at 262,144 characters.
    pub fn insert_text(&self, id: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        // Input.insertText is synchronous in the renderer: a multi-MB paste would stall it.
        self.dispatch(id, "Input.insertText", json!({ "text": str16::slice(text, 0, 262_144) }));
    }

    /// Send a touch; `points` are ignored for an `end` and a `cancel`.
    pub fn dispatch_touch(&self, id: &str, kind: BrowserTouchKind, points: &[BrowserTouchPoint]) {
        let (kind, points) = match kind {
            BrowserTouchKind::Start => ("touchStart", points),
            BrowserTouchKind::Move => ("touchMove", points),
            BrowserTouchKind::End => ("touchEnd", &[][..]),
            BrowserTouchKind::Cancel => ("touchCancel", &[][..]),
        };
        let points: Vec<Value> = points.iter().map(|p| json!({ "x": p.x, "y": p.y })).collect();
        self.dispatch(id, "Input.dispatchTouchEvent", json!({ "type": kind, "touchPoints": points }));
    }

    /// Loopback debug port of the tab's running Chromium, for the DevTools asset proxy. Never launches one: the asset route is
    /// unauthenticated. 409 when it is not running, or runs in a VM.
    pub async fn devtools_port(&self, id: &str) -> rt::Result<i64> {
        let tab = self.must_get(id)?;
        self.refuse_untrusted_devtools(&tab)?;
        let pending = self.chromes.borrow().get(&tab.project()).cloned();
        let Some(pending) = pending else { return Err(BrowserError::new("Browser tab is not running", 409).into()) };
        let chrome = pending.await?;
        if !chrome.trusted_devtools {
            return Err(BrowserError::new(VM_DEVTOOLS_REFUSED, 409).into());
        }
        Ok(chrome.debug_port)
    }

    /// The CDP endpoint the DevTools frontend attaches to, resolved at WS-upgrade time from our stable tab id. 409 unless the tab is
    /// running, on the host.
    pub async fn devtools_endpoint(self: &Rc<Self>, id: &str) -> rt::Result<DevtoolsEndpoint> {
        let tab = self.must_get(id)?;
        self.refuse_untrusted_devtools(&tab)?;
        let cdp = {
            let state = tab.0.borrow();
            state.cdp.clone().filter(|_| state.status == BrowserStatus::Running)
        };
        let Some(cdp) = cdp else { return Err(BrowserError::new("Browser tab is not running", 409).into()) };
        // Without a targetId it gives the session's own target.
        let info = cdp.send("Target.getTargetInfo", Value::Null).await?;
        let chrome = self.chrome_for(&tab.project()).await?;
        if !chrome.trusted_devtools {
            return Err(BrowserError::new(VM_DEVTOOLS_REFUSED, 409).into());
        }
        let target_id = json::get_str(&info, &["targetInfo", "targetId"]);
        let target_id = target_id.ok_or_else(|| rt::Error::type_error("Cannot read properties of undefined (reading 'targetId')"))?;
        Ok(DevtoolsEndpoint { port: chrome.debug_port, target_id: target_id.to_owned() })
    }

    /// End every subscription and Chromium (the daemon's stop); the tab records stay.
    pub async fn shutdown(&self) {
        for tab in self.all_tabs() {
            tab.each_sink(|sink| sink.on_end());
            tab.0.borrow_mut().sinks.clear();
        }
        let aborts: Vec<_> = self.launch_aborts.borrow().values().cloned().collect();
        aborts.iter().for_each(|controller| controller.abort());
        // A launch that starts while an earlier one is waited for is ended too, as a Map's iterator would.
        let mut seen: Vec<Promise<rt::Result<BrowserChrome>>> = vec![];
        loop {
            let next = self.chromes.borrow().values().find(|p| !seen.iter().any(|s| s.ptr_eq(p))).cloned();
            let Some(pending) = next else { break };
            seen.push(pending.clone());
            if let Ok(chrome) = pending.await {
                (chrome.close)().detach();
            }
        }
        self.chromes.borrow_mut().clear();
    }

    // Internals.

    fn all_tabs(&self) -> Vec<Rc<Tab>> {
        self.tabs.borrow().values().cloned().collect()
    }

    fn tab(&self, id: &str) -> Option<Rc<Tab>> {
        self.tabs.borrow().get(id).cloned()
    }

    fn must_get(&self, id: &str) -> rt::Result<Rc<Tab>> {
        self.tab(id).ok_or_else(|| BrowserError::new("Unknown browser tab", 404).into())
    }

    /// `tab` was not closed.
    fn has(&self, tab: &Tab) -> bool {
        self.tab(&tab.id()).is_some_and(|t| std::ptr::eq(&*t, tab))
    }

    fn remote_for(&self, project_path: &str) -> Option<Rc<dyn RemoteChromeLauncher>> {
        let resolver = self.remote_chrome.borrow().clone();
        resolver.and_then(|resolve| resolve(project_path))
    }

    /// Send an input event, forgotten; nothing without a page.
    fn dispatch(&self, id: &str, method: &str, params: Value) {
        let cdp = self.tab(id).and_then(|tab| tab.0.borrow().cdp.clone());
        if let Some(cdp) = cdp {
            cdp.send(method, params).detach();
        }
    }

    /// boxes: a tab whose Chromium runs in a VM gets no DevTools on the daemon's origin.
    fn refuse_untrusted_devtools(&self, tab: &Tab) -> rt::Result<()> {
        match self.remote_for(&tab.project()) {
            Some(_) => Err(BrowserError::new(VM_DEVTOOLS_REFUSED, 409).into()),
            None => Ok(()),
        }
    }

    fn summary(&self, tab: &Tab) -> BrowserSummary {
        let boxed = self.remote_for(&tab.project()).is_some();
        let state = tab.0.borrow();
        let record = state.record.clone();
        BrowserSummary {
            id: record.id,
            project_path: record.project_path,
            url: record.url,
            title: record.title,
            viewport_mode: state.viewport_mode(),
            order: record.order as i64,
            created_at: record.created_at,
            status: state.status,
            sandboxed: state.sandboxed,
            error_message: state.error_message.clone().filter(|m| !m.is_empty()),
            runs_in: Some(if boxed { BrowserRunsIn::Box } else { BrowserRunsIn::Host }),
            progress: state.progress.clone().filter(|p| state.status == BrowserStatus::Starting && !p.is_empty()),
        }
    }

    /// Not for a closed tab: clients would add it again.
    fn emit_updated(&self, tab: &Tab) {
        if self.has(tab) {
            self.lifecycle.updated.emit(&self.summary(tab));
        }
    }

    /// The project's Chromium, launched when it has none.
    fn chrome_for(self: &Rc<Self>, project_path: &str) -> Promise<rt::Result<BrowserChrome>> {
        let pending = self.chromes.borrow().get(project_path).cloned();
        if let Some(pending) = pending {
            return pending;
        }
        let project = project_path.to_owned();
        let abort = Rc::new(AbortController::new());
        let launched = {
            let (this, project, signal) = (self.clone(), project.clone(), abort.signal());
            rt::spawn(async move { this.launch(&project, signal).await })
        };
        self.chromes.borrow_mut().insert(project.clone(), launched.clone());
        self.launch_aborts.borrow_mut().insert(project.clone(), abort.clone());
        let (this, own) = (self.clone(), launched.clone());
        rt::spawn(async move {
            let chrome = own.clone().await;
            {
                let mut aborts = this.launch_aborts.borrow_mut();
                if aborts.get(&project).is_some_and(|a| Rc::ptr_eq(a, &abort)) {
                    aborts.shift_remove(&project);
                }
            }
            match chrome {
                Err(_) => this.forget_chrome(&project, &own),
                // One that dies at runtime makes way for the next subscribe or navigate to launch another.
                Ok(chrome) => {
                    let browser = chrome.browser.clone();
                    browser.events().disconnected.once(move |()| {
                        this.forget_chrome(&project, &own);
                        this.drop_pages(&project, &chrome);
                    });
                }
            }
        })
        .detach();
        launched
    }

    /// Only this launch's own entry goes: a relaunch may already have replaced it.
    fn forget_chrome(&self, project_path: &str, launched: &Promise<rt::Result<BrowserChrome>>) {
        let mut chromes = self.chromes.borrow_mut();
        if chromes.get(project_path).is_some_and(|c| c.ptr_eq(launched)) {
            chromes.shift_remove(project_path);
        }
    }

    /// The tabs whose pages lived in a browser that went away have none any more, so the next subscribe or Relaunch makes one in a
    /// fresh Chromium. A crash reads "crashed"; a lost VM link says so.
    fn drop_pages(&self, project_path: &str, chrome: &BrowserChrome) {
        let lost = chrome.lost_reason.as_ref().and_then(|reason| reason());
        for tab in self.all_tabs() {
            let page = tab.0.borrow().page.clone();
            if tab.project() != project_path || !page.is_some_and(|page| cdp::same(&page.browser(), &chrome.browser)) {
                continue;
            }
            tab.drop_page();
            {
                let mut state = tab.0.borrow_mut();
                let crashed = lost.as_ref().is_none_or(String::is_empty);
                state.status = if crashed { BrowserStatus::Crashed } else { BrowserStatus::Error };
                state.error_message = lost.clone();
            }
            self.emit_updated(&tab);
            tab.push_state();
        }
    }

    /// A tab's launch failed: say why, and leave no half-made page behind.
    fn fail_tab(&self, tab: &Tab, error: &rt::Error) {
        if let Some(page) = tab.drop_page() {
            page.close().detach();
        }
        tab.set_error(error);
        self.emit_updated(tab);
        tab.push_state();
    }

    async fn launch(self: &Rc<Self>, project_path: &str, signal: AbortSignal) -> rt::Result<BrowserChrome> {
        let closing = self.closing_chromes.borrow().get(project_path).cloned();
        match closing {
            Some(closing) if !closing.is_settled() => closing.await,
            _ => tick().await,
        }
        if let Some(remote) = self.remote_for(project_path) {
            let (this, project) = (self.clone(), project_path.to_owned());
            let on_progress = Rc::new(move |line: &str| {
                for tab in this.all_tabs() {
                    {
                        let mut state = tab.0.borrow_mut();
                        let told = state.progress.as_deref() == Some(line);
                        if state.record.project_path != project || state.status != BrowserStatus::Starting || told {
                            continue;
                        }
                        state.progress = Some(line.to_owned());
                    }
                    this.emit_updated(&tab);
                }
            });
            return remote.launch(RemoteChromeLaunchOptions { on_progress, signal }).await;
        }
        let executable_path = (self.opts.resolve_chromium)().filter(|path| !path.is_empty());
        let Some(executable_path) = executable_path else {
            return Err(BrowserError::new("No chromium/chrome binary found on the daemon host", 409).into());
        };
        let hash = rt::crypto::sha256_hex(project_path);
        let user_data_dir = rt::path::join(&[self.opts.profiles_dir.as_str(), str16::slice(&hash, 0, 16).as_ref()]);
        rt::fs::mkdir(&user_data_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        // Not over a pipe: the DevTools proxy needs the debugging port (kernel-assigned, on 127.0.0.1). Deliberately without
        // --remote-allow-origins: the daemon's proxy sends no Origin, so Chrome's check passes, while a page probing loopback with
        // an Origin stays refused.
        let args =
            ["--headless=new", "--no-first-run", "--no-default-browser-check", "--disable-dev-shm-usage", "--mute-audio"].map(str::to_owned);
        let base = LaunchOptions {
            executable_path,
            user_data_dir: Some(user_data_dir),
            headless: Some(Headless::New),
            default_viewport: None,
            args: args.to_vec(),
            ..Default::default()
        };
        match Self::launch_with(base.clone(), true).await {
            // An unavailable sandbox (no userns or setuid helper) is the one retryable failure: again without it, and FLAGGED.
            Err(error) if is_retryable_sandbox_failure(&error) => {
                let mut unsandboxed = base;
                unsandboxed.args.push("--no-sandbox".into());
                Self::launch_with(unsandboxed, false).await
            }
            launched => launched,
        }
    }

    async fn launch_with(options: LaunchOptions, sandboxed: bool) -> rt::Result<BrowserChrome> {
        let browser = Self::try_launch(options).await?;
        let Some(debug_port) = parse_debug_port(&browser.ws_endpoint()) else {
            let _ = browser.close().await;
            return Err(BrowserError::new("Chromium did not expose a debugging endpoint", 500).into());
        };
        let own = browser.clone();
        let close = Rc::new(move || {
            let closed = own.close();
            rt::spawn(async move { drop(closed.await) })
        });
        Ok(BrowserChrome { browser, sandboxed, debug_port, trusted_devtools: true, close, lost_reason: None })
    }

    /// Launch Chromium and force a renderer to start: with a broken sandbox the browser connects first and its zygote aborts after,
    /// which has to fail here. The browser is torn down on failure, before the caller's retry.
    async fn try_launch(options: LaunchOptions) -> rt::Result<Rc<dyn Browser>> {
        let browser = cdp::launch(options).await?;
        let probed = async { browser.new_page().await?.close().await };
        if let Err(error) = probed.await {
            let _ = browser.close().await;
            return Err(error);
        }
        Ok(browser)
    }

    fn ensure_page(self: &Rc<Self>, tab: &Rc<Tab>) -> Promise<rt::Result<()>> {
        let page = tab.0.borrow().page.clone();
        if page.is_some_and(|page| !page.is_closed()) {
            return Promise::resolved(Ok(()));
        }
        // One creation at a time: two callers would each make a page, and double every frame.
        let ensuring = tab.0.borrow().ensuring.clone();
        if let Some(ensuring) = ensuring {
            return ensuring;
        }
        let (this, own) = (self.clone(), tab.clone());
        let ensuring = rt::spawn(async move {
            let created = this.create_page(&own).await;
            if let Err(error) = &created
                && this.has(&own)
            {
                // Not left "starting": every caller sees the failure on the tab.
                this.fail_tab(&own, error);
            }
            own.0.borrow_mut().ensuring = None;
            created
        });
        if !ensuring.is_settled() {
            tab.0.borrow_mut().ensuring = Some(ensuring.clone());
        }
        ensuring
    }

    async fn create_page(self: &Rc<Self>, tab: &Rc<Tab>) -> rt::Result<()> {
        tab.0.borrow_mut().status = BrowserStatus::Starting;
        self.emit_updated(tab);
        let chrome = self.chrome_for(&tab.project()).await?;
        tab.0.borrow_mut().sandboxed = chrome.sandboxed;
        let url = tab.0.borrow().record.url.clone();
        let reached = self.before_load(&tab.project(), &url).await;
        let page = chrome.browser.new_page().await?;
        if !self.has(tab) {
            let _ = page.close().await;
            return Err(BrowserError::new("Unknown browser tab", 404).into());
        }
        tab.0.borrow_mut().page = Some(page.clone());
        let session = page.create_cdp_session().await?;
        {
            let mut state = tab.0.borrow_mut();
            state.cdp = Some(session);
            state.streaming = false;
            state.pick_script_id = None; // of a previous page
        }
        tab.apply_viewport().await?;
        tab.cdp("send")?.send("Runtime.enable", Value::Null).await?;
        tab.cdp("send")?.send("Runtime.addBinding", json!({ "name": "__orquesterPick" })).await?;
        tab.cdp("send")?.send("Runtime.addBinding", json!({ "name": "__orquesterFocus" })).await?;
        let own = Rc::downgrade(tab);
        tab.cdp("on")?.on("Runtime.bindingCalled", move |event| {
            let Some(tab) = own.upgrade() else { return };
            let payload = json::get_str(event, &["payload"]);
            match json::get_str(event, &["name"]) {
                Some("__orquesterPick") => {
                    let raw = payload.map(str::to_owned);
                    rt::spawn(async move { tab.on_pick_report(raw).await }).detach();
                }
                Some("__orquesterFocus") => {
                    let editable = payload == Some("1"); // hostile payload: compared only
                    tab.each_sink(|sink| sink.on_focus(editable));
                }
                _ => {}
            }
        });
        // Unlike the picker, the focus watcher lives as long as the page.
        page.evaluate_on_new_document(FOCUS_WATCH_SCRIPT).await?;
        let _ = tab.cdp("send")?.send("Runtime.evaluate", json!({ "expression": FOCUS_WATCH_SCRIPT })).await;

        // The page's listeners hold neither the page nor what holds it.
        let owners = (Rc::downgrade(self), Rc::downgrade(tab), Rc::downgrade(&page));
        let live = move || Some((owners.0.upgrade()?, owners.1.upgrade()?, owners.2.upgrade()?));
        let of = live.clone();
        page.events().framenavigated.on(move |frame| {
            let Some((this, tab, page)) = of() else { return };
            if page.main_frame().is_some_and(|main| Rc::ptr_eq(&main, frame)) {
                this.sync_record_soon(&tab);
            }
        });
        let of = live.clone();
        page.events().load.on(move |()| {
            let Some((this, tab, _)) = of() else { return };
            tab.0.borrow_mut().loading = false;
            this.sync_record_soon(&tab);
        });
        page.events().close.on(move |()| {
            let Some((this, tab, page)) = live() else { return };
            // Closed by us, or already dropped with its browser.
            if !this.has(&tab) || !tab.0.borrow().page.as_ref().is_some_and(|own| cdp::same(own, &page)) {
                return;
            }
            tab.drop_page();
            tab.0.borrow_mut().status = BrowserStatus::Crashed;
            this.emit_updated(&tab);
            tab.push_state();
        });
        {
            let mut state = tab.0.borrow_mut();
            state.status = BrowserStatus::Running;
            state.error_message = None;
            state.progress = None;
            state.refused = false;
        }
        match reached {
            Err(error) => tab.refuse(&error),
            Ok(address) if !address.is_empty() && address != "about:blank" => {
                tab.0.borrow_mut().loading = true;
                let going = page.goto(&address, goto_options());
                let (this, tab) = (self.clone(), tab.clone());
                rt::spawn(async move {
                    let _ = going.await;
                    tab.0.borrow_mut().loading = false;
                    this.sync_record_soon(&tab);
                })
                .detach();
            }
            Ok(_) => {}
        }
        self.emit_updated(tab);
        Ok(())
    }

    async fn start_screencast(&self, tab: &Rc<Tab>) -> rt::Result<()> {
        let (cdp, vp) = {
            let mut state = tab.0.borrow_mut();
            let Some(cdp) = state.cdp.clone().filter(|_| !state.streaming) else { return Ok(()) };
            state.streaming = true;
            (cdp, viewport_of(state.viewport_mode()))
        };
        let own = Rc::downgrade(tab);
        cdp.on("Page.screencastFrame", move |frame| {
            let Some(tab) = own.upgrade() else { return };
            // Always acknowledged, or CDP stalls: the /ws-browser handler is who skips frames of a slow socket.
            let cdp = tab.0.borrow().cdp.clone();
            if let Some(cdp) = cdp {
                let session = frame.get("sessionId").cloned().unwrap_or_default();
                cdp.send("Page.screencastFrameAck", json!({ "sessionId": session })).detach();
            }
            let jpeg = jpeg_of(frame);
            tab.each_sink(|sink| sink.on_frame(&jpeg));
        });
        // Capped at CSS × dsf, so the full rendered resolution reaches the client.
        let params = json!({
            "format": "jpeg",
            "quality": 70,
            "maxWidth": vp.width * vp.device_scale_factor,
            "maxHeight": vp.height * vp.device_scale_factor,
            "everyNthFrame": 1,
        });
        cdp.send("Page.startScreencast", params).await?;
        Ok(())
    }

    /// [`sync_record`](Self::sync_record), forgotten.
    fn sync_record_soon(self: &Rc<Self>, tab: &Rc<Tab>) {
        let (this, tab) = (self.clone(), tab.clone());
        rt::spawn(async move { drop(this.sync_record(&tab).await) }).detach();
    }

    /// Take over the page's URL and title, and tell the sinks its state.
    async fn sync_record(self: &Rc<Self>, tab: &Tab) -> rt::Result<()> {
        let page = tab.0.borrow().page.clone();
        let Some(page) = page.filter(|page| !page.is_closed()) else { return Ok(()) };
        let title = page.title().await;
        let cdp = tab.0.borrow().cdp.clone();
        let history = match cdp {
            Some(cdp) => cdp.send("Page.getNavigationHistory", Value::Null).await.ok(),
            None => None,
        };
        let current = history.as_ref().and_then(|history| json::get_num(history, &["currentIndex"])).unwrap_or(f64::NAN);
        let entries = history.as_ref().and_then(|history| json::get_array(history, &["entries"]));
        let changed = {
            let mut state = tab.0.borrow_mut();
            // A refused address is not the page's, which is still the one before it.
            let refused = state.refused;
            let record = &mut state.record;
            // No history: the page is between documents, and the one that commits is recorded.
            let mut url = if history.is_some() && !refused { page.url() } else { record.url.clone() };
            // A page that could not load keeps its address in the history, not in its URL.
            if url.starts_with("chrome-error:")
                && let Some(address) = entries.and_then(|entries| entries.get(current as usize)?.get("url")?.as_str())
            {
                address.clone_into(&mut url);
            }
            let title = title.ok().filter(|_| !refused).unwrap_or_else(|| record.title.clone());
            let changed = url != record.url || title != record.title;
            record.url = url;
            record.title = title;
            changed
        };
        if changed {
            self.persist().await?;
            self.emit_updated(tab);
        }
        let mut state = tab.state();
        if history.is_some() {
            state.can_go_back = current > 0.0 || (tab.0.borrow().refused && page.url() != "about:blank");
            state.can_go_forward = entries.is_some_and(|entries| current < entries.len() as f64 - 1.0);
        }
        tab.each_sink(|sink| sink.on_state(&state));
        Ok(())
    }

    /// Write the index after the writes under way.
    fn persist(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        let (this, previous) = (self.clone(), self.persist_chain.borrow().clone());
        let next = rt::spawn(async move {
            if previous.is_settled() {
                tick().await;
            } else {
                previous.await;
            }
            this.write_index().await
        });
        let written = next.clone();
        self.persist_chain.replace(rt::spawn(async move { drop(written.await) }));
        next
    }

    async fn write_index(&self) -> rt::Result<()> {
        if !self.index_writable.get() {
            return Ok(());
        }
        let mut browsers: Vec<Value> = self.all_tabs().iter().map(|t| json::to_value(&t.0.borrow().record)).collect();
        browsers.extend(self.rejected.borrow().iter().cloned());
        let mut file = Map::from_iter([("version".to_owned(), 1.into()), ("browsers".to_owned(), browsers.into())]);
        file.extend(self.extra.borrow().clone());
        let file = json::stringify_pretty(&file, 2);
        let index = &self.opts.index_file;
        let tmp = format!("{index}.{}.tmp", rt::crypto::random_uuid());
        rt::fs::mkdir(&rt::path::dirname(index), MkdirOptions::RECURSIVE).await?;
        rt::fs::write_file(&tmp, file).await?;
        rt::fs::rename(&tmp, index).await
    }
}

fn goto_options() -> GoToOptions {
    GoToOptions { wait_until: vec![DomContentLoaded], timeout: Some(30_000), ..Default::default() }
}

/// What reading `property` of the page or session of a tab that lost it throws.
fn null_read(property: &str) -> rt::Error {
    rt::Error::type_error(format!("Cannot read properties of null (reading '{property}')"))
}

/// The image of a `Page.captureScreenshot` answer or a screencast frame.
fn jpeg_of(shot: &Value) -> Bytes {
    rt::base64::decode(json::get_str(shot, &["data"]).unwrap_or_default()).into()
}

/// `Buffer.byteLength(data, "base64")`.
fn base64_byte_length(data: &str) -> usize {
    let unpadded = data.strip_suffix('=').map_or(data, |rest| rest.strip_suffix('=').unwrap_or(rest));
    unpadded.len() * 3 / 4
}

#[cfg(test)]
#[path = "browsers_close_for_project_test.rs"]
mod browsers_close_for_project_test;
#[cfg(test)]
#[path = "browsers_index_test.rs"]
mod browsers_index_test;
#[cfg(test)]
#[path = "browsers_subscribe_test.rs"]
mod browsers_subscribe_test;
