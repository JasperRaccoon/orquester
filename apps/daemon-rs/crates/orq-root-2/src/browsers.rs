//! Port of apps/daemon/src/browsers.ts: the daemon's browser tabs. One Chromium process per project (on the host, or in the
//! project's box through a [`RemoteChromeLauncher`]) and one CDP page per tab, streamed to the subscribed sinks.
use cdp::{Browser, CDPSession, Page};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BrowserKeyKind, BrowserNavAction, BrowserPickPayload, BrowserPointerButton, BrowserPointerKind, BrowserStateMessage, BrowserStatus,
    BrowserSummary, BrowserTouchKind, BrowserTouchPoint, BrowserViewportMode,
};
use orq_config_3::config_pkg::BrowserRecord;
use rt::abort::{AbortController, AbortSignal};
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::stream::Bytes;
use rt::{ErrorClass, Promise};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cell::RefCell;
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
}

/// A Chromium launch failure that a `--no-sandbox` retry can plausibly recover: an explicit sandbox error, or an immediate crash
/// after connecting. The retry is one attempt and flags the browser, so a false match costs one extra launch.
pub fn is_retryable_sandbox_failure(error: &rt::Error) -> bool {
    todo!()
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
    /// While starting: the launch's latest step (a VM installing Chromium).
    progress: Option<String>,
}

/// A tab; compared by identity.
struct Tab(RefCell<TabState>);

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
    launch_aborts: RefCell<IndexMap<String, AbortController>>,
    /// The index writes, one after the other.
    persist_chain: RefCell<Promise<()>>,
    remote_chrome: RefCell<Option<RemoteChromeResolver>>,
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
            remote_chrome,
        })
    }

    /// boxes: set by the box wiring, which is built after the manager.
    pub fn set_remote_chrome(&self, resolver: Option<RemoteChromeResolver>) {
        self.remote_chrome.replace(resolver);
    }

    /// Read the tab index; an unreadable or corrupt one starts empty.
    pub async fn load(&self) {
        todo!()
    }

    /// The tabs (of one project; `None` or "" for all), by order, then age.
    pub fn list(&self, project_path: Option<&str>) -> Vec<BrowserSummary> {
        todo!()
    }

    /// One tab.
    pub fn get(&self, id: &str) -> Option<BrowserSummary> {
        todo!()
    }

    /// Add a stopped tab; `url` is "about:blank" when `None`. 409 without a Chromium to run it.
    pub async fn create(self: &Rc<Self>, project_path: &str, url: Option<&str>) -> rt::Result<BrowserSummary> {
        todo!()
    }

    /// Close a tab; with a project's last one its Chromium ends too. An unknown id is ignored.
    pub async fn close(self: &Rc<Self>, id: &str) -> rt::Result<()> {
        todo!()
    }

    /// Close every tab of a deleted tree: a project at one of `paths`, or any project below one. Pass every spelling the caller has
    /// (the raw join the client sent and the realpath): tabs store the client's spelling.
    pub async fn close_for_project(self: &Rc<Self>, paths: &[&str]) -> rt::Result<()> {
        todo!()
    }

    /// Watch a tab, starting its page when needed. A failed start is told to the sink as an `error` state, not returned; `Err` is an
    /// unknown tab. The returned subscription's `off()` stops watching.
    pub async fn subscribe(self: &Rc<Self>, id: &str, sink: Rc<dyn BrowserSink>) -> rt::Result<Subscription> {
        todo!()
    }

    /// Go to `url`, back, forward, or reload. A navigation error is Chromium's own error page, not an `Err`.
    pub async fn navigate(self: &Rc<Self>, id: &str, action: BrowserNavAction, url: Option<&str>) -> rt::Result<()> {
        todo!()
    }

    /// Switch a tab between the desktop and mobile viewports.
    pub async fn set_viewport(self: &Rc<Self>, id: &str, mode: BrowserViewportMode) -> rt::Result<()> {
        todo!()
    }

    /// Arm or disarm the element picker; it stays armed across in-page navigations until a pick.
    pub async fn set_pick(self: &Rc<Self>, id: &str, on: bool) -> rt::Result<()> {
        todo!()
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
        todo!()
    }

    /// Send a wheel turn.
    pub fn dispatch_wheel(&self, id: &str, x: f64, y: f64, dx: f64, dy: f64) {
        todo!()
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
        todo!()
    }

    /// Insert pasted text, capped at 262,144 characters.
    pub fn insert_text(&self, id: &str, text: &str) {
        todo!()
    }

    /// Send a touch; `points` are ignored for an `end`.
    pub fn dispatch_touch(&self, id: &str, kind: BrowserTouchKind, points: &[BrowserTouchPoint]) {
        todo!()
    }

    /// Loopback debug port of the tab's running Chromium, for the DevTools asset proxy. Never launches one: the asset route is
    /// unauthenticated. 409 when it is not running, or runs in a VM.
    pub async fn devtools_port(&self, id: &str) -> rt::Result<i64> {
        todo!()
    }

    /// The CDP endpoint the DevTools frontend attaches to, resolved at WS-upgrade time from our stable tab id. 409 unless the tab is
    /// running, on the host.
    pub async fn devtools_endpoint(self: &Rc<Self>, id: &str) -> rt::Result<DevtoolsEndpoint> {
        todo!()
    }

    /// End every subscription and Chromium (the daemon's stop); the tab records stay.
    pub async fn shutdown(&self) {
        todo!()
    }
}
