//! Port of apps/daemon/src/html-preview/browser.ts
//!
//! Headless Chromium for agent pages (design 2026-10-14 §2.1, §2.2): the `html_preview` screenshot and the heights `html_render` publishes with.
//!
//! Ported from T3 Code (MIT): `apps/server/src/htmlRender/headlessChrome.ts`, on puppeteer-core (the `cdp` crate) and the Chromium the daemon's browser
//! tabs already use (`resolve_chromium`, the registry's probed Chromium-family entry; the same sandbox-then-`--no-sandbox` launch as `browsers.rs`).
//! Never the user's browser tabs' process or profile:
//!
//! - **Isolated.** Each preview or measurement starts its own browser, driven over a pipe (no debugging port), with a fresh temporary profile, removed
//!   after, downloads denied and popups blocked: no cookie, storage or cache is shared with anything.
//! - **No local network.** Every connection, loopback included, goes through `public_proxy.rs`, which resolves the target itself and connects only to public
//!   addresses; WebRTC is removed (its UDP bypasses any proxy).
//! - **The page is served, never a file.** It loads from a made-up web origin answered by request interception, so it cannot read local files; local images
//!   reach it already inlined. The main frame stays on the page.
//! - **Bounded.** A hard deadline kills the browser's process group (its tree on Windows); console output is capped; at most two browsers run at once.
//!   Chromium is spawned here and puppeteer gets only its pipe, so a stop kills the process even while puppeteer is still connecting, and every call ends
//!   once Chromium has exited, never waiting on puppeteer, which leaves some of its waits pending forever when Chromium dies under them (a target it is
//!   still setting up never settles).
use super::public_proxy::PublicProxyOptions;
use indexmap::IndexMap;
use orq_agent_chat_1::agent_chat::html_render_publish::HtmlRenderHeights;
use rt::abort::AbortController;
use rt::abort::AbortSignal;
use rt::process::{SpawnSyncOptions, SpawnSyncReturns};
use rt::{Error, ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub use orq_contracts_1::mcp::daemon_api_contract::{HtmlConsoleLevel, HtmlConsoleMessage, HtmlScreenshot, HtmlScreenshotMimeType};

rt::string_enum! {
    /// An [`HtmlPreviewError`]'s `code`.
    pub enum HtmlPreviewErrorCode {
        BrowserUnavailable = "browser-unavailable",
        BrowserFailed = "browser-failed",
        Busy = "busy",
        Timeout = "timeout",
        Cancelled = "cancelled",
    }
}

/// A failure whose message is written for the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlPreviewError {
    pub code: HtmlPreviewErrorCode,
    pub message: String,
}
impl HtmlPreviewError {
    /// `new HtmlPreviewError(code, message)`.
    pub fn new(code: HtmlPreviewErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for HtmlPreviewError {
    fn name(&self) -> Cow<'static, str> {
        "HtmlPreviewError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
}

/// What [`HtmlPageRenderer::capture`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlCapture {
    /// The top `captured_height` pixels of the page.
    pub screenshot: HtmlScreenshot,
    /// The height the page needs to show without scrolling.
    pub content_height: i64,
    pub captured_height: i64,
    pub console_messages: Vec<HtmlConsoleMessage>,
}

pub const MAX_CONSOLE_MESSAGES: usize = 20;
/// In UTF-16 units.
pub const MAX_CONSOLE_TEXT_CHARS: usize = 500;
const VIEWPORT_HEIGHT: i64 = 800;
pub const MAX_CAPTURE_HEIGHT: i64 = 4000;
/// A screenshot stays under this much base64 (3 MiB of image): within what every provider takes inline (Anthropic's API refuses an image over 5 MB). A PNG
/// over it is retaken as JPEG, then scaled down until it fits.
pub const MAX_SCREENSHOT_BASE64_CHARS: usize = 4 * 1024 * 1024;
/// From a slot's start: loading, settling and the screenshot.
pub const CAPTURE_TIMEOUT_MS: i64 = 20_000;
/// Publishing measures for this long at most, then publishes without heights.
pub const MEASURE_TIMEOUT_MS: i64 = 6_000;
/// How long a preview waits for a free browser slot before it is told previews are busy.
pub const CAPTURE_QUEUE_TIMEOUT_MS: i64 = 30_000;
/// How long a publish waits for a slot to measure before it publishes without heights.
pub const MEASURE_QUEUE_TIMEOUT_MS: i64 = 10_000;
/// Each preview or measurement runs its own browser; more at once mostly costs memory.
const MAX_CONCURRENT_BROWSERS: usize = 2;
/// Calls waiting for a slot; past it a call is refused as busy at once.
pub const MAX_WAITING_CALLS: usize = 8;
/// Each measuring load is its own page in the one browser.
const MEASURE_CONCURRENCY: usize = 3;

/// A made-up web origin, answered by interception: never a file, so the page can read no local file. `.localhost` keeps it a secure context that may still
/// load plain-http resources, and the request never leaves the browser.
const PAGE_ORIGIN: &str = "http://orquester-page.localhost";
const PAGE_URL: &str = "http://orquester-page.localhost/page.html";
/// Stack traces and load errors name the page this way instead of its URL (and its theme fragment).
const PAGE_NAME: &str = "page.html";

/// Previews have no use for WebRTC, whose ICE servers would send UDP no proxy carries.
const NO_WEBRTC: &str = "delete window.RTCPeerConnection; delete window.webkitRTCPeerConnection;";
/// Resolves after web fonts load and two frames paint, so late layout lands in the capture.
const SETTLE_EXPRESSION: &str =
    "document.fonts.ready.then(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)))))";
/// The root's scroll height never drops below the viewport, so a short page reports its own box height instead.
const MEASURE_EXPRESSION: &str = "(() => { const root = document.documentElement; return root.scrollHeight > root.clientHeight ? root.scrollHeight : root.getBoundingClientRect().height; })()";

/// Starts a timer (`(on_timeout, ms)`) and answers what cancels it, harmless to call again.
pub type StartTimer = Rc<dyn Fn(Rc<dyn Fn()>, i64) -> Rc<dyn Fn()>>;

/// `(message, error)`.
pub type PreviewLog = Rc<dyn Fn(&str, Option<&Error>)>;

/// What [`HtmlPreviewBrowser::new`] takes.
#[derive(Clone)]
pub struct HtmlPreviewBrowserOptions {
    /// The Chromium-family binary, or `None` when the host has none (yet).
    pub resolve_chromium: Rc<dyn Fn() -> Option<String>>,
    /// For tests: the proxy's resolver and block rule.
    pub proxy: Option<PublicProxyOptions>,
    /// For tests.
    pub capture_timeout_ms: Option<i64>,
    pub measure_timeout_ms: Option<i64>,
    pub queue_timeout_ms: Option<i64>,
    /// For tests: the timers behind the queue bound and the deadline.
    pub start_timer: Option<StartTimer>,
    /// Where temporary profiles go; the OS temp dir by default.
    pub tmp_dir: Option<String>,
    pub log: Option<PreviewLog>,
}
impl HtmlPreviewBrowserOptions {
    /// Every default, no log.
    pub fn new(resolve_chromium: impl Fn() -> Option<String> + 'static) -> Self {
        Self {
            resolve_chromium: Rc::new(resolve_chromium),
            proxy: None,
            capture_timeout_ms: None,
            measure_timeout_ms: None,
            queue_timeout_ms: None,
            start_timer: None,
            tmp_dir: None,
            log: None,
        }
    }
}

/// How long `taskkill` may take before the direct kill takes over: the tree kill is synchronous (it also runs while the daemon exits), so a `taskkill` that
/// hangs must never hang the daemon with it.
pub const TASKKILL_TIMEOUT_MS: i64 = 5_000;

/// `spawnSync`: `(command, args, options)`.
pub type SpawnSyncFn = Rc<dyn Fn(&str, &[&str], SpawnSyncOptions) -> Result<SpawnSyncReturns>>;

/// Kill a Windows process tree by pid (`taskkill /pid <pid> /T /F`), bounded by [`TASKKILL_TIMEOUT_MS`] (the command is killed past it). True only when it
/// reported success in time; the caller then falls back to killing the process itself. `run` is the test seam (`spawn_sync` when `None`).
pub fn kill_windows_tree(pid: i64, run: Option<SpawnSyncFn>) -> bool {
    todo!()
}

pub const PREVIEWS_BUSY_MESSAGE: &str = "Previews are busy right now; try again in a few seconds.";

/// A page, or what makes it, run only once the call has its browser slot, so a queue holds no inlined pages.
pub enum HtmlSource {
    Html(String),
    /// Its failure is rethrown as it is, never as a browser failure.
    Make(Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<String>>>),
}
impl HtmlSource {
    /// `typeof html === "string" ? html : await html()`.
    pub async fn resolve(self) -> Result<String> {
        match self {
            Self::Html(html) => Ok(html),
            Self::Make(make) => make().await,
        }
    }
}
impl From<String> for HtmlSource {
    fn from(html: String) -> Self {
        Self::Html(html)
    }
}
impl From<&str> for HtmlSource {
    fn from(html: &str) -> Self {
        Self::Html(html.to_owned())
    }
}

/// [`HtmlPageRenderer::capture`]'s input.
pub struct HtmlCaptureInput {
    pub html: HtmlSource,
    pub width: i64,
    /// With its `#`, or "".
    pub url_fragment: String,
    pub signal: Option<AbortSignal>,
}

/// [`HtmlPageRenderer::measure`]'s input.
#[derive(Clone)]
pub struct HtmlMeasureInput {
    pub html: String,
    pub widths: Vec<i64>,
    /// With its `#`, or "".
    pub url_fragment: String,
    pub signal: Option<AbortSignal>,
}

/// What previewing and measuring need of a browser (tests pass a fake). Both calls start at once and run to their end, awaited or not.
pub trait HtmlPageRenderer {
    /// Whether a Chromium-family browser is there to launch.
    fn available(&self) -> bool;
    /// Loads the page at `width` and screenshots the top of it. Fails with an [`HtmlPreviewError`], or as the page's source did.
    fn capture(&self, input: HtmlCaptureInput) -> Promise<Result<HtmlCapture>>;
    /// The page's content height at each width, each from a fresh load (pages often lay themselves out from the width once, at load), ascending by width.
    /// Never installs or waits long for a browser: `None` when there is none, no slot frees up in time, it fails, or it outlives its budget. Only a fake
    /// one fails.
    fn measure(&self, input: HtmlMeasureInput) -> Promise<Result<Option<HtmlRenderHeights>>>;
}

/// The prefix of every preview's temporary profile directory.
pub const PREVIEW_PROFILE_PREFIX: &str = "orq-html-preview-";
/// A profile older than this at boot belongs to no running preview (every one ends within a minute).
pub const STALE_PROFILE_AGE_MS: i64 = 10 * 60_000;

/// The daemon's preview browser: launches one Chromium per call.
pub struct HtmlPreviewBrowser {
    /// The calls outlive their callers.
    me: Weak<Self>,
    opts: HtmlPreviewBrowserOptions,
    /// Learnt once per daemon: false after the sandbox failed to start here.
    sandbox_works: Cell<bool>,
    /// The calls in flight, by a number of their own: `stop()` cancels each and waits for it to clean up.
    in_flight: RefCell<IndexMap<u64, (AbortController, Promise<()>)>>,
    closed: Cell<bool>,
}
impl HtmlPreviewBrowser {
    pub fn new(opts: HtmlPreviewBrowserOptions) -> Rc<Self> {
        todo!()
    }

    /// The daemon is stopping (D-M4): every preview or measurement in flight is cancelled (its Chromium process group killed, its profile and proxy removed)
    /// and none starts after this.
    pub async fn stop(&self) {
        todo!()
    }

    /// At boot (D-M4): remove the temporary profiles a daemon that died mid-preview left behind, this process's own [`PREVIEW_PROFILE_PREFIX`] directories
    /// older than [`STALE_PROFILE_AGE_MS`] (younger ones may be another daemon's running preview sharing the temp dir). Answers their names. `now` is unix
    /// ms, the clock's when `None`.
    pub async fn sweep_stale_profiles(&self, now: Option<i64>) -> Vec<String> {
        todo!()
    }
}
impl HtmlPageRenderer for HtmlPreviewBrowser {
    fn available(&self) -> bool {
        (self.opts.resolve_chromium)().is_some()
    }
    fn capture(&self, input: HtmlCaptureInput) -> Promise<Result<HtmlCapture>> {
        todo!()
    }
    fn measure(&self, input: HtmlMeasureInput) -> Promise<Result<Option<HtmlRenderHeights>>> {
        todo!()
    }
}
