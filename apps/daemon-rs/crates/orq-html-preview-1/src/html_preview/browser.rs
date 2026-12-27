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
use super::public_proxy::{PublicProxy, PublicProxyOptions, start_public_proxy};
use cdp::{
    Async, Browser, ConnectOptions, ConnectionTransport, ConsoleMessage, ContinueRequestOverrides, DownloadBehavior, DownloadPolicy, GoToOptions, HTTPRequest,
    Headless, ImageFormat, LaunchOptions, OnClose, OnMessage, Page, PageError, PuppeteerLifeCycleEvent, ResponseForRequest, ScreenshotClip, ScreenshotOptions,
    TransportCallbacks, Viewport,
};
use indexmap::IndexMap;
use orq_agent_chat_1::agent_chat::html_render_publish::HtmlRenderHeights;
use orq_root_2::browsers::is_retryable_sandbox_failure;
use rt::abort::{AbortController, AbortSignal};
use rt::fs::RmOptions;
use rt::net::Socket;
use rt::process::{SIGKILL, SIGTERM, SpawnOptions, SpawnSyncOptions, SpawnSyncReturns, Stdio};
use rt::{Deferred, Error, ErrorClass, LocalBoxFuture, Promise, Result, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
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

fn console_level(kind: &str) -> Option<HtmlConsoleLevel> {
    Some(match kind {
        "log" | "debug" | "dir" | "dirxml" | "table" | "trace" => HtmlConsoleLevel::Log,
        "info" => HtmlConsoleLevel::Info,
        "warn" | "warning" => HtmlConsoleLevel::Warning,
        "error" | "assert" => HtmlConsoleLevel::Error,
        _ => return None,
    })
}

/// Starts a timer (`(on_timeout, ms)`) and answers what cancels it, harmless to call again.
pub type StartTimer = Rc<dyn Fn(Rc<dyn Fn()>, i64) -> Rc<dyn Fn()>>;

fn start_real_timer() -> StartTimer {
    Rc::new(|on_timeout, ms| {
        let timer = rt::time::set_timeout(ms, move || on_timeout());
        Rc::new(move || timer.clear())
    })
}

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

/// A bounded console log, as the agent reads it.
#[derive(Default)]
struct ConsoleLog {
    messages: RefCell<Vec<HtmlConsoleMessage>>,
    omitted: Cell<usize>,
}
impl ConsoleLog {
    fn add(&self, level: HtmlConsoleLevel, raw: &str) {
        let mut messages = self.messages.borrow_mut();
        if messages.len() >= MAX_CONSOLE_MESSAGES {
            self.omitted.set(self.omitted.get() + 1);
            return;
        }
        let text = rt::re!(r"http://orquester-page\.localhost/page\.html(?:#[^\s:]*)?", "g").replace(raw, PAGE_NAME);
        let text = if str16::len(&text) > MAX_CONSOLE_TEXT_CHARS { format!("{}…", str16::slice(&text, 0, MAX_CONSOLE_TEXT_CHARS as i64)) } else { text.to_string() };
        messages.push(HtmlConsoleMessage { level, text });
    }

    fn list(&self) -> Vec<HtmlConsoleMessage> {
        let mut messages = self.messages.borrow().clone();
        if self.omitted.get() != 0 {
            messages.push(HtmlConsoleMessage { level: HtmlConsoleLevel::Warning, text: format!("{} more console messages were omitted.", self.omitted.get()) });
        }
        messages
    }
}

fn console_text(message: &ConsoleMessage) -> String {
    let text = message.text();
    // A browser log entry (a failed load) has no arguments: name what failed.
    let url = if message.args().is_empty() { message.location().url } else { None };
    match url {
        Some(url) if !url.is_empty() && !text.contains(&url) => format!("{text} {url}"),
        _ => text.to_owned(),
    }
}

/// CDP over Chromium's `--remote-debugging-pipe`: Chromium reads fd 3 and writes fd 4, each message ended by a NUL byte. Unlike the `cdp` crate's own, its
/// `close` closes the pipes, and a `send` after that is dropped.
struct PipeTransport {
    callbacks: Rc<TransportCallbacks>,
    to_chromium: Socket,
    from_chromium: Socket,
}
impl PipeTransport {
    fn new(to_chromium: Socket, from_chromium: Socket) -> Rc<Self> {
        let callbacks = Rc::<TransportCallbacks>::default();
        to_chromium.on_error(|_| {});
        from_chromium.on_error(|_| {});
        // What follows the last NUL: a screenshot spans many chunks, split once, when its end arrives. `connect` handles each message on its own turn.
        let pending = RefCell::<Vec<u8>>::default();
        let c = callbacks.clone();
        from_chromium.on_data(move |chunk| {
            let data = {
                let mut pending = pending.borrow_mut();
                pending.extend_from_slice(chunk);
                if !chunk.contains(&0) {
                    return;
                }
                let mut data = std::mem::take(&mut *pending);
                let rest = data.iter().rposition(|b| *b == 0).map_or(0, |end| end + 1);
                *pending = data.split_off(rest);
                data.pop();
                data
            };
            for message in data.split(|b| *b == 0) {
                c.message(&String::from_utf8_lossy(message));
            }
        });
        // After the messages already read, as they are delivered.
        let c = callbacks.clone();
        from_chromium.on_close(move || c.closed());
        Rc::new(Self { callbacks, to_chromium, from_chromium })
    }
}
impl ConnectionTransport for PipeTransport {
    fn send(&self, message: &str) -> Result<()> {
        if !self.to_chromium.destroyed() {
            self.to_chromium.write(format!("{message}\0"));
        }
        Ok(())
    }
    fn close(&self) {
        self.to_chromium.destroy();
        self.from_chromium.destroy();
    }
    fn set_onmessage(&self, f: Option<OnMessage>) {
        self.callbacks.set_onmessage(f);
    }
    fn set_onclose(&self, f: Option<OnClose>) {
        self.callbacks.set_onclose(f);
    }
}

/// A Chromium this module started, from its first instant.
#[derive(Clone)]
struct Chromium {
    transport: Rc<PipeTransport>,
    /// Kills it and every process it started, now (until it has exited).
    kill: Rc<dyn Fn()>,
    /// Resolves once its process has exited; with the error when it never started (a missing binary).
    exited: Promise<Option<Error>>,
}

/// How long `taskkill` may take before the direct kill takes over: the tree kill is synchronous (it also runs while the daemon exits), so a `taskkill` that
/// hangs must never hang the daemon with it.
pub const TASKKILL_TIMEOUT_MS: i64 = 5_000;

/// `spawnSync`: `(command, args, options)`.
pub type SpawnSyncFn = Rc<dyn Fn(&str, &[&str], SpawnSyncOptions) -> Result<SpawnSyncReturns>>;

/// Kill a Windows process tree by pid (`taskkill /pid <pid> /T /F`), bounded by [`TASKKILL_TIMEOUT_MS`] (the command is killed past it). True only when it
/// reported success in time; the caller then falls back to killing the process itself. `run` is the test seam (`spawn_sync` when `None`).
pub fn kill_windows_tree(pid: i64, run: Option<SpawnSyncFn>) -> bool {
    let pid = pid.to_string();
    let args = ["/pid", &pid, "/T", "/F"];
    let options = SpawnSyncOptions { stdio: Stdio::Ignore.into(), timeout: TASKKILL_TIMEOUT_MS, kill_signal: Some(SIGKILL), ..Default::default() };
    let result = match run {
        Some(run) => run("taskkill", &args, options),
        None => rt::process::spawn_sync("taskkill", &args, options),
    };
    result.is_ok_and(|r| r.status == Some(0) && r.error.is_none())
}

thread_local! {
    /// The kills of every Chromium still running: the daemon exiting takes them with it.
    static RUNNING: RefCell<IndexMap<u64, Rc<dyn Fn()>>> = RefCell::default();
    static NEXT_RUNNING: Cell<u64> = const { Cell::new(0) };
    static KILL_ON_EXIT_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

fn start_chromium(executable: &str, args: &[String]) -> Result<Chromium> {
    if !KILL_ON_EXIT_INSTALLED.replace(true) {
        rt::process::on_exit(|_| {
            let running: Vec<_> = RUNNING.with_borrow(|r| r.values().cloned().collect());
            running.iter().for_each(|kill| kill());
        });
    }
    // On POSIX, detached: its pid leads a process group that every process it starts joins, killed as one. Windows has no such groups: its tree is killed
    // by pid instead.
    let posix = !cfg!(windows);
    let child = rt::process::spawn(
        executable,
        args,
        SpawnOptions { detached: posix, stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(), ..Default::default() },
    )?;
    let c = child.clone();
    let kill: Rc<dyn Fn()> = Rc::new(move || {
        // Until it is reaped its pid (and so its group's id) cannot be reused.
        let Some(pid) = c.pid.filter(|_| c.is_running()) else { return };
        if !posix {
            // Synchronous, as this also runs while the daemon exits, and bounded (TASKKILL_TIMEOUT_MS).
            if !kill_windows_tree(pid, None) {
                c.kill(SIGTERM);
            }
            return;
        }
        if rt::process::kill(-pid, SIGKILL).is_err() {
            c.kill(SIGKILL);
        }
    });
    let id = NEXT_RUNNING.replace(NEXT_RUNNING.get() + 1);
    RUNNING.with_borrow_mut(|r| r.insert(id, kill.clone()));
    let forget = move || drop(RUNNING.with_borrow_mut(|r| r.shift_remove(&id)));
    let exited = Deferred::new();
    let e = exited.clone();
    child.once_exit(move |_, _| {
        forget();
        e.resolve(None);
    });
    // Every error is taken (a failed kill emits one too); only a failure to start, which leaves no pid, ends it here.
    let (e, started) = (exited.clone(), child.pid.is_some());
    child.on_error(move |error| {
        if started {
            return;
        }
        forget();
        e.resolve(Some(error.clone()));
    });
    let pipe = |fd: usize| child.stdio.get(fd).cloned().flatten().ok_or_else(|| Error::type_error(format!("Cannot read properties of undefined (reading '{fd}')")));
    Ok(Chromium { transport: PipeTransport::new(pipe(3)?, pipe(4)?), kill, exited: exited.promise() })
}

pub const PREVIEWS_BUSY_MESSAGE: &str = "Previews are busy right now; try again in a few seconds.";

/// A counting semaphore: a freed slot passes straight to the next waiter, waits honour an abort signal, and at most `max_waiting` wait; past that a call is
/// refused as busy at once.
struct Gate {
    limit: usize,
    max_waiting: usize,
    active: Cell<usize>,
    waiters: RefCell<VecDeque<(u64, Rc<dyn Fn()>)>>,
    next: Cell<u64>,
}
impl Gate {
    fn new(limit: usize, max_waiting: usize) -> Rc<Self> {
        Rc::new(Self { limit, max_waiting, active: Cell::new(0), waiters: RefCell::default(), next: Cell::new(0) })
    }

    async fn enter(self: &Rc<Self>, signal: &AbortSignal) -> Result<Rc<dyn Fn()>> {
        signal.throw_if_aborted()?;
        if self.active.get() < self.limit {
            self.active.set(self.active.get() + 1);
        } else {
            if self.waiters.borrow().len() >= self.max_waiting {
                return Err(HtmlPreviewError::new(HtmlPreviewErrorCode::Busy, PREVIEWS_BUSY_MESSAGE).into());
            }
            let turn = Deferred::<Result<()>>::new();
            let id = self.next.replace(self.next.get() + 1);
            let (gate, t) = (Rc::downgrade(self), turn.clone());
            let listener = signal.on_abort(move |reason| {
                if let Some(gate) = gate.upgrade() {
                    gate.waiters.borrow_mut().retain(|(waiter, _)| *waiter != id);
                }
                t.reject(reason.clone());
            });
            let (s, t) = (signal.clone(), turn.clone());
            let hand_over: Rc<dyn Fn()> = Rc::new(move || {
                s.off(listener);
                t.resolve(Ok(()));
            });
            self.waiters.borrow_mut().push_back((id, hand_over));
            turn.promise().await?;
        }
        let (gate, released) = (self.clone(), Cell::new(false));
        Ok(Rc::new(move || {
            if released.replace(true) {
                return;
            }
            let next = gate.waiters.borrow_mut().pop_front();
            match next {
                Some((_, next)) => next(),
                None => gate.active.set(gate.active.get() - 1),
            }
        }))
    }
}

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

/// What ended a call's run.
#[derive(Clone)]
enum Failure {
    /// Of an [`HtmlSource`]: rethrown as it is, never as a browser failure.
    Source(Error),
    Other(Error),
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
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
    gate: Rc<Gate>,
    /// Learnt once per daemon: false after the sandbox failed to start here.
    sandbox_works: Cell<bool>,
    /// The calls in flight, by a number of their own: `stop()` cancels each and waits for it to clean up.
    in_flight: RefCell<IndexMap<u64, (AbortController, Promise<()>)>>,
    next_call: Cell<u64>,
    closed: Cell<bool>,
}
/// What a call has to take down as it ends.
#[derive(Default)]
struct Started {
    chromium: RefCell<Option<Chromium>>,
    profile: RefCell<Option<String>>,
    proxy: RefCell<Option<Rc<dyn PublicProxy>>>,
    release: RefCell<Option<Rc<dyn Fn()>>>,
    cancel_deadline: RefCell<Option<Rc<dyn Fn()>>>,
}

#[derive(Clone, Copy)]
struct Bounds {
    timeout_ms: i64,
    queue_timeout_ms: i64,
}

/// Every wait on puppeteer ends at the stop at the latest: some of its waits never settle once Chromium is gone.
async fn until_stopped<T: Clone>(signal: &AbortSignal, promise: Async<T>) -> Result<T> {
    tokio::select! {
        biased;
        result = promise => result,
        reason = signal.wait() => Err(reason),
    }
}

impl HtmlPreviewBrowser {
    pub fn new(opts: HtmlPreviewBrowserOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            gate: Gate::new(MAX_CONCURRENT_BROWSERS, MAX_WAITING_CALLS),
            sandbox_works: Cell::new(true),
            in_flight: RefCell::default(),
            next_call: Cell::new(0),
            closed: Cell::new(false),
        })
    }

    /// The daemon is stopping (D-M4): every preview or measurement in flight is cancelled (its Chromium process group killed, its profile and proxy removed)
    /// and none starts after this.
    pub async fn stop(&self) {
        self.closed.set(true);
        let calls: Vec<_> = self.in_flight.borrow().values().cloned().collect();
        for (controller, _) in &calls {
            if !controller.signal().aborted() {
                controller.abort_with(HtmlPreviewError::new(HtmlPreviewErrorCode::Cancelled, "Orquester is shutting down.").into());
            }
        }
        rt::promise::all_settled(calls.into_iter().map(|(_, finished)| finished)).await;
    }

    /// At boot (D-M4): remove the temporary profiles a daemon that died mid-preview left behind, this process's own [`PREVIEW_PROFILE_PREFIX`] directories
    /// older than [`STALE_PROFILE_AGE_MS`] (younger ones may be another daemon's running preview sharing the temp dir). Answers their names. `now` is unix
    /// ms, the clock's when `None`.
    pub async fn sweep_stale_profiles(&self, now: Option<i64>) -> Vec<String> {
        let now = now.unwrap_or_else(rt::time::now_ms);
        let dir = self.tmp_dir();
        let mut removed = Vec::new();
        for entry in rt::fs::readdir(&dir).await.unwrap_or_default() {
            if !entry.starts_with(PREVIEW_PROFILE_PREFIX) {
                continue;
            }
            let path = rt::path::join(&[&dir, &entry]);
            let Ok(info) = rt::fs::lstat(&path).await else { continue };
            if !info.is_directory() || now as f64 - info.mtime_ms() < STALE_PROFILE_AGE_MS as f64 {
                continue;
            }
            if info.uid != rt::process::getuid() {
                continue;
            }
            let _ = rt::fs::rm(&path, RmOptions::RECURSIVE_FORCE).await;
            removed.push(entry);
        }
        removed
    }

    fn tmp_dir(&self) -> String {
        self.opts.tmp_dir.clone().unwrap_or_else(rt::os::tmpdir)
    }

    fn log(&self, message: &str, error: &Error) {
        if let Some(log) = &self.opts.log {
            log(message, Some(error));
        }
    }

    /// Runs `work` against a browser of its own. First a browser slot (at most `queue_timeout_ms` of waiting, else "busy"); then, from the slot's start, a
    /// hard deadline of `timeout_ms`. On the deadline or a cancellation the browser, even one still starting, is killed at once and the slot is freed; the
    /// profile and the proxy go with it either way.
    async fn with_browser<T, W>(
        self: Rc<Self>,
        signal: Option<AbortSignal>,
        bounds: Bounds,
        source: HtmlSource,
        work: impl FnOnce(Rc<dyn Browser>, String) -> W + 'static,
    ) -> Result<T>
    where
        T: Clone + 'static,
        W: Future<Output = Result<T>> + 'static,
    {
        let Some(executable) = (self.opts.resolve_chromium)() else {
            return Err(HtmlPreviewError::new(
                HtmlPreviewErrorCode::BrowserUnavailable,
                "Orquester has no Chromium-family browser on this machine yet, so it cannot render pages. Ask the user to install Chromium or Google Chrome (or enable one under Settings › Tools), then call again; html_render still works without it.",
            )
            .into());
        };
        if self.closed.get() {
            return Err(HtmlPreviewError::new(HtmlPreviewErrorCode::Cancelled, "Orquester is shutting down.").into());
        }
        let controller = AbortController::new();
        let finished = Deferred::<()>::new();
        let call = self.next_call.replace(self.next_call.get() + 1);
        self.in_flight.borrow_mut().insert(call, (controller.clone(), finished.promise()));
        let stop = {
            let controller = controller.clone();
            move |code: HtmlPreviewErrorCode, message: &str| {
                if !controller.signal().aborted() {
                    controller.abort_with(HtmlPreviewError::new(code, message).into());
                }
            }
        };
        let cancel = {
            let stop = stop.clone();
            move || stop(HtmlPreviewErrorCode::Cancelled, "The preview was cancelled.")
        };
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            cancel();
        }
        let listener = signal.as_ref().map(|signal| {
            let cancel = cancel.clone();
            signal.on_abort(move |_| cancel())
        });
        let start_timer = self.opts.start_timer.clone().unwrap_or_else(start_real_timer);
        let stopped = controller.signal();
        let started = Rc::<Started>::default();
        let cancel_queue_bound = {
            let stop = stop.clone();
            start_timer(Rc::new(move || stop(HtmlPreviewErrorCode::Busy, PREVIEWS_BUSY_MESSAGE)), bounds.queue_timeout_ms)
        };
        let run: Promise<Result<T, Failure>> = {
            let (this, started, signal, cancel_queue_bound) = (self.clone(), started.clone(), controller.signal(), cancel_queue_bound.clone());
            rt::spawn(async move {
                let release = this.gate.enter(&signal).await?;
                *started.release.borrow_mut() = Some(release);
                cancel_queue_bound();
                // The deadline runs from the slot's start, not from the queue.
                let cancel_deadline = start_timer(
                    Rc::new(move || {
                        let seconds = (bounds.timeout_ms as f64 / 1000.0 + 0.5).floor();
                        stop(HtmlPreviewErrorCode::Timeout, &format!("The page did not finish loading within {seconds} seconds."));
                    }),
                    bounds.timeout_ms,
                );
                *started.cancel_deadline.borrow_mut() = Some(cancel_deadline);
                let html = source.resolve().await.map_err(Failure::Source)?;
                signal.throw_if_aborted()?;
                let proxy = start_public_proxy(this.opts.proxy.clone().unwrap_or_default()).await?;
                let proxy_port = proxy.port();
                *started.proxy.borrow_mut() = Some(proxy);
                let profile = rt::fs::mkdtemp(&rt::path::join(&[&this.tmp_dir(), PREVIEW_PROFILE_PREFIX])).await?;
                *started.profile.borrow_mut() = Some(profile.clone());
                signal.throw_if_aborted()?;
                let browser = this.launch(&executable, &profile, proxy_port, &signal, |chromium| *started.chromium.borrow_mut() = Some(chromium)).await?;
                Ok(until_stopped(&signal, rt::spawn(work(browser, html))).await?)
            })
        };
        let outcome = tokio::select! {
            biased;
            outcome = run.clone() => outcome,
            reason = stopped.wait() => Err(Failure::Other(reason)),
        };
        let done = outcome.is_ok();
        let result = outcome.map_err(|failure| match failure {
            Failure::Source(error) => error,
            Failure::Other(error) if error.is::<HtmlPreviewError>() => error,
            Failure::Other(error) => {
                self.log("[html-preview] the browser failed", &error);
                HtmlPreviewError::new(HtmlPreviewErrorCode::BrowserFailed, "Headless Chromium could not render the page.").into()
            }
        });
        cancel_queue_bound();
        let cancel_deadline = started.cancel_deadline.borrow().clone();
        if let Some(cancel_deadline) = cancel_deadline {
            cancel_deadline();
        }
        if let (Some(signal), Some(listener)) = (&signal, listener) {
            signal.off(listener);
        }
        // Stop whatever still runs.
        if !done {
            cancel();
        }
        // Killed, not asked to close, even after a page that rendered: its profile is thrown away, and one signal to the whole group leaves no process of it
        // running on and writing there, as a polite close (which ends the browser process first and lets the rest wind down) would.
        let chromium = started.chromium.borrow().clone();
        if let Some(chromium) = chromium {
            (chromium.kill)();
        }
        // Settles promptly, so nothing below races it: every wait in it on puppeteer has ended at the stop, the rest (the page source, the proxy's and the
        // profile's creation) end by themselves.
        let _ = run.await;
        // Gone before its profile is removed.
        let chromium = started.chromium.borrow_mut().take();
        if let Some(chromium) = chromium {
            chromium.exited.await;
        }
        let proxy = started.proxy.borrow_mut().take();
        if let Some(proxy) = proxy {
            proxy.close().await;
        }
        let profile = started.profile.borrow_mut().take();
        if let Some(profile) = profile {
            let _ = rt::fs::rm(&profile, RmOptions::RECURSIVE_FORCE).await;
        }
        let release = started.release.borrow_mut().take();
        if let Some(release) = release {
            release();
        }
        self.in_flight.borrow_mut().shift_remove(&call);
        finished.resolve(());
        result
    }

    /// Starts Chromium with the sandbox, and once more without it where it cannot start (as `browsers.rs`). Each Chromium goes to `started` the moment it is
    /// spawned, so a stop kills even one still starting; a failed attempt's has exited before this goes on.
    async fn launch(&self, executable: &str, profile: &str, proxy_port: u16, signal: &AbortSignal, started: impl Fn(Chromium)) -> Result<Rc<dyn Browser>> {
        if !self.sandbox_works.get() {
            return self.attempt(false, executable, profile, proxy_port, signal, &started).await;
        }
        match self.attempt(true, executable, profile, proxy_port, signal, &started).await {
            Ok(browser) => Ok(browser),
            Err(error) => {
                if signal.aborted() || error.is::<HtmlPreviewError>() || !is_retryable_sandbox_failure(&error) {
                    return Err(error);
                }
                self.sandbox_works.set(false);
                self.log("[html-preview] Chromium's sandbox is unavailable here; previews run without it", &error);
                self.attempt(false, executable, profile, proxy_port, signal, &started).await
            }
        }
    }

    async fn attempt(
        &self,
        sandboxed: bool,
        executable: &str,
        profile: &str,
        proxy_port: u16,
        signal: &AbortSignal,
        started: &impl Fn(Chromium),
    ) -> Result<Rc<dyn Browser>> {
        // What `puppeteer.launch` would start, over the pipe.
        let mut args: Vec<String> = [
            "--headless=new",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-dev-shm-usage",
            "--disable-gpu",
            "--hide-scrollbars",
            "--mute-audio",
            "--block-new-web-contents",
            &format!("--proxy-server=socks5://127.0.0.1:{proxy_port}"),
            // Loopback would otherwise skip the proxy.
            "--proxy-bypass-list=<-loopback>",
            // WebRTC would otherwise send UDP, which no proxy carries.
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            // QUIC is UDP, which no SOCKS proxy here carries: TCP only, as every other connection (S-M3 hardening; HTTP/3 falls back to HTTP/2).
            "--disable-quic",
        ]
        .map(str::to_owned)
        .into();
        if !sandboxed {
            args.push("--no-sandbox".into());
        }
        let mut args = cdp::default_args(&LaunchOptions { headless: Some(Headless::New), user_data_dir: Some(profile.to_owned()), args, ..Default::default() });
        args.push("--remote-debugging-pipe".into());
        let chromium = start_chromium(executable, &args)?;
        started(chromium.clone());
        let connected = async {
            let options = ConnectOptions {
                transport: Some(chromium.transport.clone()),
                default_viewport: None,
                download_behavior: Some(DownloadBehavior { policy: DownloadPolicy::Deny, download_path: None }),
                ..Default::default()
            };
            let browser = until_stopped(signal, rt::spawn(cdp::connect(options))).await?;
            // A present-but-broken sandbox lets the pipe connect, then aborts the first renderer: start one now so that fails here.
            let probe = until_stopped(signal, browser.new_page()).await?;
            until_stopped(signal, probe.close()).await?;
            Ok(browser)
        };
        let error: Error = match connected.await {
            Ok(browser) => return Ok(browser),
            Err(error) => error,
        };
        (chromium.kill)();
        let Some(not_started) = chromium.exited.clone().await else { return Err(error) };
        // A binary that cannot run (gone after an upgrade, not executable) is no sandbox failure: never retried without the sandbox, and named.
        self.log(&format!("[html-preview] Chromium at {executable} could not be started"), &not_started);
        let reason = not_started.code().unwrap_or_else(|| not_started.message());
        Err(HtmlPreviewError::new(
            HtmlPreviewErrorCode::BrowserUnavailable,
            format!(
                "Orquester could not start the Chromium-family browser at {executable} ({reason}). Ask the user to reinstall it or choose another under Settings › Tools, then call again; html_render still works without it."
            ),
        )
        .into())
    }
}
impl HtmlPageRenderer for HtmlPreviewBrowser {
    fn available(&self) -> bool {
        (self.opts.resolve_chromium)().is_some()
    }
    fn capture(&self, input: HtmlCaptureInput) -> Promise<Result<HtmlCapture>> {
        let Some(this) = self.me.upgrade() else { unreachable!("a method runs on an object that is alive") };
        let bounds = Bounds {
            timeout_ms: self.opts.capture_timeout_ms.unwrap_or(CAPTURE_TIMEOUT_MS),
            queue_timeout_ms: self.opts.queue_timeout_ms.unwrap_or(CAPTURE_QUEUE_TIMEOUT_MS),
        };
        let HtmlCaptureInput { html, width, url_fragment, signal } = input;
        rt::spawn(this.with_browser(signal, bounds, html, move |browser, html| async move {
            let log = Rc::<ConsoleLog>::default();
            let page = open_page(&*browser, width, &html, Some(log.clone())).await?;
            let content_height = load(&*page, &url_fragment).await?;
            let captured_height = content_height.min(MAX_CAPTURE_HEIGHT).max(1);
            let screenshot = screenshot_within_cap(&*page, width, captured_height).await?;
            Ok(HtmlCapture { screenshot, content_height, captured_height, console_messages: log.list() })
        }))
    }
    fn measure(&self, input: HtmlMeasureInput) -> Promise<Result<Option<HtmlRenderHeights>>> {
        let Some(this) = self.me.upgrade() else { unreachable!("a method runs on an object that is alive") };
        rt::spawn(async move {
            if !this.available() {
                return Ok(None);
            }
            let bounds = Bounds {
                timeout_ms: this.opts.measure_timeout_ms.unwrap_or(MEASURE_TIMEOUT_MS),
                queue_timeout_ms: this.opts.queue_timeout_ms.unwrap_or(MEASURE_QUEUE_TIMEOUT_MS),
            };
            let HtmlMeasureInput { html, widths, url_fragment, signal } = input;
            let measured = this.clone().with_browser(signal, bounds, html.into(), move |browser, html| async move {
                let workers = MEASURE_CONCURRENCY.min(widths.len());
                let queue = Rc::new(RefCell::new(VecDeque::from(widths)));
                let measured = Rc::<RefCell<HtmlRenderHeights>>::default();
                let (html, url_fragment) = (Rc::<str>::from(html), Rc::<str>::from(url_fragment));
                let worker = || {
                    let (browser, queue, measured, html, url_fragment) = (browser.clone(), queue.clone(), measured.clone(), html.clone(), url_fragment.clone());
                    async move {
                        loop {
                            let next = queue.borrow_mut().pop_front();
                            let Some(width) = next else { return Ok(()) };
                            let page = open_page(&*browser, width, &html, None).await?;
                            let height = load(&*page, &url_fragment).await;
                            let height = height.map(|height| measured.borrow_mut().push((width, height)));
                            let _ = page.close().await;
                            height?;
                        }
                    }
                };
                rt::promise::all((0..workers).map(|_| worker())).await?;
                Ok(measured.take())
            });
            match measured.await {
                Ok(mut heights) => {
                    heights.sort_by_key(|(width, _)| *width);
                    Ok(Some(heights))
                }
                Err(error) => {
                    this.log("[html-preview] could not measure a page; publishing it without heights", &error);
                    Ok(None)
                }
            }
        })
    }
}

/// A page at `width` that serves `html` at [`PAGE_URL`] and nothing else of its own.
async fn open_page(browser: &dyn Browser, width: i64, html: &str, log: Option<Rc<ConsoleLog>>) -> Result<Rc<dyn Page>> {
    let page = browser.new_page().await?;
    page.set_viewport(Some(Viewport { width, height: VIEWPORT_HEIGHT, device_scale_factor: Some(1.0), ..Default::default() })).await?;
    page.evaluate_on_new_document(NO_WEBRTC).await?;
    page.set_request_interception(true).await?;
    let (weak, html) = (Rc::downgrade(&page), Rc::<str>::from(html));
    page.events().request.on_async(move |request| {
        let (page, html) = (weak.upgrade(), html.clone());
        Box::pin(async move {
            // The page or browser went away mid-request: nothing to do.
            if let Some(page) = page {
                let _ = route(&*page, &request, &html).await;
            }
        })
    });
    if let Some(log) = log {
        let l = log.clone();
        page.events().console.on(move |message| {
            if let Some(level) = console_level(message.message_type()) {
                l.add(level, &console_text(message));
            }
        });
        page.events().pageerror.on(move |error| match error {
            PageError::Error { stack, .. } => log.add(HtmlConsoleLevel::Error, stack),
            PageError::Value(value) => log.add(HtmlConsoleLevel::Error, &value.to_string()),
        });
    }
    Ok(page)
}

/// Serves the page, keeps the main frame on it, refuses anything else of the page's own origin, and lets the rest out, through the public-only proxy.
async fn route(page: &dyn Page, request: &HTTPRequest, html: &str) -> Result<()> {
    let url = request.url();
    let url = url.split('#').next().unwrap_or_default();
    let main_frame = || matches!((request.frame(), page.main_frame()), (Some(frame), Some(main)) if cdp::same(&frame, &main));
    let main_frame_navigation = request.is_navigation_request() && main_frame();
    if url == PAGE_URL && main_frame_navigation {
        let page = ResponseForRequest { status: 200, content_type: Some("text/html; charset=utf-8".into()), body: html.as_bytes().to_vec(), ..Default::default() };
        return request.respond(page).await;
    }
    // Chromium asks for a favicon on its own; answering it keeps that out of the page's console.
    let own = url.strip_prefix(PAGE_ORIGIN).filter(|path| path.starts_with('/'));
    if own == Some("/favicon.ico") && !request.is_navigation_request() {
        return request.respond(ResponseForRequest { status: 204, ..Default::default() }).await;
    }
    // "aborted" cancels a navigation outright; any other error would commit Chromium's error page in place of the page.
    if main_frame_navigation {
        return request.abort("aborted").await;
    }
    if own.is_some() {
        return request.abort("accessdenied").await;
    }
    request.continue_(ContinueRequestOverrides::default()).await
}

/// The top `height` pixels at `width`, as PNG when that fits [`MAX_SCREENSHOT_BASE64_CHARS`], else as JPEG, scaled down by halves until it does.
async fn screenshot_within_cap(page: &dyn Page, width: i64, height: i64) -> Result<HtmlScreenshot> {
    let shoot = |image_type: ImageFormat, scale: f64| {
        page.screenshot_base64(ScreenshotOptions {
            image_type: Some(image_type),
            capture_beyond_viewport: Some(true),
            quality: (image_type == ImageFormat::Jpeg).then_some(80.0),
            clip: Some(ScreenshotClip { x: 0.0, y: 0.0, width: width as f64, height: height as f64, scale: Some(scale) }),
            ..Default::default()
        })
    };
    let png = shoot(ImageFormat::Png, 1.0).await?;
    if png.len() <= MAX_SCREENSHOT_BASE64_CHARS {
        return Ok(HtmlScreenshot { data: png, mime_type: HtmlScreenshotMimeType::Png, width, height });
    }
    let mut scale = 1.0;
    loop {
        let jpeg = shoot(ImageFormat::Jpeg, scale).await?;
        if jpeg.len() <= MAX_SCREENSHOT_BASE64_CHARS || scale <= 1.0 / 16.0 {
            let scaled = |size: i64| ((size as f64 * scale + 0.5).floor() as i64).max(1);
            return Ok(HtmlScreenshot { data: jpeg, mime_type: HtmlScreenshotMimeType::Jpeg, width: scaled(width), height: scaled(height) });
        }
        scale /= 2.0;
    }
}

/// Navigates to the page with `url_fragment` (its theme) and answers its settled content height.
async fn load(page: &dyn Page, url_fragment: &str) -> Result<i64> {
    // The caller's deadline bounds every step; puppeteer's own timeouts stay off.
    let options = GoToOptions { wait_until: vec![PuppeteerLifeCycleEvent::Load], timeout: Some(0), ..Default::default() };
    page.goto(&format!("{PAGE_URL}{url_fragment}"), options).await?;
    page.evaluate(SETTLE_EXPRESSION).await?;
    let height = page.evaluate(MEASURE_EXPRESSION).await?.as_f64().filter(|height| height.is_finite());
    Ok(height.unwrap_or(0.0).ceil().max(0.0) as i64)
}

#[cfg(test)]
#[path = "browser_test.rs"]
mod browser_test;
